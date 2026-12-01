import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { loadHeadlessSessions, saveHeadlessSessions } from "../src/acp/headless_store.ts";
import type { Json } from "../src/acp/jsonrpc.ts";
import { HookHttpServer } from "../src/control/hook_server.ts";
import { hookEventToUpdate } from "../src/herdr/pane_live_bridge.ts";

describe("headless persistence and multi-agent structured hooks", () => {
  it("persists and restores headless ACP sessions sorted by updatedAt", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-headless-store-"));
    const path = join(dir, "headless-sessions.json");
    try {
      saveHeadlessSessions(
        [
          {
            id: "acp:old",
            cwd: "/tmp/a",
            agent: "dsh",
            title: "Older",
            agentSessionId: "s-1",
            createdAt: 1000,
            updatedAt: 2000,
          },
          {
            id: "acp:new",
            cwd: "/tmp/b",
            agent: "agy",
            title: null,
            agentSessionId: "s-2",
            createdAt: 1500,
            updatedAt: 5000,
          },
        ],
        path,
      );
      const loaded = loadHeadlessSessions(path);
      expect(loaded).toHaveLength(2);
      expect(loaded[0]!.id).toBe("acp:new");
      expect(loaded[1]!.id).toBe("acp:old");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("routes non-Claude live hook events and structured approvals via /hooks/:agent", async () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-hooks-multi-"));
    const events: { agent: string; payload: Json }[] = [];
    const asked: { agent?: string; question: Json }[] = [];
    const server = new HookHttpServer(
      {
        async ask(question, _signal, agentHint) {
          asked.push({ ...(agentHint ? { agent: agentHint } : {}), question });
          return { decision: "allow" };
        },
        receiveHookEvent(agent, payload) {
          events.push({ agent, payload });
          return true;
        },
      },
      { configPath: join(dir, "hook.json"), port: 0 },
    );
    try {
      const ep = await server.start();
      const base = `http://127.0.0.1:${ep.port}`;
      const headers = {
        Authorization: `Bearer ${ep.token}`,
        "Content-Type": "application/json",
      };

      const liveRes = await fetch(`${base}/hooks/dsh`, {
        method: "POST",
        headers,
        body: JSON.stringify({ event: "delta", text: "Hello from DSH", cwd: "/tmp/proj" }),
      });
      expect(liveRes.status).toBe(200);
      expect(await liveRes.json()).toEqual({ ok: true, delivered: true });
      expect(events).toHaveLength(1);
      expect(events[0]!.agent).toBe("dsh");
      expect(hookEventToUpdate(events[0]!.payload)).toMatchObject({
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: "Hello from DSH" },
      });

      const askRes = await fetch(`${base}/hooks/agy`, {
        method: "POST",
        headers,
        body: JSON.stringify({
          event: "PermissionRequest",
          tool_name: "bash",
          tool_input: { command: "ls" },
          cwd: "/tmp/proj",
        }),
      });
      expect(askRes.status).toBe(200);
      expect(await askRes.json()).toEqual({ decision: "allow", allow: true });
      expect(asked[0]!.agent).toBe("agy");
    } finally {
      await server.close();
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
