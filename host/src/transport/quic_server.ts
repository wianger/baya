/**
 * BayaQUIC v1: Encrypted multi-stream UDP transport over Noise_IKpq.
 *
 * Eliminates TCP head-of-line blocking across independent logical streams:
 *   - Stream 0: Urgent interactive control & terminal input
 *   - Stream 1: Chat JSON-RPC (deflateRaw compressed when >= 1 KiB)
 *   - Stream 100+: Independent per-terminal & per-file binary DataFrame streams
 *
 * Every post-handshake datagram uses a 16-byte authenticated header as AAD and
 * ChaCha20-Poly1305 with `packetNum` as the AEAD nonce, allowing out-of-order
 * decryption, independent per-stream selective retransmission (ARQ), and
 * seamless QUIC-style connection migration by `connId` across Wi-Fi <-> 5G.
 */
import { createCipheriv, createDecipheriv } from "node:crypto";
import { createSocket, type RemoteInfo, type Socket } from "node:dgram";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import type { SessionHub } from "../acp/hub.ts";
import { PhoneConnection } from "../acp/phone.ts";
import { logOnce } from "../log_once.ts";
import type { Ed25519Keypair } from "../pairing/crypto.ts";
import { getOrCreateEd25519Keypair } from "../pairing/storage.ts";
import { CongestionWindow, LossTracker, Pacer, ReplayWindow } from "./congestion.ts";
import { PROLOGUE, registerExternalLink } from "./direct_server.ts";
import {
  encapsulateMlKem768,
  type KeyPair,
  keyPairFromPrivate,
  MLKEM768_EK_LEN,
  NoiseError,
  Responder,
  x25519FromEd25519Seed,
  x25519PublicFromEd25519,
} from "./noise.ts";

export const QUIC_MTU = 1200;
const HANDSHAKE_CHUNK = 1150;
const HEADER_LEN = 16;
const TAG_LEN = 16;
const MAX_PAYLOAD = QUIC_MTU - HEADER_LEN - TAG_LEN; // 1168 bytes
const COMPRESS_THRESHOLD = 512;
const MAX_MESSAGE_BYTES = 32 * 1024 * 1024;
/** Maximum out-of-order chunks buffered per stream and total bytes across streams. */
const MAX_RECV_BUFFERED_CHUNKS_PER_STREAM = 512;
const MAX_RECV_BUFFERED_BYTES_TOTAL = 4 * 1024 * 1024;
/** Bytes in flight (sent, not yet acknowledged) before a file sender waits. */
const SEND_WINDOW = 512 * 1024;
/** A data frame larger than this is split so one call cannot overrun the window. */
const SEND_PIECE = 64 * 1024;
const IDLE_TIMEOUT_MS = 65_000;
const MAX_SESSIONS = 64;

const PKT_HANDSHAKE_INIT = 0x01;
const PKT_HANDSHAKE_RESP = 0x02;
const PKT_STREAM = 0x03;
const PKT_ACK = 0x04;
const PKT_PING = 0x05;
const PKT_PONG = 0x06;
const PKT_CLOSE = 0x07;

const FLAG_FIN = 0x01;
const FLAG_COMPRESSED = 0x02;
const FLAG_DATA_FRAME = 0x04;

function nonceFromPacketNum(packetNum: number): Buffer {
  const n = Buffer.alloc(12);
  n.writeBigUInt64LE(BigInt(packetNum >>> 0), 4);
  return n;
}

function sealPacket(key: Buffer, header: Buffer, plaintext: Uint8Array): Buffer {
  const packetNum = header.readUInt32BE(5);
  const cipher = createCipheriv("chacha20-poly1305", key, nonceFromPacketNum(packetNum), {
    authTagLength: TAG_LEN,
  });
  cipher.setAAD(header);
  const encrypted = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  return Buffer.concat([header, encrypted, cipher.getAuthTag()]);
}

