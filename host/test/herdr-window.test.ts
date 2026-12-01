import { appendFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import type { Json } from "../src/acp/jsonrpc.ts";
import type { PaneHost } from "../src/herdr/app.ts";
import type { HerdrCore } from "../src/herdr/core.ts";
import { PaneSession } from "../src/herdr/pane_session.ts";
import { userMessageUpdates } from "../src/herdr/record_parsers.ts";
import { HerdrWindow } from "../src/herdr/window.ts";

/** herdr-core, as far as the window backend uses it. */
function fakeCore(terminals: Json[]) {
  const calls: { method: string; params: Json }[] = [];
  const core = {
    available: async () => true,
    call: async (method: string, params: Json = {}) => {
      calls.push({ method, params });
      if (method === "terminal.list") return { terminals };
      if (method === "terminal.run") return { address: "t9" };
      if (method === "terminal.read") return { text: "line one\nline two" };
      return {};
    },
  };
  return { core: core as unknown as HerdrCore, calls };
}

describe("HerdrWindow", () => {
  it("discovers a named workspace without any running Agent", async () => {
    const { core, calls } = fakeCore([]);
    const window = new HerdrWindow(core, async () => [
      { id: "space-inkflow", name: "inkflow", folder: "/code/inkflow" },
    ]);
    expect(await window.list()).toEqual({ agents: [], workspaces: ["inkflow"] });
    await window.start("pi", "/code/inkflow", [], "inkflow");
    expect(calls.find((call) => call.method === "terminal.run")?.params).toMatchObject({
      labels: { "herdr.space": "space-inkflow" },
    });
  });

  it("merges a live Codex reply with its record and replays it in history order", async () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-codex-display-"));
    const record = join(dir, "rollout.jsonl");
    const line = (id: string, role: string, text: string) =>
      `${JSON.stringify({ type: "response_item", payload: { id, type: "message", role, content: [{ text }] } })}\n`;
    const { core } = fakeCore([]);
    const session = new PaneSession(
      {
        paneId: "t3",
        tabId: "tab",
        workspaceId: "ws",
        agent: "codex",
        cwd: dir,
        title: "Codex",
        workspace: "demo",
        status: "idle",
        session: { kind: "path", value: record },
      },
      new HerdrWindow(core),
      () => {},
      0,
      { codex: null },
    );
    const received: string[] = [];
    const phone = {
      key: "phone",
      ask: () => ({ id: 1, result: Promise.resolve({}) }),
      notify: (_method: string, params: Json) => {
        const update = params["update"] as Json;
        if (
          ["agent_message_chunk", "user_message_chunk"].includes(String(update["sessionUpdate"]))
        ) {
          received.push(String((update["content"] as Json)["text"]));
        }
      },
    };
    const live = session as unknown as {
      mergeCodexLiveText: (update: Json) => Json | null;
      read: () => void;
    };
    const delta = (text: string) => ({
      sessionUpdate: "agent_message_chunk",
      messageId: "live",
      content: { type: "text", text },
    });
    try {
      writeFileSync(record, line("old", "assistant", "Old answer"));
      await session.attach(phone, true);
      expect(received).toEqual(["Old answer"]);
      received.length = 0;
      expect(live.mergeCodexLiveText(delta("New answer"))).toEqual(delta("New answer"));
      appendFileSync(
        record,
        line("u", "user", "Follow up") + line("live", "assistant", "New answer"),
      );
      live.read();
      expect(received).toEqual(["Follow up"]);
      received.length = 0;
      appendFileSync(record, line("third", "assistant", "Third answer"));
      await session.attach(phone, true);
      expect(received).toEqual(["Old answer", "Follow up", "New answer", "Third answer"]);
    } finally {
      session.destroy();
      rmSync(dir, { recursive: true, force: true });
    }
  });
  it("names a renamed session's terminal for the phone, and clears it", async () => {
    const { core, calls } = fakeCore([]);
    const window = new HerdrWindow(core);
    await window.rename("t3", "  修复登录  ");
    await window.rename("t3", "");
    expect(calls.filter((c) => c.method === "terminal.label").map((c) => c.params)).toEqual([
      { terminal: "t3", labels: { "baya.title": "修复登录" } },
      { terminal: "t3", labels: { "baya.title": "" } },
    ]);
  });

  it("lists the agents in the window's spaces, not other terminals", async () => {
    const { core } = fakeCore([
      {
        address: "t3",
        state: "live",
        cwd: "C:\\code\\carve",
        title: "Claude Code",
        labels: { "herdr.space": "sp1", "baya.agent": "claude", "baya.agent_session": "abc" },
        status: { app: "claude", state: "blocked" },
      },
      // A shell in the window: not an agent.
      { address: "t4", state: "live", cwd: "C:\\", labels: { "herdr.space": "sp1" } },
      // An agent no window shows.
      {
        address: "t5",
        state: "live",
        cwd: "C:\\",
        labels: {},
        status: { app: "pi", state: "idle" },
      },
    ]);
    const agents = await new HerdrWindow(core).agents();
    expect(agents).toHaveLength(1);
    expect(agents[0]).toMatchObject({
      paneId: "t3",
      agent: "claude",
      status: "blocked",
      workspaceId: "sp1",
      workspace: "carve",
      session: { kind: "id", value: "abc" },
    });
  });

  it("starts a new conversation under an id of its own, in the folder's space", async () => {
    const { core, calls } = fakeCore([]);
    const address = await new HerdrWindow(core).start("claude", "C:\\code\\carve");
    expect(address).toBe("t9");
    const run = calls.find((c) => c.method === "terminal.run")!.params;
    const labels = run["labels"] as Record<string, string>;
    expect(labels["herdr.space"]).toMatch(/^baya-[0-9a-f]{12}$/u);
    expect(run["line"]).toBe(`claude --session-id ${labels["baya.agent_session"]}`);
    expect(run["cwd"]).toBe("C:\\code\\carve");
  });

  it("resumes a conversation under its own id", async () => {
    const { core, calls } = fakeCore([]);
    await new HerdrWindow(core).start("claude", "/w", ["--resume", "s-1"]);
    const run = calls.find((c) => c.method === "terminal.run")!.params;
    expect(run["line"]).toBe("claude --resume s-1");
    expect((run["labels"] as Record<string, string>)["baya.agent_session"]).toBe("s-1");
  });

  it("types an answer key by key", async () => {
    const { core, calls } = fakeCore([]);
    await new HerdrWindow(core).sendText("t3", "1 a");
    expect(calls.at(-1)).toEqual({
      method: "terminal.keys",
      params: { terminal: "t3", keys: ["1", "space", "a"] },
    });
  });

  it("gives the phone the live terminal behind a pane to stream", async () => {
    const { core } = fakeCore([
      { address: "t3", state: "live", labels: { "herdr.space": "s1" } },
      { address: "t4", state: "exited", labels: {} },
    ]);
    const window = new HerdrWindow(core);
    expect((await window.terminal("t3"))?.["address"]).toBe("t3");
    expect(await window.terminal("t4")).toBeNull();
  });

  it("puts a workspace's sessions in one space, whatever their folders", async () => {
    const { core, calls } = fakeCore([]);
    const window = new HerdrWindow(core);
    await window.start("pi", "C:\\code\\a", [], "Shop");
    await window.start("pi", "C:\\code\\b", [], "Shop");
    const spaces = calls
      .filter((c) => c.method === "terminal.run")
      .map((c) => (c.params["labels"] as Record<string, string>)["herdr.space"]);
    expect(spaces[0]).toMatch(/^baya-ws-[0-9a-f]{12}$/u);
    expect(spaces[1]).toBe(spaces[0]);
  });

  it("extracts local Baya uploaded image paths into inline image chunks", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-img-test-"));
    try {
      const imgDir = join(dir, ".baya", "tmp", "images");
      mkdirSync(imgDir, { recursive: true });
      const imgPath = join(imgDir, "sample.png");
      const pngBytes = Buffer.from(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
        "base64",
      );
      writeFileSync(imgPath, pngBytes);
      const updates = userMessageUpdates(`Check this screenshot\n${imgPath}`, "u-1");
      expect(updates).toEqual([
        {
          sessionUpdate: "user_message_chunk",
          messageId: "u-1",
          content: { type: "text", text: "Check this screenshot" },
        },
        {
          sessionUpdate: "user_message_chunk",
          messageId: "u-1",
          content: {
            type: "image",
            data: pngBytes.toString("base64"),
            mimeType: "image/png",
          },
          _meta: { baya: { attachmentPath: imgPath } },
        },
      ]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("propagates PaneSession.rename to the underlying PaneHost", () => {
    const renamed: Array<{ paneId: string; title: string; tabId: string | undefined }> = [];
    const fakeHost: PaneHost = {
      available: async () => true,
      size: async () => null,
      agents: async () => [],
      prompt: async () => ({}),
      sendKeys: async () => ({}),
      sendText: async () => ({}),
      screen: async () => ({ text: "", rows: 0 }),
      terminal: async () => null,
      start: async () => "t1",
      prepare: async () => {},
      close: async () => {},
      rename: async (paneId, title, tabId) => {
        renamed.push({ paneId, title, tabId });
      },
    };
    const session = new PaneSession(
      {
        paneId: "w1:p2",
        tabId: "w1:t2",
        workspaceId: "w1",
        agent: "claude",
        status: "idle",
        cwd: "/tmp/project",
        title: "Claude Code",
        workspace: "project",
        session: null,
        turn: 0,
      },
      fakeHost,
      () => {},
      0,
      { codex: null },
    );
    session.rename("API Refactor");
    expect(session.title).toBe("API Refactor");
    expect(renamed).toEqual([{ paneId: "w1:p2", title: "API Refactor", tabId: "w1:t2" }]);
  });
});
