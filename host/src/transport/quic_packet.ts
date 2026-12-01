/**
 * BayaQUIC wire constants, authenticated 16-byte header codec, ChaCha20-Poly1305
 * packet sealing/opening, and per-stream chunk structures.
 */
import { createCipheriv, createDecipheriv } from "node:crypto";
import { NoiseError } from "./noise.ts";

export const QUIC_MTU = 1200;
export const HANDSHAKE_CHUNK = 1150;
export const HEADER_LEN = 16;
export const TAG_LEN = 16;
export const COMPRESS_THRESHOLD = 512;
export const MAX_MESSAGE_BYTES = 32 * 1024 * 1024;
export const MAX_RECV_BUFFERED_CHUNKS_PER_STREAM = 512;
export const MAX_RECV_BUFFERED_BYTES_TOTAL = 4 * 1024 * 1024;
export const SEND_WINDOW = 4 * 1024 * 1024;
export const SEND_PIECE = 64 * 1024;
export const IDLE_TIMEOUT_MS = 65_000;
export const MAX_SESSIONS = 64;

export const PKT_HANDSHAKE_INIT = 0x01;
export const PKT_HANDSHAKE_RESP = 0x02;
export const PKT_STREAM = 0x03;
export const PKT_ACK = 0x04;
export const PKT_PING = 0x05;
export const PKT_PONG = 0x06;
export const PKT_CLOSE = 0x07;
export const PKT_PATH_CHALLENGE = 0x08;
export const PKT_PATH_RESPONSE = 0x09;
export const PKT_PUNCH = 0x0a;

export const ACK_DELAY_MS = 3;
export const ACK_BATCH_IMMEDIATE = 16;
export const ACK_MAX_PER_PACKET = 180;

export const FLAG_FIN = 0x01;
export const FLAG_COMPRESSED = 0x02;
export const FLAG_DATA_FRAME = 0x04;

export function nonceFromPacketNum(packetNum: number): Buffer {
  const n = Buffer.alloc(12);
  n.writeBigUInt64LE(BigInt(packetNum >>> 0), 4);
  return n;
}

export function sealPacket(key: Buffer, header: Buffer, plaintext: Uint8Array): Buffer {
  const packetNum = header.readUInt32BE(5);
  const cipher = createCipheriv("chacha20-poly1305", key, nonceFromPacketNum(packetNum), {
    authTagLength: TAG_LEN,
  });
  cipher.setAAD(header);
  const encrypted = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  return Buffer.concat([header, encrypted, cipher.getAuthTag()]);
}

export function openPacket(key: Buffer, datagram: Buffer): { header: Buffer; plaintext: Buffer } {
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

export function buildHeader(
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

export interface PendingHandshake {
  chunks: Map<number, Buffer>;
  total: number;
  updatedAt: number;
}

export interface UnackedChunk {
  streamId: number;
  streamSeq: number;
  flags: number;
  payload: Buffer;
  bytes: number;
  sentAt: number;
  retries: number;
}

export interface RecvStreamState {
  nextSeq: number;
  buffered: Map<number, { flags: number; payload: Buffer }>;
  msgPieces: Buffer[];
  msgSize: number;
  msgFlags: number;
}