function openPacket(key: Buffer, datagram: Buffer): { header: Buffer; plaintext: Buffer } {
  if (datagram.length < HEADER_LEN + TAG_LEN) throw new NoiseError("Short QUIC packet.");
  const header = datagram.subarray(0, HEADER_LEN);
  const body = datagram.subarray(HEADER_LEN, datagram.length - TAG_LEN);
  const tag = datagram.subarray(datagram.length - TAG_LEN);
  const packetNum = header.readUInt32BE(5);
  const decipher = createDecipheriv("chacha20-poly1305", key, nonceFromPacketNum(packetNum), {
    authTagLength: TAG_LEN,
  });
  decipher.setAAD(header);
  decipher.setAuthTag(tag);
  try {
    const plaintext = Buffer.concat([decipher.update(body), decipher.final()]);
    return { header, plaintext };
  } catch {
    throw new NoiseError("QUIC packet authentication failed.");
  }
}

function buildHeader(
  type: number,
  connId: number,
  packetNum: number,
  streamId: number,
  streamSeq: number,
  flags: number,
): Buffer {
  const h = Buffer.alloc(HEADER_LEN);
  h[0] = type;
  h.writeUInt32BE(connId >>> 0, 1);
  h.writeUInt32BE(packetNum >>> 0, 5);
  h.writeUInt16BE(streamId & 0xffff, 9);
  h.writeUInt32BE(streamSeq >>> 0, 11);
  h[15] = flags & 0xff;
  return h;
}

interface PendingHandshake {
  chunks: Map<number, Buffer>;
  total: number;
  updatedAt: number;
}

interface UnackedChunk {
  streamId: number;
  streamSeq: number;
  flags: number;
  payload: Buffer;
  /** Payload bytes, for the send window. */
  bytes: number;
  sentAt: number;
  retries: number;
}

interface RecvStreamState {
  nextSeq: number;
  buffered: Map<number, { flags: number; payload: Buffer }>;
  msgPieces: Buffer[];
  msgSize: number;
  msgFlags: number;
}

export class QuicPeerSession {
  readonly connId: number;
  address: string;
  port: number;
  private readonly socket: Socket;
  private readonly sendKey: Buffer;
  private readonly recvKey: Buffer;
  private readonly phone: PhoneConnection;
  private readonly onClosed: () => void;
  private readonly unregisterStats: () => void;
  private readonly updateStats: (
    rttMs: number | null,
    tx: number,
    rx: number,
    rawTx: number,
  ) => void;

  private nextPacketNum = 1;
  private inFlight = 0;
  private readonly congestion = new CongestionWindow();
  private readonly pacer = new Pacer();
  private readonly loss = new LossTracker();
  private readonly windowWaiters: { resolve: () => void; timer: NodeJS.Timeout }[] = [];
  private readonly streamSendSeq = new Map<number, number>();
  private readonly unacked = new Map<string, UnackedChunk>();
  private readonly recvStreams = new Map<number, RecvStreamState>();
  private recvBufferedBytes = 0;
  private readonly replayWindow = new ReplayWindow();
  private lastActivity = performance.now();
  private rttMs = 60;
  private closed = false;
  private readonly tickTimer: NodeJS.Timeout;

  constructor(options: {
    connId: number;
    address: string;
    port: number;
    socket: Socket;
    sendKey: Buffer;
    recvKey: Buffer;
    postQuantum: boolean;
    phoneKeyBase64: string;
    hub: SessionHub;
    onClosed: () => void;
  }) {
    this.connId = options.connId;
    this.address = options.address;
    this.port = options.port;
    this.socket = options.socket;
    this.sendKey = options.sendKey;
    this.recvKey = options.recvKey;
    this.onClosed = options.onClosed;

    const reg = registerExternalLink({
      postQuantum: options.postQuantum,
      compressed: true,
      quic: true,
    });
    this.unregisterStats = reg.dispose;
    this.updateStats = reg.record;

    this.phone = new PhoneConnection({
      key: options.phoneKeyBase64,
      hub: options.hub,
      send: (json) => {
        if (this.closed) return;
        const raw = Buffer.from(JSON.stringify(json));
        const streamId = raw.length < 4096 ? 0 : 1;
        this.sendStreamMessage(streamId, raw, false);
      },
      sendData: (stream, offset, bytes) => this.sendData(stream, offset, bytes),
      close: (code, reason) => this.close(code, reason),
    });

    this.tickTimer = setInterval(() => this.tick(), 60);
    this.tickTimer.unref();
  }

