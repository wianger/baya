/**
 * Recorded golden replay contract tests:
 *  1. Real-world quota screen & OAuth balance captures (Claude v2, Agy, dsh CN/EN/OAuth)
 *  2. Recorded Headless ACP stdio JSON-RPC stream + native permission approval round-trip
 */
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { HeadlessAcpSession } from "../src/acp/headless_session.ts";
import type { Json } from "../src/acp/jsonrpc.ts";
import type { PhoneLink } from "../src/acp/phone_link.ts";
import { BAYA_META } from "../src/acp/schema.ts";
import {
  agyUsage,
  claudeUsage,
  dshBalance,
  parseDshAccountSummary,
} from "../src/runtime/usage_probes.ts";

const ROOT = resolve(fileURLToPath(new URL("../..", import.meta.url)));
const FIXTURES = JSON.parse(
  readFileSync(join(ROOT, ".orchestration", "contracts", "replay_fixtures.json"), "utf8"),
);

const tempDirs: string[] = [];
afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Recorded quota & balance replay contracts", () => {
  const now: number = FIXTURES.now;

  it("replays Claude Code v2.1.333 /usage capture", () => {
    const f = FIXTURES.quotas.claude_v2_usage;
    const got = claudeUsage(f.screen, now);
    expect(got).not.toBeNull();
    expect(got!.agent).toBe(f.expected.agent);
    expect(got!.plan).toBe(f.expected.plan);
    expect(got!.windows).toHaveLength(f.expected.windowCount);
    expect(got!.windows[0]).toMatchObject(f.expected.windows[0]);
    expect(got!.windows[1]).toMatchObject(f.expected.windows[1]);
  });

  it("replays Antigravity /usage capture", () => {
    const f = FIXTURES.quotas.agy_usage;
    const got = agyUsage(f.screen, now);
    expect(got).not.toBeNull();
    expect(got!.agent).toBe(f.expected.agent);
    expect(got!.plan).toBe(f.expected.plan);
    expect(got!.windows).toHaveLength(f.expected.windowCount);
    expect(got!.windows.map((w) => w.usedPct)).toEqual(f.expected.usedPcts);
  });

  it("replays dsh /balance Chinese and English captures", () => {
    for (const key of ["dsh_balance_zh", "dsh_balance_en"] as const) {
      const f = FIXTURES.quotas[key];
      const got = dshBalance(f.screen, now);
      expect(got).not.toBeNull();
      expect(got!.agent).toBe(f.expected.agent);
      expect(got!.balance).toEqual({
        currency: f.expected.currency,
        total: f.expected.total,
        granted: f.expected.granted,
        toppedUp: f.expected.toppedUp,
        available: f.expected.available,
      });
    }
  });

  it("replays DeepSeek OAuth get_user_summary payload", () => {
    const f = FIXTURES.quotas.dsh_oauth_summary;
    const got = parseDshAccountSummary(f.payload, now);
    expect(got).not.toBeNull();
    expect(got!.plan).toBe(f.expected.plan);
    expect(got!.balance).toEqual({
      currency: f.expected.currency,
      total: f.expected.total,
      granted: f.expected.granted,
      toppedUp: f.expected.toppedUp,
      available: f.expected.available,
    });
  });
});

describe("Recorded Headless ACP JSON-RPC replay contract", () => {
  it("replays thought, tool call, permission approval, and assistant reply with monotonic seq", async () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-replay-acp-"));
    tempDirs.push(dir);
    const replay = FIXTURES.headless_acp_replay;
    const agentScript = join(dir, "replay-acp-agent.mjs");
    writeFileSync(
      agentScript,
      `
import { createInterface } from "node:readline";
const replay = ${JSON.stringify(replay)};
const rl = createInterface({ input: process.stdin });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\\n");
let pendingPermResolve = null;

rl.on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.id !== undefined && msg.method === undefined) {
    if (pendingPermResolve) pendingPermResolve(msg.result);
    return;
  }
  if (msg.method === "initialize") {
    send({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  } else if (msg.method === "session/new") {
    send({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "replay-remote-1", modes: { currentModeId: "default", availableModes: [] } } });
  } else if (msg.method === "session/prompt") {
    (async () => {
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "replay-remote-1", update: replay.updates[0] } });
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "replay-remote-1", update: replay.updates[1] } });
      const decision = await new Promise((resolve) => {
        pendingPermResolve = resolve;
        send({
          jsonrpc: "2.0",
          id: 99,
          method: "session/request_permission",
          params: { sessionId: "replay-remote-1", ...replay.permission },
        });
      });
      if (decision?.outcome?.optionId !== "allow_once") {
        send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "cancelled" } });
        return;
      }
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "replay-remote-1", update: replay.updates[2] } });
      send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "replay-remote-1", update: replay.updates[3] } });
      send({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } });
    })();
  }
});
`,
    );

    const emitted: { method: string; params: Json }[] = [];
    const asked: Json[] = [];
    const phone: PhoneLink = {
      key: "phone-replay",
      notify: (method, params) => emitted.push({ method, params }),
      ask: () => ({ id: 1, result: Promise.resolve({}) }),
    };

    const session = new HeadlessAcpSession(
      {
        id: "dsh",
        name: "DSH Replay",
        command: [process.execPath, agentScript],
      },
      dir,
      {
        id: "replay-local-1",
        title: "Replay Test",
        onChange: () => {},
        onApproval: async (_s, params) => {
          asked.push(params);
          return { allow: true };
        },
      },
    );

    try {
      await session.start();
      await session.attach(phone, true);
      const result = await session.prompt(phone, {
        prompt: [{ type: "text", text: replay.prompt }],
      });
      expect(result.stopReason).toBe("end_turn");
      expect(asked).toHaveLength(1);

      const updates = emitted.filter((e) => e.method === "session/update");
      const seqs = updates.map(
        (u) => ((u.params["_meta"] as Record<string, Json>)?.[BAYA_META] as Json)?.["seq"],
      );
      expect(seqs.every((s) => typeof s === "number")).toBe(true);
      for (let i = 1; i < seqs.length; i++) {
        expect((seqs[i] as number) > (seqs[i - 1] as number)).toBe(true);
      }
      const types = updates.map((u) => (u.params["update"] as Json)?.["sessionUpdate"]);
      expect(types).toContain("agent_thought_chunk");
      expect(types).toContain("tool_call");
      expect(types).toContain("tool_call_update");
      expect(types).toContain("agent_message_chunk");
    } finally {
      await session.close();
    }
  });
});
