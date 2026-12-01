import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";
import { type RawData, type WebSocket, WebSocketServer } from "ws";
import type { SessionHub } from "../acp/hub.ts";
import { PhoneConnection } from "../acp/phone.ts";
import { logOnce } from "../log_once.ts";
import type { Ed25519Keypair } from "../pairing/crypto.ts";
import { getOrCreateEd25519Keypair } from "../pairing/storage.ts";
import {
  encapsulateMlKem768,
  type KeyPair,
  keyPairFromPrivate,
  MAX_DATA_BYTES,
  MessageReader,
  MLKEM768_EK_LEN,
  NoiseError,
  Responder,
  sealData,
  sealMessage,
  x25519FromEd25519Seed,
  x25519PublicFromEd25519,
} from "./noise.ts";

/**
 * Where phones connect: WebSockets arriving through `tailscale serve` at
 * `…/baya-pair/<label>/direct`.
 *
 * Every frame is binary. The first two are a Noise IK handshake
 * (Noise_IK_25519_ChaChaPoly_SHA256, see noise.ts): the phone already knows
 * this computer's key from the pairing code, so one round trip authenticates
 * both sides with forward secrecy. The phone's first payload names its
 * Ed25519 identity, which must map to the static key it proved. After that,
 * every frame is a Noise transport message carrying (a piece of) one JSON-RPC
 * message, so nobody in between can read, forge, replay or reorder anything.
 */

/** Bytes a file stream may have waiting in the socket before it pauses. */
const SEND_BUFFER = 4 * 1024 * 1024;
export const PROLOGUE = Buffer.from("baya/1", "ascii");
const HANDSHAKE_TIMEOUT_MS = 10_000;
const PING_MS = 25_000;
const MAX_CONNECTIONS = 64;
/** Closed: the handshake or the transport failed. */
const CLOSE_NOISE = 4002;

export interface TransportStats {
  connectedPhones: number;
  postQuantumLinks: number;
  compressedLinks: number;
  quicLinks: number;
  directQuicLinks: number;
  relayedQuicLinks: number;
  zeroRttLinks: number;
  lastRttMs: number | null;
  bytesSent: number;
  bytesReceived: number;
  bytesUncompressedSent: number;
}

const globalStats = {
  bytesSent: 0,
  bytesReceived: 0,
  bytesUncompressedSent: 0,
};

interface ActiveLinkStats {
  postQuantum: boolean;
  compressed: boolean;
  quic: boolean;
  relayed: boolean;
  zeroRtt: boolean;
  rttMs: number | null;
}

const activeLinks = new Set<ActiveLinkStats>();

/** Registers a non-WebSocket transport link (e.g. BayaQUIC UDP) into shared telemetry. */
export function registerExternalLink(options: {
  postQuantum: boolean;
  compressed: boolean;
  quic?: boolean;
  relayed?: boolean;
  zeroRtt?: boolean;
}): {
  record: (
    rttMs: number | null,
    bytesSent: number,
    bytesReceived: number,
    bytesUncompressedSent: number,
  ) => void;
  setRelayed: (relayed: boolean) => void;
  dispose: () => void;
} {
  const link: ActiveLinkStats = {
    postQuantum: options.postQuantum,
    compressed: options.compressed,
    quic: options.quic ?? false,
    relayed: options.relayed ?? false,
    zeroRtt: options.zeroRtt ?? false,
    rttMs: null,
  };
  activeLinks.add(link);
  return {
    record: (rttMs, bytesSent, bytesReceived, bytesUncompressedSent) => {
      if (rttMs !== null) link.rttMs = rttMs;
      globalStats.bytesSent += bytesSent;
      globalStats.bytesReceived += bytesReceived;
      globalStats.bytesUncompressedSent += bytesUncompressedSent;
    },
    setRelayed: (relayed) => {
      link.relayed = relayed;
    },
    dispose: () => {
      activeLinks.delete(link);
    },
  };
}

/** Live host-wide transport telemetry for `_baya/observability`. */
export function transportStats(): TransportStats {
  let postQuantumLinks = 0;
  let compressedLinks = 0;
  let quicLinks = 0;
  let directQuicLinks = 0;
  let relayedQuicLinks = 0;
  let zeroRttLinks = 0;
  let rttSum = 0;
  let rttCount = 0;
  for (const link of activeLinks) {
    if (link.postQuantum) postQuantumLinks++;
    if (link.compressed) compressedLinks++;
    if (link.quic) {
      quicLinks++;
      if (link.relayed) relayedQuicLinks++;
      else directQuicLinks++;
    }
    if (link.zeroRtt) zeroRttLinks++;
    if (link.rttMs !== null) {
      rttSum += link.rttMs;
      rttCount++;
    }
  }
  return {
    connectedPhones: activeLinks.size,
    postQuantumLinks,
    compressedLinks,
    quicLinks,
    directQuicLinks,
    relayedQuicLinks,
    zeroRttLinks,
    lastRttMs: rttCount > 0 ? Math.round(rttSum / rttCount) : null,
    bytesSent: globalStats.bytesSent,
    bytesReceived: globalStats.bytesReceived,
    bytesUncompressedSent: globalStats.bytesUncompressedSent,
  };
}