  /** Streams file bytes as data frames, waiting for the window and pacer. */
  async sendData(stream: number, offset: number, bytes: Buffer): Promise<void> {
    if (this.closed) throw new Error("QUIC session closed.");
    const streamId = 100 + (stream % 60000);
    if (bytes.length === 0) {
      await this.waitForWindow(12);
      await this.pace(12);
      const header = Buffer.alloc(12);
      header.writeUInt32BE(stream >>> 0, 0);
      header.writeBigUInt64BE(BigInt(offset), 4);
      this.sendStreamMessage(streamId, header, true);
      return;
    }
    for (let sent = 0; sent < bytes.length; sent += SEND_PIECE) {
      const piece = bytes.subarray(sent, Math.min(bytes.length, sent + SEND_PIECE));
      await this.waitForWindow(piece.length + 12);
      await this.pace(piece.length + 12);
      const header = Buffer.alloc(12);
      header.writeUInt32BE(stream >>> 0, 0);
      header.writeBigUInt64BE(BigInt(offset + sent), 4);
      this.sendStreamMessage(streamId, Buffer.concat([header, piece]), true);
    }
  }

  private nextSeq(streamId: number): number {
    const seq = this.streamSendSeq.get(streamId) ?? 0;
    this.streamSendSeq.set(streamId, (seq + 1) >>> 0);
    return seq;
  }

  private sendRaw(packet: Buffer, rawBytes = 0): void {
    if (this.closed) return;
    this.updateStats(this.rttMs, packet.length, 0, rawBytes);
    this.socket.send(packet, this.port, this.address);
  }

  sendStreamMessage(streamId: number, raw: Buffer, isDataFrame: boolean): void {
    if (this.closed) return;
    let body = raw;
    let baseFlags = isDataFrame ? FLAG_DATA_FRAME : 0;
    if (raw.length >= COMPRESS_THRESHOLD) {
      const deflated = deflateRawSync(raw, { level: 3 });
      if (deflated.length + 12 < raw.length) {
        body = deflated;
        baseFlags |= FLAG_COMPRESSED;
      }
    }
    let offset = 0;
    do {
      const slice = body.subarray(offset, offset + MAX_PAYLOAD);
      offset += slice.length;
      const fin = offset >= body.length;
      const flags = baseFlags | (fin ? FLAG_FIN : 0);
      const seq = this.nextSeq(streamId);
      const key = `${streamId}:${seq}`;
      const chunk: UnackedChunk = {
        streamId,
        streamSeq: seq,
        flags,
        payload: Buffer.from(slice),
        bytes: slice.length,
        sentAt: performance.now(),
        retries: 0,
      };
      this.unacked.set(key, chunk);
      this.inFlight += slice.length;
      const header = buildHeader(
        PKT_STREAM,
        this.connId,
        this.nextPacketNum++,
        streamId,
        seq,
        flags,
      );
      this.sendRaw(sealPacket(this.sendKey, header, slice), fin ? raw.length : 0);
    } while (offset < body.length);
  }

