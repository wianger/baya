/**
 * Per-connection BayaQUIC peer session: multi-stream ARQ, BBR congestion
 * control, PLPMTUD, delayed SACK batching, and RFC 9000 path migration.
 */
import { randomBytes } from "node:crypto";
import type { RemoteInfo, Socket } from "node:dgram";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import type { SessionHub } from "../acp/hub.ts";
import { PhoneConnection } from "../acp/phone.ts";
import { CongestionWindow, LossTracker, MtuProbe, Pacer, ReplayWindow } from "./congestion.ts";
import { registerExternalLink } from "./direct_server.ts";
import {
  ACK_BATCH_IMMEDIATE,
  ACK_DELAY_MS,
  ACK_MAX_PER_PACKET,
  buildHeader,
  COMPRESS_THRESHOLD,
  FLAG_COMPRESSED,
  FLAG_DATA_FRAME,
  FLAG_FIN,
  IDLE_TIMEOUT_MS,
  MAX_MESSAGE_BYTES,
  MAX_RECV_BUFFERED_BYTES_TOTAL,
  MAX_RECV_BUFFERED_CHUNKS_PER_STREAM,
  openPacket,
  PKT_ACK,
  PKT_CLOSE,
  PKT_PATH_CHALLENGE,
  PKT_PATH_RESPONSE,
  PKT_PING,
  PKT_PONG,
  PKT_STREAM,
  type RecvStreamState,
  SEND_PIECE,
  SEND_WINDOW,
  sealPacket,
  type UnackedChunk,
} from "./quic_packet.ts";
import { PKT_SESSION_TICKET } from "./quic_tickets.ts";
import { wrapRelayData } from "./udp_relay.ts";

