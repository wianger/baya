/**
 * BayaQUIC 0-RTT Session Ticket Resumption (single-use, anti-replay, rotated).
 *
 * After any authenticated Noise_IKpq handshake, the Host sends an encrypted
 * `PKT_SESSION_TICKET` (0x0e) containing `[16B ticketId][32B psk][8B expiresAtMs]`.
 * On reconnect or Wi-Fi <-> 5G migration, the phone sends `PKT_HANDSHAKE_0RTT` (0x0f):
 *   `[0x0f][4B connId][16B ticketId][12B nonce][AEAD(psk, nonce, aad=header33, phonePub32 || clientNonce16)]`
 * The Host consumes the single-use ticket (preventing replay), derives fresh
 * bidirectional keys via HKDF-SHA256(psk, clientNonce || serverNonce, "baya-0rtt-v1"),
 * replies with `PKT_HANDSHAKE_0RTT_RESP` (0x10), and immediately rotates a fresh ticket.
 */
import { createCipheriv, createDecipheriv, hkdfSync, randomBytes } from "node:crypto";

export const PKT_SESSION_TICKET = 0x0e;
export const PKT_HANDSHAKE_0RTT = 0x0f;
export const PKT_HANDSHAKE_0RTT_RESP = 0x10;

export const TICKET_ID_LEN = 16;
export const TICKET_PSK_LEN = 32;
export const TICKET_PAYLOAD_LEN = TICKET_ID_LEN + TICKET_PSK_LEN + 8; // 56 bytes
const TICKET_TTL_MS = 24 * 60 * 60 * 1000;
const MAX_TICKETS = 256;
const ZERO_RTT_INFO = Buffer.from("baya-0rtt-v1", "utf8");

export interface SessionTicket {
  id: Buffer;
  psk: Buffer;
  phoneKeyBase64: string;
  expiresAtMs: number;
}

export class SessionTicketStore {
  private readonly tickets = new Map<string, SessionTicket>();

  issue(phoneKeyBase64: string, now = Date.now()): SessionTicket {
    this.prune(now);
    const id = randomBytes(TICKET_ID_LEN);
    const psk = randomBytes(TICKET_PSK_LEN);
    const ticket: SessionTicket = {
      id,
      psk,
      phoneKeyBase64,
      expiresAtMs: now + TICKET_TTL_MS,
    };
    this.tickets.set(id.toString("hex"), ticket);
    while (this.tickets.size > MAX_TICKETS) {
      const oldest = this.tickets.keys().next().value;
      if (oldest === undefined) break;
      this.tickets.delete(oldest);
    }
    return ticket;
  }

  /** Consumes a ticket once (anti-replay). Returns null if missing or expired. */
  consume(id: Buffer, now = Date.now()): SessionTicket | null {
    if (id.length !== TICKET_ID_LEN) return null;
    const key = id.toString("hex");
    const ticket = this.tickets.get(key);
    if (!ticket) return null;
    this.tickets.delete(key);
    if (ticket.expiresAtMs <= now) return null;
    return ticket;
  }

  private prune(now: number): void {
    for (const [k, t] of this.tickets) {
      if (t.expiresAtMs <= now) this.tickets.delete(k);
    }
  }
}

export function encodeTicketPayload(ticket: SessionTicket): Buffer {
  const buf = Buffer.alloc(TICKET_PAYLOAD_LEN);
  ticket.id.copy(buf, 0, 0, TICKET_ID_LEN);
  ticket.psk.copy(buf, TICKET_ID_LEN, 0, TICKET_PSK_LEN);
  buf.writeBigUInt64BE(
    BigInt(Math.max(0, Math.floor(ticket.expiresAtMs))),
    TICKET_ID_LEN + TICKET_PSK_LEN,
  );
  return buf;
}

/** Derives fresh directional ChaCha20-Poly1305 keys for a 0-RTT resumed session. */
export function deriveZeroRttKeys(
  psk: Buffer,
  clientNonce: Buffer,
  serverNonce: Buffer,
): { serverSendKey: Buffer; serverRecvKey: Buffer } {
  const salt = Buffer.concat([clientNonce, serverNonce]);
  const derived = Buffer.from(hkdfSync("sha256", psk, salt, ZERO_RTT_INFO, 64));
  return {
    serverSendKey: derived.subarray(0, 32),
    serverRecvKey: derived.subarray(32, 64),
  };
}

/**
 * Verifies an incoming `PKT_HANDSHAKE_0RTT` datagram against the single-use ticket store.
 * Wire layout: `[0x0f][4B connId][16B ticketId][12B nonce][48B ct][16B tag]` (97 bytes).
 */
export function verifyZeroRttInit(
  store: SessionTicketStore,
  datagram: Buffer,
  now = Date.now(),
): {
  connId: number;
  ticket: SessionTicket;
  clientNonce: Buffer;
  phoneKey: Buffer;
} | null {
  const headerLen = 1 + 4 + TICKET_ID_LEN + 12; // 33 bytes
  const plainLen = 32 + 16; // phonePub32 + clientNonce16
  if (datagram.length !== headerLen + plainLen + 16) return null;
  if (datagram[0] !== PKT_HANDSHAKE_0RTT) return null;
  const connId = datagram.readUInt32BE(1);
  const ticketId = datagram.subarray(5, 5 + TICKET_ID_LEN);
  const nonce = datagram.subarray(21, 33);
  const header = datagram.subarray(0, headerLen);
  const ciphertext = datagram.subarray(headerLen, datagram.length - 16);
  const tag = datagram.subarray(datagram.length - 16);

  const ticket = store.consume(ticketId, now);
  if (!ticket) return null;

  try {
    const decipher = createDecipheriv("chacha20-poly1305", ticket.psk, nonce, {
      authTagLength: 16,
    });
    decipher.setAAD(header, { plaintextLength: ciphertext.length });
    decipher.setAuthTag(tag);
    const plain = Buffer.concat([decipher.update(ciphertext), decipher.final()]);
    const phoneKey = plain.subarray(0, 32);
    if (phoneKey.toString("base64") !== ticket.phoneKeyBase64) return null;
    const clientNonce = plain.subarray(32, 48);
    return { connId, ticket, clientNonce, phoneKey };
  } catch {
    return null;
  }
}

/**
 * Builds an authenticated `PKT_HANDSHAKE_0RTT_RESP` datagram:
 * `[0x10][4B connId][12B nonce][16B encrypted serverNonce][16B tag]` (49 bytes).
 */
export function buildZeroRttResp(connId: number, psk: Buffer, serverNonce: Buffer): Buffer {
  const header = Buffer.alloc(1 + 4 + 12);
  header[0] = PKT_HANDSHAKE_0RTT_RESP;
  header.writeUInt32BE(connId >>> 0, 1);
  const nonce = randomBytes(12);
  nonce.copy(header, 5);
  const cipher = createCipheriv("chacha20-poly1305", psk, nonce, { authTagLength: 16 });
  cipher.setAAD(header, { plaintextLength: serverNonce.length });
  const enc = Buffer.concat([cipher.update(serverNonce), cipher.final()]);
  return Buffer.concat([header, enc, cipher.getAuthTag()]);
}
