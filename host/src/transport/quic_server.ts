/**
 * BayaQUIC v2: Encrypted multi-stream UDP transport over Noise_IKpq + 0-RTT tickets.
 */
import { randomBytes } from "node:crypto";
import { createSocket, type RemoteInfo, type Socket } from "node:dgram";
import type { SessionHub } from "../acp/hub.ts";
import { logOnce } from "../log_once.ts";
import type { Ed25519Keypair } from "../pairing/crypto.ts";
import { getOrCreateEd25519Keypair } from "../pairing/storage.ts";
import { PROLOGUE } from "./direct_server.ts";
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
import {
  HANDSHAKE_CHUNK,
  MAX_SESSIONS,
  type PendingHandshake,
  PKT_CLOSE,
  PKT_HANDSHAKE_INIT,
  PKT_HANDSHAKE_RESP,
  PKT_PUNCH,
  QUIC_MTU,
} from "./quic_packet.ts";
import { QuicPeerSession } from "./quic_peer_session.ts";
import {
  buildZeroRttResp,
  deriveZeroRttKeys,
  encodeTicketPayload,
  PKT_HANDSHAKE_0RTT,
  SessionTicketStore,
  verifyZeroRttInit,
} from "./quic_tickets.ts";
import { type PublicUdpEndpoint, StunDiscovery } from "./stun.ts";
import {
  buildRelayRegister,
  deriveRelayRoomId,
  PKT_RELAY_ACK,
  PKT_RELAY_DATA,
  parseRelayEndpoint,
  readRelayUrl,
  unwrapRelayData,
  wrapRelayData,
} from "./udp_relay.ts";

export { PKT_PUNCH, QUIC_MTU, QuicPeerSession };

let activeQuicPort = 0;
let activeQuicServer: QuicDirectServer | null = null;

/** Returns the active BayaQUIC UDP listening port, or 0 if not listening. */
export function quicListenPort(): number {
  return activeQuicPort;
}

/** Returns our STUN-discovered public `quic://<ip>:<port>` endpoint, or null. */
export function publicQuicEndpoint(): string | null {
  const ep = activeQuicServer?.publicEndpoint;
  return ep ? `quic://${ep.address}:${ep.port}` : null;
}

/**
 * Triggers a NAT UDP hole-punch burst from the active BayaQUIC socket toward
 * [address]:[port] and returns our public reflexive endpoint (if discovered).
 */
export async function punchQuicPeer(
  address: string,
  port: number,
): Promise<{ endpoint: string | null }> {
  if (!activeQuicServer) return { endpoint: null };
  await activeQuicServer.refreshStun();
  activeQuicServer.punchPeer(address, port);
  return { endpoint: publicQuicEndpoint() };
}

export class QuicDirectServer {
  private readonly hub: SessionHub;
  private readonly fixedKeypair: Ed25519Keypair | undefined;
  private socket: Socket | null = null;
  private identity: Promise<{ ed25519: Ed25519Keypair; noise: KeyPair }> | null = null;
  private readonly sessions = new Map<number, QuicPeerSession>();
  private readonly handshakes = new Map<string, PendingHandshake>();
  private readonly tickets = new SessionTicketStore();
  private readonly stun = new StunDiscovery();
  private stunTimer: NodeJS.Timeout | null = null;
  private relayRoomId: Buffer | null = null;
  private relayTimer: NodeJS.Timeout | null = null;
  private boundPort = 0;

  constructor(hub: SessionHub, keypair?: Ed25519Keypair) {
    this.hub = hub;
    this.fixedKeypair = keypair;
  }

  get port(): number {
    return this.boundPort;
  }

  get publicEndpoint(): PublicUdpEndpoint | null {
    return this.stun.endpoint;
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
    if (!this.fixedKeypair) {
      activeQuicPort = this.boundPort;
      activeQuicServer = this;
    }
    if (!process.env["VITEST"] && !this.fixedKeypair) {
      void this.refreshStun();
      this.stunTimer = setInterval(() => void this.refreshStun(), 25_000);
      this.stunTimer.unref();
      const configuredRelay = parseRelayEndpoint(readRelayUrl() ?? undefined);
      if (configuredRelay) {
        void this.configureRelay(configuredRelay.host, configuredRelay.port);
      }
    }
    return this.boundPort;
  }

