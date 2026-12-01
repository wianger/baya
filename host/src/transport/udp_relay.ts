/**
 * Zero-trust, stateless BayaQUIC UDP relay fallback for Symmetric NAT / strict
 * corporate firewalls where RFC 5389 STUN + UDP hole punching cannot establish
 * a direct path.
 *
 * Security model:
 *  - Every forwarded payload is an opaque Noise_IKpq + ChaCha20-Poly1305
 *    encrypted BayaQUIC datagram; the relay NEVER possesses keys, NEVER
 *    decrypts, and NEVER persists session metadata.
 *  - Rooms are addressed by a 16-byte opaque `roomId = SHA-256("baya-relay-v1:" || hostEpk)[0..16]`.
 *
 * Wire format:
 *   - PKT_RELAY_REGISTER (0x0b): [0x0b][16-byte roomId]
 *   - PKT_RELAY_ACK      (0x0c): [0x0c][16-byte roomId]
 *   - PKT_RELAY_DATA     (0x0d): [0x0d][16-byte roomId][opaque inner BayaQUIC packet]
 */
import { createHash } from "node:crypto";
import { createSocket, type RemoteInfo, type Socket } from "node:dgram";
import { existsSync, readFileSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";

export const PKT_RELAY_REGISTER = 0x0b;
export const PKT_RELAY_ACK = 0x0c;
export const PKT_RELAY_DATA = 0x0d;

export const RELAY_ROOM_LEN = 16;
export const RELAY_ENVELOPE_LEN = 1 + RELAY_ROOM_LEN; // 17 bytes
const MAX_RELAY_DATAGRAM = 1400;
const MAX_PEERS_PER_ROOM = 8;
const MAX_ROOMS = 4096;
const PEER_TTL_MS = 60_000;

/** Derives the 16-byte opaque rendezvous room ID from a host's 32-byte Ed25519 public key. */
export function deriveRelayRoomId(hostEd25519PublicKey: Uint8Array): Buffer {
  return createHash("sha256")
    .update("baya-relay-v1:")
    .update(hostEd25519PublicKey)
    .digest()
    .subarray(0, RELAY_ROOM_LEN);
}

/** Parses `udp://host:port`, `baya-relay://host:port`, or `host:port`. */
export function parseRelayEndpoint(raw: string | undefined): { host: string; port: number } | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;
  try {
    const normalized = trimmed.includes("://") ? trimmed : `udp://${trimmed}`;
    const u = new URL(normalized);
    const port = Number(u.port || 7482);
    if (!u.hostname || !Number.isInteger(port) || port <= 0 || port > 65535) return null;
    return { host: u.hostname, port };
  } catch {
    return null;
  }
}

export function buildRelayRegister(roomId: Uint8Array): Buffer {
  if (roomId.length !== RELAY_ROOM_LEN) throw new RangeError("roomId must be 16 bytes");
  const pkt = Buffer.alloc(RELAY_ENVELOPE_LEN);
  pkt[0] = PKT_RELAY_REGISTER;
  pkt.set(roomId, 1);
  return pkt;
}

export function buildRelayAck(roomId: Uint8Array): Buffer {
  if (roomId.length !== RELAY_ROOM_LEN) throw new RangeError("roomId must be 16 bytes");
  const pkt = Buffer.alloc(RELAY_ENVELOPE_LEN);
  pkt[0] = PKT_RELAY_ACK;
  pkt.set(roomId, 1);
  return pkt;
}

export function wrapRelayData(roomId: Uint8Array, innerPacket: Uint8Array): Buffer {
  if (roomId.length !== RELAY_ROOM_LEN) throw new RangeError("roomId must be 16 bytes");
  const out = Buffer.allocUnsafe(RELAY_ENVELOPE_LEN + innerPacket.length);
  out[0] = PKT_RELAY_DATA;
  out.set(roomId, 1);
  out.set(innerPacket, RELAY_ENVELOPE_LEN);
  return out;
}

export function unwrapRelayData(datagram: Buffer): { roomId: Buffer; inner: Buffer } | null {
  if (datagram.length <= RELAY_ENVELOPE_LEN || datagram[0] !== PKT_RELAY_DATA) return null;
  return {
    roomId: datagram.subarray(1, RELAY_ENVELOPE_LEN),
    inner: datagram.subarray(RELAY_ENVELOPE_LEN),
  };
}

interface RelayPeer {
  address: string;
  port: number;
  lastSeen: number;
}

/** Minimal zero-trust UDP packet forwarder for self-hosted Baya relay nodes (`baya relay`). */
export class UdpRelayServer {
  private socket: Socket | null = null;
  private boundPort = 0;
  private readonly rooms = new Map<string, Map<string, RelayPeer>>();
  private pruneTimer: NodeJS.Timeout | null = null;
  forwardedPackets = 0;
  forwardedBytes = 0;

  get port(): number {
    return this.boundPort;
  }