  receiveDatagram(datagram: Buffer, rinfo: RemoteInfo): void {
    if (this.closed) return;
    let header: Buffer;
    let plaintext: Buffer;
    try {
      ({ header, plaintext } = openPacket(this.recvKey, datagram));
    } catch {
      return; // Invalid tag or spoofed packet: silently drop per QUIC RFC 9000.
    }
    const packetNum = header.readUInt32BE(5);
    if (!this.replayWindow.accept(packetNum)) return;

    // Authenticated QUIC connection migration: seamlessly follow Wi-Fi <-> 5G IP/port changes.
    this.address = rinfo.address;
    this.port = rinfo.port;
    this.lastActivity = performance.now();
    this.updateStats(this.rttMs, 0, datagram.length, 0);

    const type = header[0]!;
    if (type === PKT_STREAM) {
      const streamId = header.readUInt16BE(9);
      const streamSeq = header.readUInt32BE(11);
      const flags = header[15]!;
      if (this.handleStreamChunk(streamId, streamSeq, flags, plaintext)) {
        this.sendAck(streamId, streamSeq);
      }
    } else if (type === PKT_ACK) {
      if (plaintext.length >= 2) {
        const count = plaintext.readUInt16BE(0);
        const now = performance.now();
        for (let i = 0; i < count && 2 + (i + 1) * 6 <= plaintext.length; i++) {
          const sid = plaintext.readUInt16BE(2 + i * 6);
          const seq = plaintext.readUInt32BE(4 + i * 6);
          const key = `${sid}:${seq}`;
          if (this.loss.onAck(sid, seq)) this.fastRetransmit(sid);
          const item = this.unacked.get(key);
          if (item) {
            if (item.retries === 0) {
              const sample = Math.max(1, now - item.sentAt);
              this.rttMs = Math.round(this.rttMs * 0.75 + sample * 0.25);
            }
            this.unacked.delete(key);
            this.inFlight = Math.max(0, this.inFlight - item.bytes);
            this.congestion.onAck(item.bytes);
            this.wakeWindow();
          }
        }
      }
    } else if (type === PKT_PING) {
      const pongHeader = buildHeader(PKT_PONG, this.connId, this.nextPacketNum++, 0, 0, 0);
      this.sendRaw(sealPacket(this.sendKey, pongHeader, plaintext));
    } else if (type === PKT_CLOSE) {
      this.destroy();
    }
  }

  private sendAck(streamId: number, streamSeq: number): void {
    const body = Buffer.alloc(8);
    body.writeUInt16BE(1, 0);
    body.writeUInt16BE(streamId & 0xffff, 2);
    body.writeUInt32BE(streamSeq >>> 0, 4);
    const header = buildHeader(PKT_ACK, this.connId, this.nextPacketNum++, 0, 0, 0);
    this.sendRaw(sealPacket(this.sendKey, header, body));
  }

  private handleStreamChunk(
    streamId: number,
    seq: number,
    flags: number,
    payload: Buffer,
  ): boolean {
    let st = this.recvStreams.get(streamId);
    if (!st) {
      st = { nextSeq: 0, buffered: new Map(), msgPieces: [], msgSize: 0, msgFlags: 0 };
      this.recvStreams.set(streamId, st);
    }
    if (seq < st.nextSeq) return true; // Duplicate retransmit on this stream: still ACK it.
    if (st.buffered.has(seq)) return true; // Already buffered: still ACK it.
    if (
      seq !== st.nextSeq &&
      (st.buffered.size >= MAX_RECV_BUFFERED_CHUNKS_PER_STREAM ||
        this.recvBufferedBytes + payload.length > MAX_RECV_BUFFERED_BYTES_TOTAL)
    ) {
      return false; // Reorder buffer full: drop without ACKing so sender retransmits later.
    }
    st.buffered.set(seq, { flags, payload });
    this.recvBufferedBytes += payload.length;
    while (st.buffered.has(st.nextSeq)) {
      const entry = st.buffered.get(st.nextSeq)!;
      st.buffered.delete(st.nextSeq);
      this.recvBufferedBytes = Math.max(0, this.recvBufferedBytes - entry.payload.length);
      st.nextSeq = (st.nextSeq + 1) >>> 0;
      if (st.msgPieces.length === 0) st.msgFlags = entry.flags;
      st.msgSize += entry.payload.length;
      if (st.msgSize > MAX_MESSAGE_BYTES) {
        this.close(4002, "message too large");
        return true;
      }
      st.msgPieces.push(entry.payload);
      if ((entry.flags & FLAG_FIN) !== 0) {
        const joined = Buffer.concat(st.msgPieces);
        const msgFlags = st.msgFlags | entry.flags;
        st.msgPieces = [];
        st.msgSize = 0;
        st.msgFlags = 0;
        this.deliverMessage(joined, msgFlags);
      }
    }
    return true;
  }

