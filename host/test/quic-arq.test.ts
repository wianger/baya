import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import type { Socket } from "node:dgram";
import { describe, expect, it } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import { QuicPeerSession } from "../src/transport/quic_server.ts";

const connId = 0x10203040;

function nonce(packetNum: number): Buffer {
  const n = Buffer.alloc(12);
  n.writeBigUInt64LE(BigInt(packetNum >>> 0), 4);
  return n;
}

function packet(
  key: Buffer,
  type: number,
  packetNum: number,
  streamId: number,
  streamSeq: number,
  flags: number,
  payload: Buffer,
): Buffer {
  const header = Buffer.alloc(16);
  header[0] = type;
  header.writeUInt32BE(connId, 1);
  header.writeUInt32BE(packetNum >>> 0, 5);
  header.writeUInt16BE(streamId & 0xffff, 9);
  header.writeUInt32BE(streamSeq >>> 0, 11);
  header[15] = flags;
  const cipher = createCipheriv("chacha20-poly1305", key, nonce(packetNum), {
    authTagLength: 16,
  });
  cipher.setAAD(header);
  return Buffer.concat([header, cipher.update(payload), cipher.final(), cipher.getAuthTag()]);
}

function opened(
  key: Buffer,
  datagram: Buffer,
): { type: number; streamId: number; streamSeq: number; flags: number; plaintext: Buffer } {
  const header = datagram.subarray(0, 16);
  const decipher = createDecipheriv("chacha20-poly1305", key, nonce(header.readUInt32BE(5)), {
    authTagLength: 16,
  });
  decipher.setAAD(header);
  decipher.setAuthTag(datagram.subarray(datagram.length - 16));
  const plaintext = Buffer.concat([
    decipher.update(datagram.subarray(16, datagram.length - 16)),
    decipher.final(),
  ]);
  return {
    type: header[0]!,
    streamId: header.readUInt16BE(9),
    streamSeq: header.readUInt32BE(11),
    flags: header[15]!,
    plaintext,
  };
}

function harness() {
  const sendKey = randomBytes(32);
  const recvKey = randomBytes(32);
  const sent: Buffer[] = [];
  const socket = {
    send: (datagram: Buffer) => {
      sent.push(Buffer.from(datagram));
    },
  } as unknown as Socket;
  const hub = {
    connect: () => {},
    disconnect: () => {},
    isPaired: () => true,
    seen: () => {},
    list: () => [],
    agents: async () => [],
  } as unknown as SessionHub;
  const session = new QuicPeerSession({
    connId,
    address: "127.0.0.1",
    port: 5000,
    socket,
    sendKey,
    recvKey,
    postQuantum: false,
    phoneKeyBase64: Buffer.alloc(32, 1).toString("base64"),
    hub,
    onClosed: () => {},
  });
  return { session, sent, sendKey, recvKey };
}

function ack(recvKey: Buffer, packetNum: number, streamId: number, seq: number): Buffer {
  const body = Buffer.alloc(8);
  body.writeUInt16BE(1, 0);
  body.writeUInt16BE(streamId, 2);
  body.writeUInt32BE(seq, 4);
  return packet(recvKey, 0x04, packetNum, 0, 0, 0, body);
}

function dataPackets(sent: Buffer[], sendKey: Buffer, streamId: number) {
  return sent
    .filter((datagram) => {
      try {
        const p = opened(sendKey, datagram);
        return p.type === 0x03 && p.streamId === streamId;
      } catch {
        return false;
      }
    })
    .map((datagram) => opened(sendKey, datagram));
}