/**
 * 3-tier priority outbound queue sitting strictly *before* Noise encryption so
 * urgent control/RPC frames preempt bulk terminal bursts & file downloads
 * without ever violating Noise's monotonic nonce order.
 */
class PrioritySender {
  private readonly urgent: (() => void)[] = [];
  private readonly normal: (() => void)[] = [];
  private readonly bulk: (() => void)[] = [];
  private draining = false;
  private closed = false;

  enqueue(priority: 0 | 1 | 2, task: () => void): void {
    if (this.closed) return;
    if (priority === 0) this.urgent.push(task);
    else if (priority === 1) this.normal.push(task);
    else this.bulk.push(task);
    if (!this.draining) {
      this.draining = true;
      queueMicrotask(() => this.drain());
    }
  }

  private drain(): void {
    while (!this.closed) {
      const next = this.urgent.shift() ?? this.normal.shift() ?? this.bulk.shift();
      if (!next) break;
      next();
    }
    this.draining = false;
  }

  close(): void {
    this.closed = true;
    this.urgent.length = 0;
    this.normal.length = 0;
    this.bulk.length = 0;
  }
}

export class DirectServer {
  private readonly wss = new WebSocketServer({ noServer: true, maxPayload: 1024 * 1024 });
  private readonly hub: SessionHub;
  private identity: Promise<{ ed25519: Ed25519Keypair; noise: KeyPair }> | null = null;

  constructor(hub: SessionHub) {
    this.hub = hub;
  }

  /** Accepts a WebSocket upgrade from one of the pairing listeners. */
  handleUpgrade(request: IncomingMessage, socket: Duplex, head: Buffer): void {
    if (this.wss.clients.size >= MAX_CONNECTIONS) {
      socket.destroy();
      return;
    }
    this.wss.handleUpgrade(request, socket, head, (ws) => this.accept(ws));
  }

  private keys(): Promise<{ ed25519: Ed25519Keypair; noise: KeyPair }> {
    this.identity ??= getOrCreateEd25519Keypair()
      .then((ed25519) => ({
        ed25519,
        noise: keyPairFromPrivate(x25519FromEd25519Seed(ed25519.secretKey)),
      }))
      .catch((error: unknown) => {
        // Allow a subsequent connection to retry if the keyring was temporarily locked.
        this.identity = null;
        throw error;
      });
    return this.identity;
  }

  private accept(socket: WebSocket): void {
    socket.on("error", () => {
      // Closed or reset sockets are handled by the close listener.
    });
    const timer = setTimeout(() => socket.terminate(), HANDSHAKE_TIMEOUT_MS);
    socket.once("close", () => clearTimeout(timer));
    let hello: { raw: RawData; isBinary: boolean } | null = null;
    const queued: { raw: RawData; isBinary: boolean }[] = [];
    const onEarlyMessage = (raw: RawData, isBinary: boolean) => {
      if (!hello) {
        hello = { raw, isBinary };
        void this.keys().then(
          ({ noise }) => {
            clearTimeout(timer);
            socket.off("message", onEarlyMessage);
            if (socket.readyState !== socket.OPEN) return;
            try {
              if (!hello!.isBinary) throw new NoiseError("Expected a handshake.");
              this.handshake(socket, noise, toBuffer(hello!.raw), queued);
            } catch {
              // Most often a phone that paired with an earlier key of this
              // computer: say so, or the phone just never gets in.
              logOnce(
                "handshake",
                "A phone reached this host but the encrypted handshake failed; if it keeps happening, the phone holds an old key of this computer: pair it again.",
              );
              socket.close(CLOSE_NOISE, "handshake");
            }
          },
          () => {
            clearTimeout(timer);
            socket.off("message", onEarlyMessage);
            if (socket.readyState === socket.OPEN) socket.close(1011, "identity unavailable");
          },
        );
      } else if (queued.length < 32) {
        queued.push({ raw, isBinary });
      }
    };
    socket.on("message", onEarlyMessage);
  }