  private deliverMessage(raw: Buffer, flags: number): void {
    let body = raw;
    if ((flags & FLAG_COMPRESSED) !== 0) {
      try {
        body = inflateRawSync(raw, { maxOutputLength: MAX_MESSAGE_BYTES });
      } catch {
        this.close(4002, "bad deflate");
        return;
      }
    }
    if ((flags & FLAG_DATA_FRAME) !== 0) {
      if (body.length < 12) return;
      const stream = body.readUInt32BE(0);
      const offset = Number(body.readBigUInt64BE(4));
      this.phone.receiveData({ stream, offset, bytes: body.subarray(12) });
      return;
    }
    try {
      this.phone.receive(JSON.parse(body.toString("utf8")));
    } catch {
      this.close(4002, "bad json");
    }
  }

  private tick(): void {
    if (this.closed) return;
    const now = performance.now();
    if (now - this.lastActivity > IDLE_TIMEOUT_MS) {
      this.destroy();
      return;
    }
    const rto = Math.max(120, Math.min(1200, this.rttMs * 2 + 40));
    let lost = false;
    for (const [key, item] of this.unacked) {
      if (now - item.sentAt < rto) continue;
      if (item.retries >= 12) {
        this.unacked.delete(key);
        this.destroy();
        return;
      }
      item.retries++;
      item.sentAt = now;
      lost = true;
      const header = buildHeader(
        PKT_STREAM,
        this.connId,
        this.nextPacketNum++,
        item.streamId,
        item.streamSeq,
        item.flags,
      );
      this.sendRaw(sealPacket(this.sendKey, header, item.payload));
    }
    if (lost) this.congestion.onLoss();
  }

  /**
   * Releases [bytes] at roughly the congestion window per RTT, so a file
   * does not leave as one UDP burst when an ACK opens the window.
   */
  private async pace(bytes: number): Promise<void> {
    while (!this.closed) {
      const rate =
        Math.max(64 * 1024, Math.min(SEND_WINDOW, this.congestion.bytes)) /
        Math.max(0.002, this.rttMs / 1000);
      const wait = this.pacer.delay(bytes, rate);
      if (wait === 0) {
        this.pacer.spend(bytes, rate);
        return;
      }
      await new Promise((resolve) => setTimeout(resolve, Math.min(20, Math.max(1, wait))));
    }
    throw new Error("QUIC session closed.");
  }

  /** Resends the missing chunks on [streamId] detected by fast retransmit. */
  private fastRetransmit(streamId: number): void {
    const high = this.loss.acked(streamId);
    const now = performance.now();
    let resent = false;
    for (const [key, item] of this.unacked) {
      if (item.streamId !== streamId || item.streamSeq >= high) continue;
      if (item.retries >= 12) {
        this.unacked.delete(key);
        this.destroy();
        return;
      }
      item.retries++;
      item.sentAt = now;
      resent = true;
      const header = buildHeader(
        PKT_STREAM,
        this.connId,
        this.nextPacketNum++,
        item.streamId,
        item.streamSeq,
        item.flags,
      );
      this.sendRaw(sealPacket(this.sendKey, header, item.payload));
    }
    if (resent) this.congestion.onLoss();
  }