  /** Registers this host with a zero-trust stateless UDP relay for Symmetric NAT fallback. */
  async configureRelay(host: string, port: number): Promise<Buffer> {
    const { ed25519 } = await this.keys();
    const roomId = deriveRelayRoomId(ed25519.publicKey);
    this.relayRoomId = roomId;
    const regPkt = buildRelayRegister(roomId);
    const sendReg = () => {
      try {
        this.socket?.send(regPkt, port, host);
      } catch {
        // Best-effort keepalive.
      }
    };
    sendReg();
    if (this.relayTimer) clearInterval(this.relayTimer);
    this.relayTimer = setInterval(sendReg, 20_000);
    this.relayTimer.unref();
    return roomId;
  }

  /** Refreshes our public reflexive IPv4:port via STUN on the live QUIC socket. */
  async refreshStun(): Promise<PublicUdpEndpoint | null> {
    if (!this.socket) return null;
    return this.stun.probe(this.socket).catch(() => null);
  }

  /** Sends a small burst of UDP hole-punch datagrams to open our NAT pinhole to a peer. */
  punchPeer(address: string, port: number): void {
    if (!this.socket || !Number.isInteger(port) || port <= 0 || port > 65535) return;
    if (!/^\d{1,3}(?:\.\d{1,3}){3}$/u.test(address)) return;
    const punch = Buffer.alloc(16);
    punch[0] = PKT_PUNCH;
    randomBytes(15).copy(punch, 1);
    for (let i = 0; i < 4; i++) {
      const timer = setTimeout(() => {
        try {
          this.socket?.send(punch, port, address);
        } catch {
          // Best-effort hole punch.
        }
      }, i * 40);
      timer.unref?.();
    }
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

  private onDatagram(msg: Buffer, rinfo: RemoteInfo, viaRelay = false): void {
    if (!viaRelay && this.stun.handleDatagram(msg)) return;
    if (msg.length < 7) return;
    const type = msg[0]!;
    if (type === PKT_PUNCH || type === PKT_RELAY_ACK) return;
    if (type === PKT_RELAY_DATA && !viaRelay) {
      const unwrapped = unwrapRelayData(msg);
      if (unwrapped && this.relayRoomId && unwrapped.roomId.equals(this.relayRoomId)) {
        this.onDatagram(unwrapped.inner, rinfo, true);
      }
      return;
    }
    const connId = msg.readUInt32BE(1);

    if (type === PKT_HANDSHAKE_0RTT) {
      this.completeZeroRttHandshake(msg, rinfo, viaRelay);
      return;
    }

    if (type === PKT_HANDSHAKE_INIT) {
      const chunkIdx = msg[5]!;
      const chunkCount = msg[6]!;
      if (chunkCount === 0 || chunkCount > 8 || chunkIdx >= chunkCount) return;
      const key = `${rinfo.address}:${rinfo.port}:${connId}:${viaRelay ? "r" : "d"}`;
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
        void this.completeHandshake(connId, Buffer.concat(parts), rinfo, viaRelay);
      }
      // Prune stale incomplete handshakes.
      const cutoff = Date.now() - 10_000;
      for (const [k, v] of this.handshakes) {
        if (v.updatedAt < cutoff) this.handshakes.delete(k);
      }
      return;
    }

    const session = this.sessions.get(connId);
    if (session) session.receiveDatagram(msg, rinfo, viaRelay);
  }

