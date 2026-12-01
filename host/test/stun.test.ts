import { createSocket } from "node:dgram";
import { describe, expect, test } from "vitest";
import {
  buildStunBindingRequest,
  parseStunBindingResponse,
  STUN_MAGIC_COOKIE,
  StunDiscovery,
} from "../src/transport/stun.ts";

function buildFakeStunResponse(
  txId: Buffer,
  ipOctets: [number, number, number, number],
  port: number,
): Buffer {
  const ipNum =
    (((ipOctets[0] << 24) | (ipOctets[1] << 16) | (ipOctets[2] << 8) | ipOctets[3]) >>> 0) ^
    STUN_MAGIC_COOKIE;
  const xPort = port ^ (STUN_MAGIC_COOKIE >>> 16);
  const resp = Buffer.alloc(32);
  resp.writeUInt16BE(0x0101, 0); // Binding Success Response
  resp.writeUInt16BE(12, 2); // Message length
  resp.writeUInt32BE(STUN_MAGIC_COOKIE, 4);
  txId.copy(resp, 8);
  resp.writeUInt16BE(0x0020, 20); // XOR-MAPPED-ADDRESS
  resp.writeUInt16BE(8, 22);
  resp[24] = 0;
  resp[25] = 0x01; // IPv4
  resp.writeUInt16BE(xPort, 26);
  resp.writeUInt32BE(ipNum >>> 0, 28);
  return resp;
}

describe("RFC 5389 STUN discovery", () => {
  test("parses XOR-MAPPED-ADDRESS and rejects mismatched transaction IDs", () => {
    const { packet, txId } = buildStunBindingRequest();
    expect(packet.length).toBe(20);
    expect(packet.readUInt32BE(4)).toBe(STUN_MAGIC_COOKIE);

    const resp = buildFakeStunResponse(txId, [203, 0, 113, 42], 51820);
    expect(parseStunBindingResponse(resp, txId)).toEqual({
      address: "203.0.113.42",
      port: 51820,
    });
    const wrongTx = Buffer.alloc(12, 0xff);
    expect(parseStunBindingResponse(resp, wrongTx)).toBeNull();
  });

  test("discovers reflexive endpoint over a shared UDP socket via StunDiscovery", async () => {
    const server = createSocket("udp4");
    const client = createSocket("udp4");
    const stun = new StunDiscovery();
    try {
      await new Promise<void>((resolve) => server.bind(0, "127.0.0.1", resolve));
      await new Promise<void>((resolve) => client.bind(0, "127.0.0.1", resolve));
      const serverPort = server.address().port;
      server.on("message", (msg, rinfo) => {
        const txId = msg.subarray(8, 20);
        server.send(
          buildFakeStunResponse(txId, [198, 51, 100, 7], 43210),
          rinfo.port,
          rinfo.address,
        );
      });
      client.on("message", (msg) => {
        stun.handleDatagram(msg);
      });

      const found = await stun.probe(client, [{ host: "127.0.0.1", port: serverPort }], 1000);
      expect(found).toEqual({ address: "198.51.100.7", port: 43210 });
      expect(stun.endpoint).toEqual({ address: "198.51.100.7", port: 43210 });
    } finally {
      stun.dispose();
      server.close();
      client.close();
    }
  });
});