const MTU_PROBE_MAGIC = 0x4d545550; // "MTUP"
const MTU_PROBE_INTERVAL_MS = 8_000;
const MTU_PROBE_BACKOFF_MS = 30_000;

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
  private readonly pendingAcks = new Map<string, { sid: number; seq: number }>();
  private ackTimer: NodeJS.Timeout | null = null;
  private pendingMigration: {
    address: string;
    port: number;
    token: Buffer;
    sentAt: number;
  } | null = null;
  private lastActivity = performance.now();
  private rttMs = 60;
  private closed = false;
  private readonly mtuProbe = new MtuProbe();
  private lastMtuProbeAt = performance.now() - (MTU_PROBE_INTERVAL_MS - 2_000);
  private mtuProbeCooldownMs = MTU_PROBE_INTERVAL_MS;
  private inflightMtuProbe: { mtu: number; sentAt: number } | null = null;
  private readonly setRelayedStats: (relayed: boolean) => void;
  private readonly configuredRelayRoomId: Buffer | null;
  private relayRoomId: Buffer | null;
  private readonly tickTimer: NodeJS.Timeout;

  constructor(options: {
    connId: number;
    address: string;
    port: number;
    socket: Socket;
    sendKey: Buffer;
    recvKey: Buffer;
    postQuantum: boolean;
    zeroRtt?: boolean;
    phoneKeyBase64: string;
    hub: SessionHub;
    relayRoomId?: Buffer | null;
    configuredRelayRoomId?: Buffer | null;
    onClosed: () => void;
  }) {
    this.connId = options.connId;
    this.address = options.address;
    this.port = options.port;
    this.socket = options.socket;
    this.sendKey = options.sendKey;
    this.recvKey = options.recvKey;
    this.relayRoomId = options.relayRoomId ?? null;
    this.configuredRelayRoomId = options.configuredRelayRoomId ?? this.relayRoomId;
    this.onClosed = options.onClosed;

    const reg = registerExternalLink({
      postQuantum: options.postQuantum,
      compressed: true,
      quic: true,
      relayed: this.relayRoomId !== null,
      zeroRtt: options.zeroRtt ?? false,
    });
    this.unregisterStats = reg.dispose;
    this.updateStats = reg.record;
    this.setRelayedStats = reg.setRelayed;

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

  /** Current path MTU confirmed by RFC 8899 PLPMTUD probing. */
  get currentMtu(): number {
    return this.mtuProbe.mtu;
  }

  /** Sends one padded PKT_PING sized to the next PLPMTUD ladder step. */
  probeMtuNow(): boolean {
    if (this.closed || this.inflightMtuProbe) return false;
    const probeMtu = this.mtuProbe.nextProbeMtu();
    if (probeMtu === null) return false;
    const overhead = this.relayRoomId ? 49 : 32; // 16B header + 16B Poly1305 tag (+17B relay header)
    const payloadLen = Math.max(14, probeMtu - overhead);
    const payload = Buffer.alloc(payloadLen);
    const now = performance.now();
    payload.writeBigInt64BE(BigInt(Math.round(now)), 0);
    payload.writeUInt32BE(MTU_PROBE_MAGIC, 8);
    payload.writeUInt16BE(probeMtu, 12);
    this.inflightMtuProbe = { mtu: probeMtu, sentAt: now };
    this.lastMtuProbeAt = now;
    const header = buildHeader(PKT_PING, this.connId, this.nextPacketNum++, 0, 0, 0);
    this.sendRaw(sealPacket(this.sendKey, header, payload));
    return true;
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
    const wire = this.relayRoomId ? wrapRelayData(this.relayRoomId, packet) : packet;
    this.updateStats(this.rttMs, wire.length, 0, rawBytes);
    this.socket.send(wire, this.port, this.address);
  }

  /** Sends an encrypted 0-RTT session ticket to the authenticated peer. */
  sendSessionTicket(payload: Buffer): void {
    if (this.closed) return;
    const header = buildHeader(PKT_SESSION_TICKET, this.connId, this.nextPacketNum++, 0, 0, 0);
    this.sendRaw(sealPacket(this.sendKey, header, payload));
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
    const maxPayload = this.mtuProbe.maxPayload;
    let offset = 0;
    do {
      const slice = body.subarray(offset, offset + maxPayload);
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

  receiveDatagram(datagram: Buffer, rinfo: RemoteInfo, viaRelay = false): void {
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

    const now = performance.now();
    this.lastActivity = now;
    this.updateStats(this.rttMs, 0, datagram.length, 0);

    const type = header[0]!;
    const fromNewPath =
      rinfo.address !== this.address ||
      rinfo.port !== this.port ||
      viaRelay !== (this.relayRoomId !== null);
    if (fromNewPath) {
      if (type === PKT_PATH_RESPONSE) {
        if (
          this.pendingMigration &&
          this.pendingMigration.address === rinfo.address &&
          this.pendingMigration.port === rinfo.port &&
          plaintext.length === 8 &&
          plaintext.equals(this.pendingMigration.token)
        ) {
          this.address = rinfo.address;
          this.port = rinfo.port;
          this.relayRoomId = viaRelay ? this.configuredRelayRoomId : null;
          this.setRelayedStats(this.relayRoomId !== null);
          this.pendingMigration = null;
          this.mtuProbe.reset();
          this.inflightMtuProbe = null;
          this.mtuProbeCooldownMs = MTU_PROBE_INTERVAL_MS;
          this.lastMtuProbeAt = now - (MTU_PROBE_INTERVAL_MS - 2_000);
          this.flushAcks();
          // Immediately re-deliver unacked control/RPC packets that were sent to the
          // old address while path validation was in flight.
          for (const item of this.unacked.values()) {
            if (item.streamId <= 1) {
              const h = buildHeader(
                PKT_STREAM,
                this.connId,
                this.nextPacketNum++,
                item.streamId,
                item.streamSeq,
                item.flags,
              );
              item.sentAt = now;
              this.sendRaw(sealPacket(this.sendKey, h, item.payload));
            }
          }
        }
        return;
      }
      // RFC 9000 path validation: challenge the new peer address before committing migration.
      const samePending =
        this.pendingMigration?.address === rinfo.address &&
        this.pendingMigration?.port === rinfo.port;
      if (!samePending || now - (this.pendingMigration?.sentAt ?? 0) >= 150) {
        const token =
          samePending && this.pendingMigration ? this.pendingMigration.token : randomBytes(8);
        this.pendingMigration = {
          address: rinfo.address,
          port: rinfo.port,
          token,
          sentAt: now,
        };
        const chHeader = buildHeader(
          PKT_PATH_CHALLENGE,
          this.connId,
          this.nextPacketNum++,
          0,
          0,
          0,
        );
        const sealed = sealPacket(this.sendKey, chHeader, token);
        const wire =
          viaRelay && this.configuredRelayRoomId
            ? wrapRelayData(this.configuredRelayRoomId, sealed)
            : sealed;
        this.updateStats(this.rttMs, wire.length, 0, 0);
        this.socket.send(wire, rinfo.port, rinfo.address);
      }
    }

    if (type === PKT_STREAM) {
      const streamId = header.readUInt16BE(9);
      const streamSeq = header.readUInt32BE(11);
      const flags = header[15]!;
      if (this.handleStreamChunk(streamId, streamSeq, flags, plaintext)) {
        this.queueAck(streamId, streamSeq);
      }
    } else if (type === PKT_ACK) {
      if (plaintext.length >= 2) {
        const count = plaintext.readUInt16BE(0);
        for (let i = 0; i < count && 2 + (i + 1) * 6 <= plaintext.length; i++) {
          const sid = plaintext.readUInt16BE(2 + i * 6);
          const seq = plaintext.readUInt32BE(4 + i * 6);
          const key = `${sid}:${seq}`;
          if (this.loss.onAck(sid, seq)) this.fastRetransmit(sid);
          const item = this.unacked.get(key);
          if (item) {
            let sampleRtt: number | undefined;
            if (item.retries === 0) {
              sampleRtt = Math.max(1, now - item.sentAt);
              this.rttMs = Math.round(this.rttMs * 0.75 + sampleRtt * 0.25);
            }
            this.unacked.delete(key);
            this.inFlight = Math.max(0, this.inFlight - item.bytes);
            this.congestion.onAck(item.bytes, sampleRtt, now);
            this.wakeWindow();
          }
        }
      }
    } else if (type === PKT_PING) {
      const pongHeader = buildHeader(PKT_PONG, this.connId, this.nextPacketNum++, 0, 0, 0);
      this.sendRaw(sealPacket(this.sendKey, pongHeader, plaintext));
    } else if (type === PKT_PONG) {
      if (plaintext.length >= 8) {
        const sentAt = Number(plaintext.readBigInt64BE(0));
        const sample = Math.max(1, now - sentAt);
        if (sample < 30_000) {
          this.rttMs = Math.round(this.rttMs * 0.75 + sample * 0.25);
        }
      }
      if (
        this.inflightMtuProbe &&
        plaintext.length >= 14 &&
        plaintext.readUInt32BE(8) === MTU_PROBE_MAGIC &&
        plaintext.readUInt16BE(12) === this.inflightMtuProbe.mtu
      ) {
        this.inflightMtuProbe = null;
        this.mtuProbeCooldownMs = MTU_PROBE_INTERVAL_MS;
        this.mtuProbe.onProbeAcked();
      }
    } else if (type === PKT_PATH_CHALLENGE) {
      if (plaintext.length === 8) {
        const respHeader = buildHeader(
          PKT_PATH_RESPONSE,
          this.connId,
          this.nextPacketNum++,
          0,
          0,
          0,
        );
        this.sendRaw(sealPacket(this.sendKey, respHeader, plaintext));
      }
    } else if (type === PKT_CLOSE) {
      this.destroy();
    }
  }

  private queueAck(streamId: number, streamSeq: number): void {
    this.pendingAcks.set(`${streamId}:${streamSeq}`, { sid: streamId, seq: streamSeq });
    if (streamId === 0 || this.pendingAcks.size >= ACK_BATCH_IMMEDIATE) {
      this.flushAcks();
      return;
    }
    if (!this.ackTimer) {
      this.ackTimer = setTimeout(() => {
        this.ackTimer = null;
        this.flushAcks();
      }, ACK_DELAY_MS);
      this.ackTimer.unref?.();
    }
  }

  /** Flushes queued ACKs as batched multi-entry PKT_ACK datagrams. */
  flushAcks(): void {
    if (this.ackTimer) {
      clearTimeout(this.ackTimer);
      this.ackTimer = null;
    }
    if (this.closed || this.pendingAcks.size === 0) {
      this.pendingAcks.clear();
      return;
    }
    const entries = [...this.pendingAcks.values()];
    this.pendingAcks.clear();
    for (let offset = 0; offset < entries.length; offset += ACK_MAX_PER_PACKET) {
      const batch = entries.slice(offset, offset + ACK_MAX_PER_PACKET);
      const body = Buffer.alloc(2 + batch.length * 6);
      body.writeUInt16BE(batch.length, 0);
      for (let i = 0; i < batch.length; i++) {
        body.writeUInt16BE(batch[i]!.sid & 0xffff, 2 + i * 6);
        body.writeUInt32BE(batch[i]!.seq >>> 0, 4 + i * 6);
      }
      const header = buildHeader(PKT_ACK, this.connId, this.nextPacketNum++, 0, 0, 0);
      this.sendRaw(sealPacket(this.sendKey, header, body));
    }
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
    if (lost) {
      this.congestion.onLoss();
      this.mtuProbe.onLoss();
    }
    if (this.inflightMtuProbe) {
      const probeTimeout = Math.max(1_500, this.rttMs * 4);
      if (now - this.inflightMtuProbe.sentAt >= probeTimeout) {
        this.inflightMtuProbe = null;
        this.mtuProbeCooldownMs = MTU_PROBE_BACKOFF_MS;
        this.mtuProbe.onLoss();
      }
    } else if (now - this.lastMtuProbeAt >= this.mtuProbeCooldownMs) {
      this.probeMtuNow();
    }
  }

  /**
   * Releases [bytes] at roughly the congestion window per RTT, so a file
   * does not leave as one UDP burst when an ACK opens the window.
   */
  private async pace(bytes: number): Promise<void> {
    while (!this.closed) {
      const rate = Math.max(
        this.congestion.pacingRateBytesPerSec(),
        Math.max(64 * 1024, Math.min(SEND_WINDOW, this.congestion.bytes)) /
          Math.max(0.002, this.rttMs / 1000),
      );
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
    if (resent) {
      this.congestion.onLoss();
      this.mtuProbe.onLoss();
    }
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
    if (this.ackTimer) {
      clearTimeout(this.ackTimer);
      this.ackTimer = null;
    }
    this.pendingAcks.clear();
    this.pendingMigration = null;
    this.wakeWindow();
    this.unacked.clear();
    this.recvStreams.clear();
    this.recvBufferedBytes = 0;
    this.unregisterStats();
    this.phone.closed();
    this.onClosed();
  }
}
