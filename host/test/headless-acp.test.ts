import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "vitest";
import { HeadlessAcpSession } from "../src/acp/headless_session.ts";
import type { Json } from "../src/acp/jsonrpc.ts";
import type { PhoneLink } from "../src/acp/phone_link.ts";
import { BAYA_META } from "../src/acp/schema.ts";

const tempDirs: string[] = [];

afterEach(() => {
  for (const dir of tempDirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

function createMockAcpAgentScript(dir: string): string {
  const script = join(dir, "mock-acp.mjs");
  writeFileSync(
    script,
    `
import { createInterface } from "node:readline";
const rl = createInterface({ input: process.stdin });
let nextId = 1;
const pending = new Map();
const send = (msg) => process.stdout.write(JSON.stringify(msg) + "\\n");

rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.id !== undefined && !msg.method) {
    const cb = pending.get(msg.id);
    if (cb) {
      pending.delete(msg.id);
      cb(msg.result);
    }
    return;
  }
  if (msg.method === "initialize") {
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: { protocolVersion: 1, agentCapabilities: {} },
    });
  } else if (msg.method === "session/new") {
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: { sessionId: "acp_remote_1", configOptions: [{ id: "model", currentValue: "mock-1" }] },
    });
  } else if (msg.method === "session/prompt") {
    send({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId: "acp_remote_1",
        update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "planning" } },
      },
    });
    const reqId = nextId++;
    pending.set(reqId, (res) => {
      const outcome = res?.outcome?.optionId ?? "denied";
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: "acp_remote_1",
          update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "perm=" + outcome } },
        },
      });
      send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
    });
    send({
      jsonrpc: "2.0",
      id: reqId,
      method: "session/request_permission",
      params: {
        sessionId: "acp_remote_1",
        toolCall: { title: "Bash", rawInput: { command: "echo hi" } },
        options: [
          { optionId: "once", kind: "allow_once", name: "Allow once" },
          { optionId: "always", kind: "allow_always", name: "Allow always" },
          { optionId: "deny", kind: "reject_once", name: "Deny" },
        ],
      },
    });
  }
});
`,
  );
  return script;
}

describe("HeadlessAcpSession", () => {
  test("streams ACP updates, routes structured permissions, and supports epoch/seq catch-up", async () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-acp-headless-"));
    tempDirs.push(dir);
    const script = createMockAcpAgentScript(dir);
    const approvals: Json[] = [];
    const session = new HeadlessAcpSession(
      { id: "mock-acp", name: "Mock ACP", command: [process.execPath, script] },
      dir,
      {
        title: "Headless Run",
        onChange: () => {},
        onApproval: async (_s, params) => {
          approvals.push(params);
          return { allow: true, always: true };
        },
      },
    );

    const notified: { method: string; params: Json }[] = [];
    const phone: PhoneLink = {
      key: "phone-1",
      notify(method, params) {
        notified.push({ method, params });
      },
      ask: () => ({ id: 1, result: Promise.resolve({}) }),
    };

    try {
      await session.start();
      expect(session.agentSessionId).toBe("acp_remote_1");
      const meta = (session.info()["_meta"] as Record<string, Json>)[BAYA_META]!;
      expect(meta["syncLevel"]).toBe("live");
      expect(meta["mode"]).toBe("acp");

      const setup = await session.attach(phone, true);
      expect(setup["configOptions"]).toEqual([{ id: "model", currentValue: "mock-1" }]);

      const reply = await session.prompt(phone, {
        prompt: [{ type: "text", text: "run echo" }],
      });
      expect(reply.stopReason).toBe("end_turn");
      expect(approvals).toHaveLength(1);
      expect(approvals[0]?.["tool_name"]).toBe("Bash");

      const updates = notified
        .filter((n) => n.method === "session/update")
        .map((n) => n.params["update"] as Json);
      expect(updates.map((u) => u["sessionUpdate"])).toEqual([
        "user_message_chunk",
        "agent_thought_chunk",
        "agent_message_chunk",
      ]);
      expect(((updates[2]?.["content"] ?? {}) as Json)["text"]).toBe("perm=always");

      // Catch-up via epoch/seq only delivers missed updates.
      const phone2Notified: Json[] = [];
      const phone2: PhoneLink = {
        key: "phone-2",
        notify: (_m, p) => phone2Notified.push(p),
        ask: () => ({ id: 1, result: Promise.resolve({}) }),
      };
      const catchup = await session.attach(phone2, true, { epoch: session.epoch, seq: 1 });
      const catchMeta = (catchup["_meta"] as Record<string, Json>)[BAYA_META]!;
      expect(catchMeta["caughtUp"]).toBe(true);
      expect(phone2Notified).toHaveLength(2);
    } finally {
      session.destroy();
    }
  });
});
