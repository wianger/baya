import { createCipheriv, createDecipheriv } from "node:crypto";
import { createSocket, type Socket } from "node:dgram";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { inflateRawSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import { agySteps } from "../src/herdr/agy.ts";
import type { PaneHost } from "../src/herdr/app.ts";
import { PaneSession } from "../src/herdr/pane_session.ts";
import { fromClaude } from "../src/herdr/record_parsers.ts";
import { forgetRecord } from "../src/herdr/records.ts";
import { generateEd25519Keypair } from "../src/pairing/crypto.ts";
import { PROLOGUE, transportStats } from "../src/transport/direct_server.ts";
import {
  generateMlKem768KeyPair,
  Initiator,
  keyPairFromPrivate,
  x25519FromEd25519Seed,
  x25519PublicFromEd25519,
} from "../src/transport/noise.ts";
import { QuicDirectServer } from "../src/transport/quic_server.ts";
import { discoverCandidateEndpoints } from "../src/transport/tunnel.ts";

function quicNonce(packetNum: number): Buffer {
  const n = Buffer.alloc(12);
  n.writeBigUInt64LE(BigInt(packetNum >>> 0), 4);
  return n;
}

function buildQuicPacket(
  key: Buffer,
  type: number,
  connId: number,
  packetNum: number,
  streamId: number,
  streamSeq: number,
  flags: number,
  payload: Buffer,
): Buffer {
  const header = Buffer.alloc(16);
  header[0] = type;
  header.writeUInt32BE(connId >>> 0, 1);
  header.writeUInt32BE(packetNum >>> 0, 5);
  header.writeUInt16BE(streamId & 0xffff, 9);
  header.writeUInt32BE(streamSeq >>> 0, 11);
  header[15] = flags & 0xff;
  const cipher = createCipheriv("chacha20-poly1305", key, quicNonce(packetNum), {
    authTagLength: 16,
  });
  cipher.setAAD(header);
  const enc = Buffer.concat([cipher.update(payload), cipher.final()]);
  return Buffer.concat([header, enc, cipher.getAuthTag()]);
}

function openQuicPacket(
  key: Buffer,
  datagram: Buffer,
): { type: number; streamId: number; streamSeq: number; flags: number; plaintext: Buffer } {
  const header = datagram.subarray(0, 16);
  const body = datagram.subarray(16, datagram.length - 16);
  const tag = datagram.subarray(datagram.length - 16);
  const packetNum = header.readUInt32BE(5);
  const decipher = createDecipheriv("chacha20-poly1305", key, quicNonce(packetNum), {
    authTagLength: 16,
  });
  decipher.setAAD(header);
  decipher.setAuthTag(tag);
  const plaintext = Buffer.concat([decipher.update(body), decipher.final()]);
  return {
    type: header[0]!,
    streamId: header.readUInt16BE(9),
    streamSeq: header.readUInt32BE(11),
    flags: header[15]!,
    plaintext,
  };
}

function waitForStreamJson(
  socket: Socket,
  recvKey: Buffer,
  wantId?: number,
): Promise<Record<string, unknown>> {
  return new Promise((resolve, reject) => {
    const pieces = new Map<number, Buffer[]>();
    const timer = setTimeout(() => {
      socket.off("message", onMsg);
      reject(new Error("Timed out waiting for QUIC JSON response"));
    }, 3000);
    const onMsg = (msg: Buffer) => {
      if (msg.length < 32) return;
      try {
        const pkt = openQuicPacket(recvKey, msg);
        if (pkt.type !== 0x03) return; // Ignore ACK/PONG/PATH_CHALLENGE
        const list = pieces.get(pkt.streamId) ?? [];
        list.push(pkt.plaintext);
        pieces.set(pkt.streamId, list);
        if ((pkt.flags & 0x01) !== 0) {
          pieces.delete(pkt.streamId);
          let joined: Buffer = Buffer.concat(list);
          if ((pkt.flags & 0x02) !== 0) joined = inflateRawSync(joined);
          const parsed = JSON.parse(joined.toString("utf8")) as Record<string, unknown>;
          if (wantId !== undefined && parsed["id"] !== wantId) return;
          clearTimeout(timer);
          socket.off("message", onMsg);
          resolve(parsed);
        }
      } catch {
        // Ignore unrelated datagrams.
      }
    };
    socket.on("message", onMsg);
  });
}

describe("P4 Host features: BayaQUIC multi-stream UDP & Chat delta dedup", () => {
  it("QuicDirectServer performs Noise_IKpq UDP handshake, serves multi-stream RPC, and migrates across client sockets", async () => {
    const hostEd = generateEd25519Keypair();
    const phoneEd = generateEd25519Keypair();
    const phoneKeyB64 = Buffer.from(phoneEd.publicKey).toString("base64");

    const fakeHub = {
      connect: () => {},
      disconnect: () => {},
      isPaired: (k: string) => k === phoneKeyB64,
      seen: () => {},
      list: () => [],
      agents: async () => [{ id: "claude", name: "Claude Code", available: true }],
    } as unknown as SessionHub;

    const server = new QuicDirectServer(fakeHub, hostEd);
    const port = await server.start(0, "127.0.0.1");
    expect(port).toBeGreaterThan(0);

    const client1 = createSocket("udp4");
    const client2 = createSocket("udp4");
    try {
      await new Promise<void>((r) => client1.bind(0, "127.0.0.1", () => r()));
      await new Promise<void>((r) => client2.bind(0, "127.0.0.1", () => r()));

      const connId = 0x12345678;
      const pq = generateMlKem768KeyPair();
      const initiator = new Initiator({
        prologue: PROLOGUE,
        staticKey: keyPairFromPrivate(x25519FromEd25519Seed(phoneEd.secretKey)),
        remoteStatic: x25519PublicFromEd25519(hostEd.publicKey),
      });
      const hello = initiator.writeMessage(
        Buffer.from(
          JSON.stringify({
            ed25519: phoneKeyB64,
            pqEk: pq.encapsulationKey.toString("base64"),
          }),
        ),
      );

      // Receive chunked PKT_HANDSHAKE_RESP
      const respPromise = new Promise<Buffer>((resolve, reject) => {
        const chunks = new Map<number, Buffer>();
        let total = 0;
        const timer = setTimeout(() => reject(new Error("Handshake reply timeout")), 3000);
        const onMsg = (msg: Buffer) => {
          if (msg[0] !== 0x02 || msg.readUInt32BE(1) !== connId) return;
          const idx = msg[5]!;
          total = msg[6]!;
          chunks.set(idx, Buffer.from(msg.subarray(7)));
          if (chunks.size === total) {
            clearTimeout(timer);
            client1.off("message", onMsg);
            const parts: Buffer[] = [];
            for (let i = 0; i < total; i++) parts.push(chunks.get(i)!);
            resolve(Buffer.concat(parts));
          }
        };
        client1.on("message", onMsg);
      });

      // Send chunked PKT_HANDSHAKE_INIT
      const chunkSize = 1150;
      const totalChunks = Math.ceil(hello.length / chunkSize);
      for (let i = 0; i < totalChunks; i++) {
        const slice = hello.subarray(i * chunkSize, (i + 1) * chunkSize);
        const pkt = Buffer.alloc(7 + slice.length);
        pkt[0] = 0x01;
        pkt.writeUInt32BE(connId, 1);
        pkt[5] = i;
        pkt[6] = totalChunks;
        slice.copy(pkt, 7);
        client1.send(pkt, port, "127.0.0.1");
      }

      const respBuf = await respPromise;
      const { payload: respPayload, session } = initiator.readMessage(respBuf, (raw) => {
        const meta = JSON.parse(raw.toString("utf8")) as { pqCt?: string };
        return meta.pqCt ? pq.decapsulate(Buffer.from(meta.pqCt, "base64")) : null;
      });
      const meta = JSON.parse(respPayload.toString("utf8")) as {
        transport?: string;
        pqSuite?: string;
      };
      expect(meta.transport).toBe("quic");
      expect(meta.pqSuite).toBe("ml-kem-768");
      expect(session.postQuantum).toBe(true);
      expect(transportStats().quicLinks).toBeGreaterThanOrEqual(1);

      const sendKey = session.send.exportKey();
      const recvKey = session.receive.exportKey();

      // Send `initialize` RPC on Stream 0
      const initReplyPromise = waitForStreamJson(client1, recvKey);
      const initReq = Buffer.from(
        JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }),
      );
      client1.send(
        buildQuicPacket(sendKey, 0x03, connId, 1, 0, 0, 0x01, initReq),
        port,
        "127.0.0.1",
      );
      const initReply = await initReplyPromise;
      expect(initReply["id"]).toBe(1);
      expect(initReply["result"]).toBeTruthy();

      // Connection migration: send `session/list` on Stream 1 from a DIFFERENT UDP socket (new port),
      // and respond to the host's RFC 9000 PATH_CHALLENGE so migration commits cleanly.
      client2.on("message", (msg) => {
        if (msg.length < 32) return;
        try {
          const pkt = openQuicPacket(recvKey, msg);
          if (pkt.type === 0x08 && pkt.plaintext.length === 8) {
            client2.send(
              buildQuicPacket(sendKey, 0x09, connId, 3, 0, 0, 0, pkt.plaintext),
              port,
              "127.0.0.1",
            );
          }
        } catch {
          // Ignore non-QUIC datagrams.
        }
      });
      const listReplyPromise = waitForStreamJson(client2, recvKey, 2);
      const listReq = Buffer.from(
        JSON.stringify({ jsonrpc: "2.0", id: 2, method: "session/list", params: {} }),
      );
      client2.send(
        buildQuicPacket(sendKey, 0x03, connId, 2, 1, 0, 0x01, listReq),
        port,
        "127.0.0.1",
      );
      const listReply = await listReplyPromise;
      expect(listReply["id"]).toBe(2);
      expect((listReply["result"] as { sessions: unknown[] }).sessions).toEqual([]);
    } finally {
      client1.close();
      client2.close();
      server.close();
    }
  });

  it("discoverCandidateEndpoints advertises quic:// endpoints when quicPort is active", () => {
    const endpoints = discoverCandidateEndpoints({
      tailnetEndpoint: "https://host.ts.net/baya-pair/wsl/direct",
      localPort: 7480,
      quicPort: 7481,
    });
    expect(endpoints.some((e) => e.startsWith("quic://") && e.endsWith(":7481"))).toBe(true);
    expect(endpoints).toContain("https://host.ts.net/baya-pair/wsl/direct");
  });

  it("PaneSession emits only incremental text deltas for growing records and avoids duplicates on multi-block messages", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-p4-dedup-"));
    try {
      const recordFile = join(dir, "session.jsonl");
      const writeLines = (lines: unknown[]) => {
        writeFileSync(recordFile, `${lines.map((l) => JSON.stringify(l)).join("\n")}\n`);
      };

      // Initial record with a growing thought + two blocks sharing message.id
      writeLines([
        {
          type: "assistant",
          uuid: "u1",
          message: {
            id: "msg-1",
            content: [
              { type: "thinking", thinking: "Step 1" },
              { type: "text", text: "Hello" },
            ],
          },
        },
        {
          type: "assistant",
          uuid: "u2",
          parentUuid: "u1",
          message: {
            id: "msg-1",
            content: [{ type: "text", text: " world" }],
          },
        },
      ]);

      const fakeApp = {
        screen: async () => ({ text: "" }),
      } as unknown as PaneHost;

      const session = new PaneSession(
        {
          paneId: "p1",
          tabId: "t1",
          workspaceId: "w1",
          agent: "claude",
          cwd: dir,
          title: "Test",
          workspace: "ws",
          status: "working",
          session: { kind: "path", value: recordFile },
        },
        fakeApp,
        () => {},
      );

      const received: Record<string, unknown>[] = [];
      const phone = {
        key: "test-phone",
        ask: () => ({ id: 1, result: Promise.resolve({}) }),
        notify: (_method: string, params: Record<string, unknown>) => {
          const update = params["update"] as Record<string, unknown> | undefined;
          if (update) received.push(update);
        },
      };

      session.attach(phone, true);
      const initialTexts = received.filter(
        (u) =>
          u["sessionUpdate"] === "agent_thought_chunk" ||
          u["sessionUpdate"] === "agent_message_chunk",
      );
      expect(initialTexts.length).toBe(3);
      received.length = 0;

      // Simulate record rewrite where thinking text grows cumulatively while the 2 text blocks stay unchanged
      writeLines([
        {
          type: "assistant",
          uuid: "u1",
          message: {
            id: "msg-1",
            content: [
              { type: "thinking", thinking: "Step 1 -> Step 2" },
              { type: "text", text: "Hello" },
            ],
          },
        },
        {
          type: "assistant",
          uuid: "u2",
          parentUuid: "u1",
          message: {
            id: "msg-1",
            content: [{ type: "text", text: " world" }],
          },
        },
      ]);
      forgetRecord(recordFile);

      // Trigger read() directly
      (session as unknown as { read: () => void }).read();

      const deltaTexts = received.filter(
        (u) =>
          u["sessionUpdate"] === "agent_thought_chunk" ||
          u["sessionUpdate"] === "agent_message_chunk",
      );
      expect(deltaTexts.length).toBe(1);
      expect(deltaTexts[0]?.["sessionUpdate"]).toBe("agent_thought_chunk");
      expect((deltaTexts[0]?.["content"] as { text?: string })?.text).toBe(" -> Step 2");

      session.stop();

      // Also verify real Agy SQLite growing reply/thought step emits only deltas
      const agyDbPath = join(dir, "agy-test.db");
      const db = new DatabaseSync(agyDbPath);
      const encodeVarint = (val: number): Buffer => {
        const out: number[] = [];
        let v = val >>> 0;
        do {
          let b = v & 0x7f;
          v >>>= 7;
          if (v > 0) b |= 0x80;
          out.push(b);
        } while (v > 0);
        return Buffer.from(out);
      };
      const encodeBytes = (fieldNum: number, payload: Buffer): Buffer =>
        Buffer.concat([encodeVarint((fieldNum << 3) | 2), encodeVarint(payload.length), payload]);
      const encodeReplyStep = (thought: string, reply: string): Buffer =>
        encodeBytes(
          20,
          Buffer.concat([
            encodeBytes(3, Buffer.from(thought, "utf8")),
            encodeBytes(1, Buffer.from(reply, "utf8")),
          ]),
        );
      db.exec("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB)");
      db.prepare("INSERT INTO steps (idx, step_type, step_payload) VALUES (1, 15, ?)").run(
        encodeReplyStep("Thinking A", "Reply 1"),
      );
      const agySession = new PaneSession(
        {
          paneId: "p2",
          tabId: "t2",
          workspaceId: "w1",
          agent: "agy",
          cwd: dir,
          title: "Agy",
          workspace: "ws",
          status: "working",
          session: { kind: "path", value: agyDbPath },
        },
        fakeApp,
        () => {},
      );
      try {
        const agyReceived: Record<string, unknown>[] = [];
        agySession.attach(
          {
            key: "test-phone",
            ask: () => ({ id: 1, result: Promise.resolve({}) }),
            notify: (_m, p) => {
              const u = p["update"] as Record<string, unknown> | undefined;
              if (u) agyReceived.push(u);
            },
          },
          true,
        );
        agyReceived.length = 0;

        // Grow both thought and reply in SQLite in-place (exact Agy streaming behavior)
        db.prepare("UPDATE steps SET step_payload = ? WHERE idx = 1").run(
          encodeReplyStep("Thinking A + B", "Reply 1 + 2"),
        );
        db.close();
        // Force mtime/stamp refresh and read
        (agySession as unknown as { lastRecordStamp: string | null }).lastRecordStamp = null;
        (agySession as unknown as { read: () => void }).read();

        const agyDeltas = agyReceived.filter(
          (u) =>
            u["sessionUpdate"] === "agent_thought_chunk" ||
            u["sessionUpdate"] === "agent_message_chunk",
        );
        expect(agyDeltas.length).toBe(2);
        expect((agyDeltas[0]?.["content"] as { text?: string })?.text).toBe(" + B");
        expect((agyDeltas[1]?.["content"] as { text?: string })?.text).toBe(" + 2");
      } finally {
        agySession.stop();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("agySteps parses field 19.3.1 user messages and fromClaude surfaces trailing queued_command attachments", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-p4-queue-"));
    try {
      const encodeVarint = (val: number): Buffer => {
        const out: number[] = [];
        let v = val >>> 0;
        do {
          let b = v & 0x7f;
          v >>>= 7;
          if (v > 0) b |= 0x80;
          out.push(b);
        } while (v > 0);
        return Buffer.from(out);
      };
      const encodeBytes = (fieldNum: number, payload: Buffer): Buffer =>
        Buffer.concat([encodeVarint((fieldNum << 3) | 2), encodeVarint(payload.length), payload]);

      // Agy step_type=14 with text ONLY in 19.3.1 (no 19.2)
      const agyDb = join(dir, "queue.db");
      const db = new DatabaseSync(agyDb);
      db.exec("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB)");
      const userStep19_3_1 = encodeBytes(
        19,
        encodeBytes(3, encodeBytes(1, Buffer.from("Queued from desktop CLI", "utf8"))),
      );
      db.prepare("INSERT INTO steps (idx, step_type, step_payload) VALUES (1, 14, ?)").run(
        userStep19_3_1,
      );
      db.close();

      const steps = agySteps(agyDb);
      expect(steps.length).toBe(1);
      expect(steps[0]).toEqual({ kind: "user", id: "agy-1", text: "Queued from desktop CLI" });

      // Claude JSONL ending with a mid-turn queued_command attachment
      const parsed = fromClaude([
        {
          type: "user",
          uuid: "u1",
          message: { content: "Initial task" },
        },
        {
          type: "assistant",
          uuid: "a1",
          parentUuid: "u1",
          message: { id: "m1", content: [{ type: "text", text: "Working..." }] },
        },
        {
          type: "attachment",
          uuid: "q1",
          parentUuid: "a1",
          attachment: { type: "queued_command", prompt: "Follow-up sent via queue" },
        },
      ]);
      const userMsgs = parsed.updates
        .filter((u) => u["sessionUpdate"] === "user_message_chunk")
        .map((u) => (u["content"] as { text?: string })?.text);
      expect(userMsgs).toEqual(["Initial task", "Follow-up sent via queue"]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("PaneSession honors user-provided session title without agent auto-renaming and isolates excluded records", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-p4-title-"));
    try {
      const recordFile = join(dir, "existing.jsonl");
      writeFileSync(
        recordFile,
        `${JSON.stringify({ type: "ai-title", aiTitle: "Agent Auto Title" })}\n${JSON.stringify({
          type: "user",
          uuid: "u1",
          message: { content: "Old session message" },
        })}\n`,
      );
      const fakeApp = {
        screen: async () => ({ text: "" }),
      } as unknown as PaneHost;

      // User-named session pointing at a record with ai-title keeps user title
      const named = new PaneSession(
        {
          paneId: "p-named",
          tabId: "t-named",
          workspaceId: "w1",
          agent: "claude",
          cwd: dir,
          title: "pane-default",
          workspace: "ws",
          status: "idle",
          session: { kind: "path", value: recordFile },
        },
        fakeApp,
        () => {},
        0,
        { title: "My Custom Session" },
      );
      try {
        named.attach(
          {
            key: "p",
            ask: () => ({ id: 1, result: Promise.resolve({}) }),
            notify: () => {},
          },
          true,
        );
        expect(named.title).toBe("My Custom Session");
      } finally {
        named.stop();
      }

      // Queued items are cleared when the agent merges multiple queued prompts into one user turn
      const mergedFile = join(dir, "merged.jsonl");
      writeFileSync(mergedFile, "");
      const qSession = new PaneSession(
        {
          paneId: "p-q",
          tabId: "t-q",
          workspaceId: "w1",
          agent: "claude",
          cwd: dir,
          title: "q",
          workspace: "ws",
          status: "working",
          session: { kind: "path", value: mergedFile },
        },
        fakeApp,
        () => {},
      );
      try {
        (
          qSession as unknown as {
            queued: { id: string; text: string; after: number }[];
          }
        ).queued = [
          { id: "m1", text: "first queued msg", after: 0 },
          { id: "m2", text: "second queued msg", after: 0 },
        ];
        writeFileSync(
          mergedFile,
          `${JSON.stringify({
            type: "user",
            uuid: "u-merged",
            message: { content: "first queued msg\nsecond queued msg" },
          })}\n`,
        );
        forgetRecord(mergedFile);
        (qSession as unknown as { load: () => void }).load();
        expect((qSession as unknown as { queued: unknown[] }).queued).toEqual([]);
      } finally {
        qSession.stop();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
