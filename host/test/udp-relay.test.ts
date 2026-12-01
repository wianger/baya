import { createSocket } from "node:dgram";
import { afterEach, describe, expect, it } from "vitest";
import { SessionHub } from "../src/acp/hub.ts";
import { generateEd25519Keypair } from "../src/pairing/crypto.ts";
import { PROLOGUE } from "../src/transport/direct_server.ts";
import {
  generateMlKem768KeyPair,
  Initiator,
  keyPairFromPrivate,
  x25519FromEd25519Seed,
  x25519PublicFromEd25519,
} from "../src/transport/noise.ts";
import { QuicDirectServer } from "../src/transport/quic_server.ts";
import {
  buildRelayRegister,
  deriveRelayRoomId,
  PKT_RELAY_ACK,
  PKT_RELAY_DATA,
  parseRelayEndpoint,
  UdpRelayServer,
  unwrapRelayData,
  wrapRelayData,
} from "../src/transport/udp_relay.ts";

const cleanups: Array<() => void> = [];
afterEach(() => {
  while (cleanups.length > 0) cleanups.pop()!();
});

describe("Zero-trust stateless BayaQUIC UDP relay", () => {
  it("parses relay URLs and derives deterministic 16-byte room IDs", () => {
    expect(parseRelayEndpoint("udp://relay.example.com:7482")).toEqual({
      host: "relay.example.com",
      port: 7482,
    });
    expect(parseRelayEndpoint("relay.example.com:9000")).toEqual({
      host: "relay.example.com",
      port: 9000,
    });
    expect(parseRelayEndpoint("baya-relay://1.2.3.4")).toEqual({
      host: "1.2.3.4",
      port: 7482,
    });
    expect(parseRelayEndpoint("")).toBeNull();

    const kp = generateEd25519Keypair();
    const roomA = deriveRelayRoomId(kp.publicKey);
    const roomB = deriveRelayRoomId(kp.publicKey);
    expect(roomA.length).toBe(16);
    expect(roomA.equals(roomB)).toBe(true);
  });

  it("relays an opaque Noise_IKpq BayaQUIC handshake end-to-end without seeing plaintext", async () => {
    const relay = new UdpRelayServer();
    const relayPort = await relay.start(0, "127.0.0.1");
    cleanups.push(() => relay.close());

    const hostIdentity = generateEd25519Keypair();
    const hub = new SessionHub();
    const quic = new QuicDirectServer(hub, hostIdentity);
    await quic.start(0, "127.0.0.1");
    cleanups.push(() => quic.close());

    const roomId = await quic.configureRelay("127.0.0.1", relayPort);
    // Allow host register datagram to reach the relay.
    await new Promise((r) => setTimeout(r, 40));
    expect(relay.roomCount).toBe(1);

    // Simulated symmetric-NAT phone client connects exclusively through the relay.
    const phoneIdentity = generateEd25519Keypair();
    const phoneNoise = keyPairFromPrivate(x25519FromEd25519Seed(phoneIdentity.secretKey));
    const hostStaticX25519 = x25519PublicFromEd25519(hostIdentity.publicKey);
    const pq = generateMlKem768KeyPair();
    const initiator = new Initiator({
      prologue: PROLOGUE,
      staticKey: phoneNoise,
      remoteStatic: hostStaticX25519,
    });
    const hello = initiator.writeMessage(
      Buffer.from(
        JSON.stringify({
          ed25519: Buffer.from(phoneIdentity.publicKey).toString("base64"),
          pqEk: pq.encapsulationKey.toString("base64"),
          compress: "deflate",
          transport: "quic",
        }),
      ),
    );

    const clientSock = createSocket("udp4");
    cleanups.push(() => {
      try {
        clientSock.close();
      } catch {
        // Ignore.
      }
    });
    await new Promise<void>((r) => clientSock.bind(0, "127.0.0.1", () => r()));

    const acked = new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("relay ack timeout")), 2000);
      clientSock.once("message", (msg) => {
        clearTimeout(timer);
        if (msg[0] === PKT_RELAY_ACK && msg.subarray(1, 17).equals(roomId)) {
          resolve();
        } else {
          reject(new Error(`unexpected first packet 0x${msg[0]?.toString(16)}`));
        }
      });
    });
    clientSock.send(buildRelayRegister(roomId), relayPort, "127.0.0.1");
    await acked;

    // Send chunked PKT_HANDSHAKE_INIT wrapped in PKT_RELAY_DATA.
    const connId = 0x11223344;
    const chunkSize = 1150;
    const total = Math.ceil(hello.length / chunkSize);
    const respChunks = new Map<number, Buffer>();
    let respTotal = 0;

    const replyPromise = new Promise<Buffer>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("relayed handshake timeout")), 3000);
      clientSock.on("message", (msg) => {
        if (msg[0] !== PKT_RELAY_DATA) return;
        const unwrapped = unwrapRelayData(msg);
        if (!unwrapped?.roomId.equals(roomId)) return;
        const inner = unwrapped.inner;
        if (inner[0] === 0x02 && inner.readUInt32BE(1) === connId) {
          respTotal = inner[6]!;
          respChunks.set(inner[5]!, Buffer.from(inner.subarray(7)));
          if (respChunks.size === respTotal) {
            clearTimeout(timer);
            const parts: Buffer[] = [];
            for (let i = 0; i < respTotal; i++) parts.push(respChunks.get(i)!);
            resolve(Buffer.concat(parts));
          }
        }
      });
    });

    for (let i = 0; i < total; i++) {
      const slice = hello.subarray(i * chunkSize, (i + 1) * chunkSize);
      const pkt = Buffer.alloc(7 + slice.length);
      pkt[0] = 0x01;
      pkt.writeUInt32BE(connId, 1);
      pkt[5] = i;
      pkt[6] = total;
      slice.copy(pkt, 7);
      clientSock.send(wrapRelayData(roomId, pkt), relayPort, "127.0.0.1");
    }

    const replyBytes = await replyPromise;
    const { payload, session } = initiator.readMessage(replyBytes, (rawPayload) => {
      const parsed = JSON.parse(rawPayload.toString("utf8")) as { pqCt?: string };
      return parsed.pqCt ? pq.decapsulate(Buffer.from(parsed.pqCt, "base64")) : null;
    });
    const parsedReply = JSON.parse(payload.toString("utf8")) as {
      transport: string;
      pqSuite: string;
    };
    expect(parsedReply.transport).toBe("quic");
    expect(parsedReply.pqSuite).toBe("ml-kem-768");
    expect(session.postQuantum).toBe(true);
    expect(relay.forwardedPackets).toBeGreaterThanOrEqual(2);
  });
});
