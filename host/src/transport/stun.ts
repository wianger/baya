/**
 * Minimal zero-dependency RFC 5389 STUN client for BayaQUIC NAT traversal.
 *
 * Sends STUN Binding Requests directly from the active `QuicDirectServer` UDP
 * socket so the discovered public `ip:port` reflexive address matches the exact
 * NAT pinhole used for BayaQUIC handshakes and simultaneous UDP hole punching.
 */
import { randomBytes } from "node:crypto";
import type { Socket } from "node:dgram";
import { lookup } from "node:dns/promises";

export const STUN_MAGIC_COOKIE = 0x2112a442;
const STUN_BINDING_REQUEST = 0x0001;
const STUN_BINDING_SUCCESS = 0x0101;
const ATTR_MAPPED_ADDRESS = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS = 0x0020;

export const DEFAULT_STUN_SERVERS: ReadonlyArray<{ host: string; port: number }> = [
  { host: "stun.cloudflare.com", port: 3478 },
  { host: "stun.l.google.com", port: 19302 },
];

export interface PublicUdpEndpoint {
  address: string;
  port: number;
}

/** Builds a 20-byte RFC 5389 STUN Binding Request with a 12-byte transaction ID. */
export function buildStunBindingRequest(txId: Buffer = randomBytes(12)): {
  packet: Buffer;
  txId: Buffer;
} {
  if (txId.length !== 12) throw new RangeError("STUN transaction ID must be 12 bytes.");
  const packet = Buffer.alloc(20);
  packet.writeUInt16BE(STUN_BINDING_REQUEST, 0);
  packet.writeUInt16BE(0, 2); // Message length (no attributes)
  packet.writeUInt32BE(STUN_MAGIC_COOKIE, 4);
  txId.copy(packet, 8);
  return { packet, txId };
}

/** True when [msg] has the RFC 5389 STUN magic cookie and Binding Success type. */
export function isStunBindingResponse(msg: Buffer): boolean {
  return (
    msg.length >= 20 &&
    msg.readUInt16BE(0) === STUN_BINDING_SUCCESS &&
    msg.readUInt32BE(4) === STUN_MAGIC_COOKIE
  );
}

/**
 * Parses an RFC 5389 STUN Binding Success Response and extracts the IPv4
 * `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS` fallback), validating [expectedTxId].
 */
export function parseStunBindingResponse(
  msg: Buffer,
  expectedTxId?: Buffer,
): PublicUdpEndpoint | null {
  if (!isStunBindingResponse(msg)) return null;
  if (expectedTxId && !msg.subarray(8, 20).equals(expectedTxId)) return null;
  const msgLen = msg.readUInt16BE(2);
  const end = Math.min(msg.length, 20 + msgLen);

  let mappedFallback: PublicUdpEndpoint | null = null;
  let offset = 20;
  while (offset + 4 <= end) {
    const attrType = msg.readUInt16BE(offset);
    const attrLen = msg.readUInt16BE(offset + 2);
    const valStart = offset + 4;
    if (valStart + attrLen > end) break;

    if (attrType === ATTR_XOR_MAPPED_ADDRESS && attrLen >= 8 && msg[valStart + 1] === 0x01) {
      const xPort = msg.readUInt16BE(valStart + 2) ^ (STUN_MAGIC_COOKIE >>> 16);
      const xIp = (msg.readUInt32BE(valStart + 4) ^ STUN_MAGIC_COOKIE) >>> 0;
      const address = `${(xIp >>> 24) & 0xff}.${(xIp >>> 16) & 0xff}.${(xIp >>> 8) & 0xff}.${xIp & 0xff}`;
      if (xPort > 0 && xPort <= 65535) return { address, port: xPort };
    } else if (attrType === ATTR_MAPPED_ADDRESS && attrLen >= 8 && msg[valStart + 1] === 0x01) {
      const port = msg.readUInt16BE(valStart + 2);
      const ip = msg.readUInt32BE(valStart + 4);
      const address = `${(ip >>> 24) & 0xff}.${(ip >>> 16) & 0xff}.${(ip >>> 8) & 0xff}.${ip & 0xff}`;
      if (port > 0 && port <= 65535) mappedFallback = { address, port };
    }

    // STUN attributes are padded to 4-byte boundaries.
    offset = valStart + ((attrLen + 3) & ~3);
  }
  return mappedFallback;
}

/**
 * Shares an existing UDP socket with `QuicDirectServer` to discover and keep
 * alive our public reflexive IPv4:port via STUN without colliding with QUIC.
 */
export class StunDiscovery {
  private readonly pending = new Map<
    string,
    { txId: Buffer; resolve: (ep: PublicUdpEndpoint | null) => void; timer: NodeJS.Timeout }
  >();
  private current: PublicUdpEndpoint | null = null;

  get endpoint(): PublicUdpEndpoint | null {
    return this.current;
  }

  /** Returns true if [msg] matched an active STUN transaction and was consumed. */
  handleDatagram(msg: Buffer): boolean {
    if (!isStunBindingResponse(msg) || this.pending.size === 0) return false;
    const key = msg.subarray(8, 20).toString("hex");
    const waiter = this.pending.get(key);
    if (!waiter) return false;
    this.pending.delete(key);
    clearTimeout(waiter.timer);
    const parsed = parseStunBindingResponse(msg, waiter.txId);
    if (parsed) this.current = parsed;
    waiter.resolve(parsed);
    return true;
  }

  /** Probes [servers] in order on [socket] and returns the first reflexive endpoint. */
  async probe(
    socket: Socket,
    servers: ReadonlyArray<{ host: string; port: number }> = DEFAULT_STUN_SERVERS,
    timeoutMs = 2_000,
  ): Promise<PublicUdpEndpoint | null> {
    for (const server of servers) {
      let targetIp = server.host;
      if (!/^\d+\.\d+\.\d+\.\d+$/u.test(targetIp)) {
        try {
          const resolved = await lookup(targetIp, { family: 4 });
          targetIp = resolved.address;
        } catch {
          continue;
        }
      }
      const { packet, txId } = buildStunBindingRequest();
      const key = txId.toString("hex");
      const found = await new Promise<PublicUdpEndpoint | null>((resolve) => {
        const timer = setTimeout(() => {
          this.pending.delete(key);
          resolve(null);
        }, timeoutMs);
        timer.unref?.();
        this.pending.set(key, { txId, resolve, timer });
        try {
          socket.send(packet, server.port, targetIp);
        } catch {
          clearTimeout(timer);
          this.pending.delete(key);
          resolve(null);
        }
      });
      if (found) return found;
    }
    return null;
  }

  dispose(): void {
    for (const waiter of this.pending.values()) {
      clearTimeout(waiter.timer);
      waiter.resolve(null);
    }
    this.pending.clear();
    this.current = null;
  }
}