describe("BayaQUIC ARQ", () => {
  it("retransmits a lost chunk after three ACKs beyond the hole", async () => {
    const { session, sent, sendKey, recvKey } = harness();
    try {
      await session.sendData(7, 0, randomBytes(8 * 1024));
      const streamId = 107;
      const before = dataPackets(sent, sendKey, streamId);
      expect(before.length).toBeGreaterThan(3);
      const seqs = before.map((p) => p.streamSeq);
      expect(seqs).toEqual([...seqs].sort((a, b) => a - b));

      sent.length = 0;
      // seq 0 is lost; 1, 2 and 3 arrive.
      session.receiveDatagram(ack(recvKey, 1, streamId, 1), {
        address: "127.0.0.1",
        port: 5000,
        family: "IPv4",
        size: 0,
      } as never);
      session.receiveDatagram(ack(recvKey, 2, streamId, 2), {
        address: "127.0.0.1",
        port: 5000,
        family: "IPv4",
        size: 0,
      } as never);
      session.receiveDatagram(ack(recvKey, 3, streamId, 3), {
        address: "127.0.0.1",
        port: 5000,
        family: "IPv4",
        size: 0,
      } as never);
      const retransmitted = dataPackets(sent, sendKey, streamId).filter((p) => p.streamSeq === 0);
      expect(retransmitted.length).toBe(1);
    } finally {
      session.destroy();
    }
  });

  it("does not retransmit when the gap is only reordered", async () => {
    const { session, sent, sendKey, recvKey } = harness();
    try {
      await session.sendData(7, 0, randomBytes(8 * 1024));
      const streamId = 107;
      sent.length = 0;
      // 2 arrives, then 0 and 1: reordering, not loss.
      for (const seq of [2, 0, 1]) {
        session.receiveDatagram(ack(recvKey, 10 + seq, streamId, seq), {
          address: "127.0.0.1",
          port: 5000,
          family: "IPv4",
          size: 0,
        } as never);
      }
      expect(dataPackets(sent, sendKey, streamId)).toHaveLength(0);
    } finally {
      session.destroy();
    }
  });

  it("coalesces bulk stream ACKs into a single batched PKT_ACK datagram", async () => {
    const { session, sent, sendKey, recvKey } = harness();
    try {
      sent.length = 0;
      const rinfo = { address: "127.0.0.1", port: 5000, family: "IPv4", size: 0 } as never;
      // Deliver 10 data chunks on bulk stream 101: must be coalesced, not 10 separate ACKs.
      for (let i = 0; i < 10; i++) {
        session.receiveDatagram(
          packet(recvKey, 0x03, 100 + i, 101, i, 0x04, Buffer.alloc(16, i)),
          rinfo,
        );
      }
      expect(sent).toHaveLength(0);
      session.flushAcks();
      expect(sent).toHaveLength(1);
      const ackPkt = opened(sendKey, sent[0]!);
      expect(ackPkt.type).toBe(0x04);
      expect(ackPkt.plaintext.readUInt16BE(0)).toBe(10);
      expect(ackPkt.plaintext.readUInt16BE(2)).toBe(101);
      expect(ackPkt.plaintext.readUInt32BE(4)).toBe(0);
      expect(ackPkt.plaintext.readUInt32BE(4 + 9 * 6)).toBe(9);
    } finally {
      session.destroy();
    }
  });

  it("requires RFC 9000 PATH_CHALLENGE/PATH_RESPONSE before migrating peer address", () => {
    const { session, sent, sendKey, recvKey } = harness();
    try {
      sent.length = 0;
      const newRinfo = { address: "10.0.0.99", port: 6123, family: "IPv4", size: 0 } as never;
      // First authenticated packet from a new address triggers PATH_CHALLENGE without migrating yet.
      session.receiveDatagram(packet(recvKey, 0x05, 50, 0, 0, 0, Buffer.alloc(8, 1)), newRinfo);
      expect(session.address).toBe("127.0.0.1");
      expect(session.port).toBe(5000);
      const challenge = sent.map((d) => opened(sendKey, d)).find((p) => p.type === 0x08);
      expect(challenge).toBeDefined();
      expect(challenge!.plaintext.length).toBe(8);

      // Wrong token does not migrate.
      const wrong = Buffer.alloc(8, 0xff);
      session.receiveDatagram(packet(recvKey, 0x09, 51, 0, 0, 0, wrong), newRinfo);
      expect(session.address).toBe("127.0.0.1");

      // Matching PATH_RESPONSE commits the migration.
      session.receiveDatagram(packet(recvKey, 0x09, 52, 0, 0, 0, challenge!.plaintext), newRinfo);
      expect(session.address).toBe("10.0.0.99");
      expect(session.port).toBe(6123);
    } finally {
      session.destroy();
    }
  });
});