  get roomCount(): number {
    return this.rooms.size;
  }

  async start(port = 7482, host = "0.0.0.0"): Promise<number> {
    const sock = createSocket("udp4");
    this.socket = sock;
    sock.on("error", () => {
      // Non-fatal UDP error.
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
    this.pruneTimer = setInterval(() => this.prune(), 20_000);
    this.pruneTimer.unref();
    return this.boundPort;
  }

  private touchPeer(roomKey: string, rinfo: RemoteInfo): Map<string, RelayPeer> | null {
    const now = Date.now();
    let room = this.rooms.get(roomKey);
    if (!room) {
      if (this.rooms.size >= MAX_ROOMS) return null;
      room = new Map();
      this.rooms.set(roomKey, room);
    }
    const peerKey = `${rinfo.address}:${rinfo.port}`;
    if (!room.has(peerKey) && room.size >= MAX_PEERS_PER_ROOM) {
      // Evict the stalest peer in the room before inserting.
      let oldestKey = "";
      let oldestTs = Infinity;
      for (const [k, p] of room) {
        if (p.lastSeen < oldestTs) {
          oldestTs = p.lastSeen;
          oldestKey = k;
        }
      }
      if (oldestKey) room.delete(oldestKey);
    }
    room.set(peerKey, { address: rinfo.address, port: rinfo.port, lastSeen: now });
    return room;
  }

  private onDatagram(msg: Buffer, rinfo: RemoteInfo): void {
    if (!this.socket || msg.length < RELAY_ENVELOPE_LEN || msg.length > MAX_RELAY_DATAGRAM) {
      return;
    }
    const type = msg[0]!;
    if (type !== PKT_RELAY_REGISTER && type !== PKT_RELAY_DATA) return;

    const roomId = msg.subarray(1, RELAY_ENVELOPE_LEN);
    const roomKey = roomId.toString("hex");
    const room = this.touchPeer(roomKey, rinfo);
    if (!room) return;

    if (type === PKT_RELAY_REGISTER) {
      this.socket.send(buildRelayAck(roomId), rinfo.port, rinfo.address);
      return;
    }

    if (msg.length <= RELAY_ENVELOPE_LEN) return;
    const senderKey = `${rinfo.address}:${rinfo.port}`;
    const now = Date.now();
    for (const [key, peer] of room) {
      if (key === senderKey) continue;
      if (now - peer.lastSeen > PEER_TTL_MS) {
        room.delete(key);
        continue;
      }
      this.socket.send(msg, peer.port, peer.address);
      this.forwardedPackets++;
      this.forwardedBytes += msg.length;
    }
  }

  private prune(): void {
    const cutoff = Date.now() - PEER_TTL_MS;
    for (const [roomKey, room] of this.rooms) {
      for (const [peerKey, peer] of room) {
        if (peer.lastSeen < cutoff) room.delete(peerKey);
      }
      if (room.size === 0) this.rooms.delete(roomKey);
    }
  }

  close(): void {
    if (this.pruneTimer) {
      clearInterval(this.pruneTimer);
      this.pruneTimer = null;
    }
    this.rooms.clear();
    try {
      this.socket?.close();
    } catch {
      // Already closed.
    }
    this.socket = null;
    this.boundPort = 0;
  }
}

/** Formats a parsed relay endpoint as `baya-relay://<host>:<port>`. */
export function formatRelayUrl(host: string, port: number): string {
  return `baya-relay://${host}:${port}`;
}

/** Reads the configured UDP relay URL from `BAYA_RELAY_URL` or `~/.baya/relay.json`. */
export function readRelayUrl(bayaHome = BAYA_HOME): string | null {
  const fromEnv = parseRelayEndpoint(process.env["BAYA_RELAY_URL"]);
  if (fromEnv) return formatRelayUrl(fromEnv.host, fromEnv.port);
  const path = join(bayaHome, "relay.json");
  if (!existsSync(path)) return null;
  try {
    const parsed = JSON.parse(readFileSync(path, "utf8")) as { url?: unknown };
    const ep = parseRelayEndpoint(typeof parsed.url === "string" ? parsed.url : undefined);
    return ep ? formatRelayUrl(ep.host, ep.port) : null;
  } catch {
    return null;
  }
}

/** Persists or clears the Host's configured UDP relay URL (`~/.baya/relay.json`). */
export function saveRelayUrl(url: string | null, bayaHome = BAYA_HOME): void {
  const path = join(bayaHome, "relay.json");
  if (!url) {
    try {
      unlinkSync(path);
    } catch {
      // Already absent.
    }
    return;
  }
  const parsed = parseRelayEndpoint(url);
  if (!parsed) throw new Error(`Invalid relay URL: ${url}`);
  writeFileAtomicSync(
    path,
    `${JSON.stringify({ url: formatRelayUrl(parsed.host, parsed.port) }, null, 2)}\n`,
    0o600,
  );
}
