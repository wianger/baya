import { createCipheriv, createDecipheriv, randomBytes } from "node:crypto";
import type { RemoteInfo, Socket } from "node:dgram";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import { buildQRUri } from "../src/pairing/qr.ts";
import { CongestionWindow, MtuProbe } from "../src/transport/congestion.ts";
import {
  buildHeader,
  openPacket,
  PKT_PING,
  PKT_PONG,
  sealPacket,
} from "../src/transport/quic_packet.ts";
import { QuicPeerSession } from "../src/transport/quic_peer_session.ts";
import {
  buildZeroRttResp,
  deriveZeroRttKeys,
  encodeTicketPayload,
  PKT_HANDSHAKE_0RTT,
  PKT_HANDSHAKE_0RTT_RESP,
  SessionTicketStore,
  TICKET_PAYLOAD_LEN,
  verifyZeroRttInit,
} from "../src/transport/quic_tickets.ts";
import { discoverCandidateEndpoints } from "../src/transport/tunnel.ts";
import { readRelayUrl, saveRelayUrl } from "../src/transport/udp_relay.ts";

describe("BayaQUIC BBR congestion + PLPMTUD + 0-RTT + relay signaling", () => {
  it("estimates BDP window and pacing rate and backs off smoothly on loss", () => {
    const cwnd = new CongestionWindow();
    const start = cwnd.bytes;
    cwnd.onAck(64 * 1024, 40, 1000);
    cwnd.onAck(256 * 1024, 40, 1200);
    expect(cwnd.bytes).toBeGreaterThan(start);
    expect(cwnd.pacingRateBytesPerSec()).toBeGreaterThanOrEqual(256 * 1024);

    const beforeLoss = cwnd.bytes;
    cwnd.onLoss();
    expect(cwnd.bytes).toBe(Math.max(cwnd.floor, Math.floor(beforeLoss * 0.85)));
  });

  it("steps MTU ladder up on ACK and snaps back on blackhole loss", () => {
    const probe = new MtuProbe();
    expect(probe.mtu).toBe(1200);
    expect(probe.nextProbeMtu()).toBe(1350);
    probe.onProbeAcked();
    expect(probe.mtu).toBe(1350);
    expect(probe.nextProbeMtu()).toBe(1440);
    probe.onProbeAcked();
    expect(probe.mtu).toBe(1440);
    expect(probe.nextProbeMtu()).toBeNull();
    probe.onLoss();
    probe.onLoss();
    probe.onLoss();
    expect(probe.mtu).toBe(1200);
  });

  it("verifies single-use 0-RTT tickets and blocks replay", () => {
    const store = new SessionTicketStore();
    const phonePub = randomBytes(32);
    const ticket = store.issue(phonePub.toString("base64"));
    const encoded = encodeTicketPayload(ticket);
    expect(encoded.length).toBe(TICKET_PAYLOAD_LEN);

    const connId = 0x11223344;
    const nonce = randomBytes(12);
    const clientNonce = randomBytes(16);
    const header = Buffer.alloc(33);
    header[0] = PKT_HANDSHAKE_0RTT;
    header.writeUInt32BE(connId, 1);
    ticket.id.copy(header, 5);
    nonce.copy(header, 21);

    const plain = Buffer.concat([phonePub, clientNonce]);
    const cipher = createCipheriv("chacha20-poly1305", ticket.psk, nonce, { authTagLength: 16 });
    cipher.setAAD(header, { plaintextLength: plain.length });
    const ct = Buffer.concat([cipher.update(plain), cipher.final()]);
    const pkt = Buffer.concat([header, ct, cipher.getAuthTag()]);

    const first = verifyZeroRttInit(store, pkt);
    expect(first).not.toBeNull();
    expect(first!.connId).toBe(connId);
    expect(first!.clientNonce.equals(clientNonce)).toBe(true);

    // Second use of the exact same ticket MUST fail (single-use anti-replay).
    expect(verifyZeroRttInit(store, pkt)).toBeNull();

    // Server response decrypts cleanly with PSK and derives directional keys.
    const serverNonce = randomBytes(16);
    const resp = buildZeroRttResp(connId, ticket.psk, serverNonce);
    expect(resp[0]).toBe(PKT_HANDSHAKE_0RTT_RESP);
    const respHdr = resp.subarray(0, 17);
    const respDec = createDecipheriv("chacha20-poly1305", ticket.psk, respHdr.subarray(5, 17), {
      authTagLength: 16,
    });
    respDec.setAAD(respHdr, { plaintextLength: 16 });
    respDec.setAuthTag(resp.subarray(resp.length - 16));
    const gotServerNonce = Buffer.concat([
      respDec.update(resp.subarray(17, resp.length - 16)),
      respDec.final(),
    ]);
    expect(gotServerNonce.equals(serverNonce)).toBe(true);

    const keys = deriveZeroRttKeys(ticket.psk, clientNonce, serverNonce);
    expect(keys.serverSendKey.length).toBe(32);
    expect(keys.serverRecvKey.length).toBe(32);
    expect(keys.serverSendKey.equals(keys.serverRecvKey)).toBe(false);
  });

  it("persists relay URL, advertises it in candidate endpoints, and encodes it in pairing QR", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-relay-cfg-"));
    try {
      saveRelayUrl("relay.example.com:7482", dir);
      expect(readRelayUrl(dir)).toBe("baya-relay://relay.example.com:7482");
      const eps = discoverCandidateEndpoints({ localPort: 7480, bayaHome: dir });
      expect(eps).toContain("baya-relay://relay.example.com:7482");
      const qr = buildQRUri({
        token: "tok",
        publicKey: randomBytes(32),
        name: "DevBox",
        endpoint: "https://devbox.ts.net/direct",
        relayUrl: readRelayUrl(dir),
      });
      expect(qr).toContain("r=baya-relay%3A%2F%2Frelay.example.com%3A7482");
      saveRelayUrl(null, dir);
      expect(readRelayUrl(dir)).toBeNull();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("actively probes PLPMTUD ladder via padded PKT_PING / PKT_PONG and upgrades currentMtu", () => {
    const sendKey = randomBytes(32);
    const recvKey = randomBytes(32);
    const sent: Buffer[] = [];
    const fakeSocket = {
      send: (buf: Buffer) => {
        sent.push(Buffer.from(buf));
      },
    } as unknown as Socket;
    const fakeHub = {
      connect: () => {},
      disconnect: () => {},
      isPaired: () => true,
      seen: () => {},
      subscribe: () => () => {},
    } as unknown as SessionHub;
    const rinfo: RemoteInfo = { address: "127.0.0.1", family: "IPv4", port: 51000, size: 0 };

    const session = new QuicPeerSession({
      connId: 0x4242,
      address: rinfo.address,
      port: rinfo.port,
      socket: fakeSocket,
      sendKey,
      recvKey,
      postQuantum: true,
      phoneKeyBase64: "test-phone-key",
      hub: fakeHub,
      onClosed: () => {},
    });
    try {
      expect(session.currentMtu).toBe(1200);
      expect(session.probeMtuNow()).toBe(true);
      expect(sent.length).toBe(1);
      expect(sent[0]!.length).toBe(1350);

      // Simulate peer echoing the padded PKT_PING back as PKT_PONG.
      const ping1 = openPacket(sendKey, sent[0]!);
      expect(ping1.header[0]).toBe(PKT_PING);
      const pong1Hdr = buildHeader(PKT_PONG, 0x4242, 1, 0, 0, 0);
      session.receiveDatagram(sealPacket(recvKey, pong1Hdr, ping1.plaintext), rinfo);
      expect(session.currentMtu).toBe(1350);

      // Next probe climbs to 1440 bytes.
      expect(session.probeMtuNow()).toBe(true);
      expect(sent[1]!.length).toBe(1440);
      const ping2 = openPacket(sendKey, sent[1]!);
      const pong2Hdr = buildHeader(PKT_PONG, 0x4242, 2, 0, 0, 0);
      session.receiveDatagram(sealPacket(recvKey, pong2Hdr, ping2.plaintext), rinfo);
      expect(session.currentMtu).toBe(1440);
      expect(session.probeMtuNow()).toBe(false);
    } finally {
      session.destroy();
    }
  });
});