  private handshake(
    socket: WebSocket,
    noise: KeyPair,
    hello: Buffer,
    queued: { raw: RawData; isBinary: boolean }[] = [],
  ): void {
    const responder = new Responder({ prologue: PROLOGUE, staticKey: noise });
    const { payload, remoteStatic } = responder.readMessage(hello);
    const claim = JSON.parse(payload.toString("utf8")) as {
      ed25519?: unknown;
      pqEk?: unknown;
    };
    if (typeof claim.ed25519 !== "string") {
      throw new NoiseError("The phone's identity is missing.");
    }
    const phoneKey = Buffer.from(claim.ed25519, "base64");
    if (phoneKey.length !== 32 || !x25519PublicFromEd25519(phoneKey).equals(remoteStatic)) {
      throw new NoiseError("The phone's identity does not match its key.");
    }
    const replyPayload: Record<string, unknown> = {
      compress: "deflate",
      priorityMux: true,
    };
    let pqSharedKey: Buffer | null = null;
    if (typeof claim.pqEk === "string") {
      const ekBytes = Buffer.from(claim.pqEk, "base64");
      if (ekBytes.length === MLKEM768_EK_LEN) {
        const encap = encapsulateMlKem768(ekBytes);
        pqSharedKey = encap.sharedKey;
        replyPayload["pqSuite"] = "ml-kem-768";
        replyPayload["pqCt"] = encap.ciphertext.toString("base64");
      }
    }
    const { message, session } = responder.writeMessage(
      Buffer.from(JSON.stringify(replyPayload)),
      pqSharedKey,
    );
    socket.send(message);

    const linkStat: ActiveLinkStats = {
      postQuantum: session.postQuantum,
      compressed: true,
      quic: false,
      relayed: false,
      zeroRtt: false,
      rttMs: null,
    };
    activeLinks.add(linkStat);
    const sender = new PrioritySender();
    const reader = new MessageReader();
    const phone = new PhoneConnection({
      key: phoneKey.toString("base64"),
      hub: this.hub,
      send: (json) => {
        if (socket.readyState !== socket.OPEN) return;
        const raw = Buffer.from(JSON.stringify(json));
        const isUrgent = raw.length < 8192;
        sender.enqueue(isUrgent ? 0 : 1, () => {
          if (socket.readyState !== socket.OPEN) return;
          globalStats.bytesUncompressedSent += raw.length;
          for (const frame of sealMessage(session.send, raw, { compress: true })) {
            globalStats.bytesSent += frame.length;
            socket.send(frame);
          }
        });
      },
      close: (code, reason) => socket.close(code, reason),
      sendData: async (stream, offset, bytes, buffer = SEND_BUFFER) => {
        // Slice payloads larger than one Noise transport frame while honouring
        // socket backpressure and yielding to urgent control/RPC frames.
        let sent = 0;
        do {
          while (socket.readyState === socket.OPEN && socket.bufferedAmount > buffer) {
            await new Promise((resolve) => setTimeout(resolve, 10));
          }
          if (socket.readyState !== socket.OPEN) throw new Error("The phone disconnected.");
          const chunk = bytes.subarray(sent, sent + MAX_DATA_BYTES);
          const chunkOffset = offset + sent;
          await new Promise<void>((resolve, reject) => {
            sender.enqueue(2, () => {
              if (socket.readyState !== socket.OPEN) {
                reject(new Error("The phone disconnected."));
                return;
              }
              globalStats.bytesUncompressedSent += chunk.length;
              const frame = sealData(session.send, stream, chunkOffset, chunk, {
                compress: true,
              });
              globalStats.bytesSent += frame.length;
              socket.send(frame);
              resolve();
            });
          });
          sent += chunk.length;
        } while (sent < bytes.length);
      },
    });
    // A phone that drops off the network without closing (sleep, lost
    // signal) leaves a socket that never errors; one missed pong ends it.
    let answered = true;
    let pingSentAt = 0;
    socket.on("pong", () => {
      answered = true;
      if (pingSentAt > 0) {
        linkStat.rttMs = Math.max(1, Date.now() - pingSentAt);
      }
    });
    const ping = setInterval(() => {
      if (!answered) return socket.terminate();
      answered = false;
      pingSentAt = Date.now();
      socket.ping();
    }, PING_MS);
    const onMessage = (raw: RawData, isBinary: boolean) => {
      try {
        if (!isBinary) throw new NoiseError("Expected a binary frame.");
        const buf = toBuffer(raw);
        globalStats.bytesReceived += buf.length;
        const message = reader.read(session.receive, buf);
        if (message === null) return;
        if (Buffer.isBuffer(message)) phone.receive(JSON.parse(message.toString("utf8")));
        else phone.receiveData(message);
      } catch (error) {
        if (!(error instanceof NoiseError) && !(error instanceof SyntaxError)) throw error;
        // A failed frame leaves the counters out of step: the stream is over.
        socket.close(CLOSE_NOISE, "transport");
      }
    };
    socket.on("message", onMessage);
    socket.on("close", () => {
      clearInterval(ping);
      sender.close();
      activeLinks.delete(linkStat);
      phone.closed();
    });
    for (const item of queued) {
      if (socket.readyState !== socket.OPEN) break;
      onMessage(item.raw, item.isBinary);
    }
  }
}

function toBuffer(raw: RawData): Buffer {
  if (Buffer.isBuffer(raw)) return raw;
  if (Array.isArray(raw)) return Buffer.concat(raw);
  return Buffer.from(raw);
}