  private async completeHandshake(
    connId: number,
    hello: Buffer,
    rinfo: RemoteInfo,
    viaRelay = false,
  ): Promise<void> {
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
        relayRoomId: viaRelay ? this.relayRoomId : null,
        configuredRelayRoomId: this.relayRoomId,
        onClosed: () => {
          if (this.sessions.get(connId) === peerSession) this.sessions.delete(connId);
        },
      });
      this.sessions.set(connId, peerSession);

      // Send chunked handshake reply over UDP (wrapped if arrived via zero-trust relay).
      const total = Math.max(1, Math.ceil(reply.length / HANDSHAKE_CHUNK));
      for (let i = 0; i < total; i++) {
        const slice = reply.subarray(i * HANDSHAKE_CHUNK, (i + 1) * HANDSHAKE_CHUNK);
        const pkt = Buffer.alloc(7 + slice.length);
        pkt[0] = PKT_HANDSHAKE_RESP;
        pkt.writeUInt32BE(connId >>> 0, 1);
        pkt[5] = i;
        pkt[6] = total;
        slice.copy(pkt, 7);
        const wire = viaRelay && this.relayRoomId ? wrapRelayData(this.relayRoomId, pkt) : pkt;
        this.socket.send(wire, rinfo.port, rinfo.address);
      }
      // Issue a single-use 0-RTT session ticket for instant future reconnects / migrations.
      const ticket = this.tickets.issue(phoneKey.toString("base64"));
      peerSession.sendSessionTicket(encodeTicketPayload(ticket));
    } catch {
      logOnce("quic-handshake", "A phone UDP/QUIC handshake failed.");
    }
  }

  private completeZeroRttHandshake(msg: Buffer, rinfo: RemoteInfo, viaRelay: boolean): void {
    if (!this.socket) return;
    const verified = verifyZeroRttInit(this.tickets, msg);
    if (!verified) {
      // Ticket missing/expired/replayed: tell peer cleanly so it falls back to 1-RTT Noise_IKpq.
      const connId = msg.readUInt32BE(1);
      const reject = Buffer.alloc(7);
      reject[0] = PKT_CLOSE;
      reject.writeUInt32BE(connId >>> 0, 1);
      reject[5] = 0x04;
      const wire = viaRelay && this.relayRoomId ? wrapRelayData(this.relayRoomId, reject) : reject;
      this.socket.send(wire, rinfo.port, rinfo.address);
      return;
    }
    const { connId, ticket, clientNonce } = verified;
    if (this.sessions.size >= MAX_SESSIONS && !this.sessions.has(connId)) return;
    const serverNonce = randomBytes(16);
    const { serverSendKey, serverRecvKey } = deriveZeroRttKeys(
      ticket.psk,
      clientNonce,
      serverNonce,
    );

    this.sessions.get(connId)?.destroy();
    const peerSession = new QuicPeerSession({
      connId,
      address: rinfo.address,
      port: rinfo.port,
      socket: this.socket,
      sendKey: serverSendKey,
      recvKey: serverRecvKey,
      postQuantum: true,
      zeroRtt: true,
      phoneKeyBase64: ticket.phoneKeyBase64,
      hub: this.hub,
      relayRoomId: viaRelay ? this.relayRoomId : null,
      configuredRelayRoomId: this.relayRoomId,
      onClosed: () => {
        if (this.sessions.get(connId) === peerSession) this.sessions.delete(connId);
      },
    });
    this.sessions.set(connId, peerSession);

    const resp = buildZeroRttResp(connId, ticket.psk, serverNonce);
    const wire = viaRelay && this.relayRoomId ? wrapRelayData(this.relayRoomId, resp) : resp;
    this.socket.send(wire, rinfo.port, rinfo.address);

    // Rotate immediately with a fresh single-use 0-RTT ticket.
    const nextTicket = this.tickets.issue(ticket.phoneKeyBase64);
    peerSession.sendSessionTicket(encodeTicketPayload(nextTicket));
  }

  close(): void {
    if (this.stunTimer) {
      clearInterval(this.stunTimer);
      this.stunTimer = null;
    }
    if (this.relayTimer) {
      clearInterval(this.relayTimer);
      this.relayTimer = null;
    }
    this.relayRoomId = null;
    this.stun.dispose();
    for (const session of [...this.sessions.values()]) session.destroy();
    this.sessions.clear();
    this.handshakes.clear();
    try {
      this.socket?.close();
    } catch {
      // Already closed.
    }
    this.socket = null;
    if (!this.fixedKeypair && activeQuicPort === this.boundPort) {
      activeQuicPort = 0;
      if (activeQuicServer === this) activeQuicServer = null;
    }
    this.boundPort = 0;
  }
}