  /** Waits until this many more payload bytes fit in the window. */
  private async waitForWindow(bytes: number): Promise<void> {
    while (!this.closed && this.inFlight + bytes > Math.min(SEND_WINDOW, this.congestion.bytes)) {
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => {
          const index = this.windowWaiters.findIndex((item) => item.timer === timer);
          if (index >= 0) this.windowWaiters.splice(index, 1);
          this.congestion.onTimeout();
          reject(new Error("The phone stopped acknowledging file data."));
        }, 30_000);
        timer.unref?.();
        this.windowWaiters.push({ resolve, timer });
      });
    }
    if (this.closed) throw new Error("QUIC session closed.");
  }

  private wakeWindow(): void {
    for (const item of this.windowWaiters.splice(0)) {
      clearTimeout(item.timer);
      item.resolve();
    }
  }

  close(code: number, reason: string): void {
    if (this.closed) return;
    const reasonBytes = Buffer.from(reason, "utf8").subarray(0, 200);
    const body = Buffer.alloc(2 + reasonBytes.length);
    body.writeUInt16BE(code & 0xffff, 0);
    reasonBytes.copy(body, 2);
    const header = buildHeader(PKT_CLOSE, this.connId, this.nextPacketNum++, 0, 0, 0);
    this.sendRaw(sealPacket(this.sendKey, header, body));
    this.destroy();
  }

  destroy(): void {
    if (this.closed) return;
    this.closed = true;
    clearInterval(this.tickTimer);
    this.wakeWindow();
    this.unacked.clear();
    this.recvStreams.clear();
    this.recvBufferedBytes = 0;
    this.unregisterStats();
    this.phone.closed();
    this.onClosed();
  }
}

let activeQuicPort = 0;

/** Returns the active BayaQUIC UDP listening port, or 0 if not listening. */
export function quicListenPort(): number {
  return activeQuicPort;
}

export class QuicDirectServer {
  private readonly hub: SessionHub;
  private readonly fixedKeypair: Ed25519Keypair | undefined;
  private socket: Socket | null = null;
  private identity: Promise<{ ed25519: Ed25519Keypair; noise: KeyPair }> | null = null;
  private readonly sessions = new Map<number, QuicPeerSession>();
  private readonly handshakes = new Map<string, PendingHandshake>();
  private boundPort = 0;

  constructor(hub: SessionHub, keypair?: Ed25519Keypair) {
    this.hub = hub;
    this.fixedKeypair = keypair;
  }

  get port(): number {
    return this.boundPort;
  }

  async start(port: number, host = "0.0.0.0"): Promise<number> {
    const sock = createSocket("udp4");
    this.socket = sock;
    sock.on("error", () => {
      // Non-fatal UDP errors are logged once or ignored.
    });
    sock.on("message", (msg, rinfo) => this.onDatagram(msg, rinfo));
    await new Promise<void>((resolve, reject) => {
      sock.once("error", reject);
      sock.bind(port, host, () => {
        sock.off("error", reject);
        resolve();
      });
    });
    this.boundPort = sock.address().port;
    if (!this.fixedKeypair) activeQuicPort = this.boundPort;
    return this.boundPort;
  }

  private keys(): Promise<{ ed25519: Ed25519Keypair; noise: KeyPair }> {
    if (this.fixedKeypair) {
      this.identity ??= Promise.resolve({
        ed25519: this.fixedKeypair,
        noise: keyPairFromPrivate(x25519FromEd25519Seed(this.fixedKeypair.secretKey)),
      });
      return this.identity;
    }
    this.identity ??= getOrCreateEd25519Keypair()
      .then((ed25519) => ({
        ed25519,
        noise: keyPairFromPrivate(x25519FromEd25519Seed(ed25519.secretKey)),
      }))
      .catch((error: unknown) => {
        this.identity = null;
        throw error;
      });
    return this.identity;
  }

  private onDatagram(msg: Buffer, rinfo: RemoteInfo): void {
    if (msg.length < 7) return;
    const type = msg[0]!;
    const connId = msg.readUInt32BE(1);

    if (type === PKT_HANDSHAKE_INIT) {
      const chunkIdx = msg[5]!;
      const chunkCount = msg[6]!;
      if (chunkCount === 0 || chunkCount > 8 || chunkIdx >= chunkCount) return;
      const key = `${rinfo.address}:${rinfo.port}:${connId}`;
      let pending = this.handshakes.get(key);
      if (!pending || pending.total !== chunkCount) {
        pending = { chunks: new Map(), total: chunkCount, updatedAt: Date.now() };
        this.handshakes.set(key, pending);
      }
      pending.chunks.set(chunkIdx, Buffer.from(msg.subarray(7)));
      pending.updatedAt = Date.now();
      if (pending.chunks.size === pending.total) {
        const parts: Buffer[] = [];
        for (let i = 0; i < pending.total; i++) parts.push(pending.chunks.get(i)!);
        this.handshakes.delete(key);
        void this.completeHandshake(connId, Buffer.concat(parts), rinfo);
      }
      // Prune stale incomplete handshakes.
      const cutoff = Date.now() - 10_000;
      for (const [k, v] of this.handshakes) {
        if (v.updatedAt < cutoff) this.handshakes.delete(k);
      }
      return;
    }

    const session = this.sessions.get(connId);
    if (session) session.receiveDatagram(msg, rinfo);
  }

  private async completeHandshake(connId: number, hello: Buffer, rinfo: RemoteInfo): Promise<void> {
    if (!this.socket) return;
    if (this.sessions.size >= MAX_SESSIONS && !this.sessions.has(connId)) return;
    try {
      const { noise } = await this.keys();
      const responder = new Responder({ prologue: PROLOGUE, staticKey: noise });
      const { payload, remoteStatic } = responder.readMessage(hello);
      const claim = JSON.parse(payload.toString("utf8")) as {
        ed25519?: unknown;
        pqEk?: unknown;
      };
      if (typeof claim.ed25519 !== "string") {
        throw new NoiseError("Phone identity missing.");
      }
      const phoneKey = Buffer.from(claim.ed25519, "base64");
      if (phoneKey.length !== 32 || !x25519PublicFromEd25519(phoneKey).equals(remoteStatic)) {
        throw new NoiseError("Phone identity mismatch.");
      }
      const replyPayload: Record<string, unknown> = {
        compress: "deflate",
        transport: "quic",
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
      const { message: reply, session } = responder.writeMessage(
        Buffer.from(JSON.stringify(replyPayload)),
        pqSharedKey,
      );

      this.sessions.get(connId)?.destroy();
      const peerSession = new QuicPeerSession({
        connId,
        address: rinfo.address,
        port: rinfo.port,
        socket: this.socket,
        sendKey: session.send.exportKey(),
        recvKey: session.receive.exportKey(),
        postQuantum: session.postQuantum,
        phoneKeyBase64: phoneKey.toString("base64"),
        hub: this.hub,
        onClosed: () => {
          if (this.sessions.get(connId) === peerSession) this.sessions.delete(connId);
        },
      });
      this.sessions.set(connId, peerSession);

      // Send chunked handshake reply over UDP.
      const total = Math.max(1, Math.ceil(reply.length / HANDSHAKE_CHUNK));
      for (let i = 0; i < total; i++) {
        const slice = reply.subarray(i * HANDSHAKE_CHUNK, (i + 1) * HANDSHAKE_CHUNK);
        const pkt = Buffer.alloc(7 + slice.length);
        pkt[0] = PKT_HANDSHAKE_RESP;
        pkt.writeUInt32BE(connId >>> 0, 1);
        pkt[5] = i;
        pkt[6] = total;
        slice.copy(pkt, 7);
        this.socket.send(pkt, rinfo.port, rinfo.address);
      }
    } catch {
      logOnce("quic-handshake", "A phone UDP/QUIC handshake failed.");
    }
  }

  close(): void {
    for (const session of [...this.sessions.values()]) session.destroy();
    this.sessions.clear();
    this.handshakes.clear();
    try {
      this.socket?.close();
    } catch {
      // Already closed.
    }
    this.socket = null;
    if (!this.fixedKeypair && activeQuicPort === this.boundPort) activeQuicPort = 0;
    this.boundPort = 0;
  }
}
