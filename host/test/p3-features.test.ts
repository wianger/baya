import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { describe, expect, it, vi } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import { agyUsage } from "../src/herdr/agy.ts";
import type { PaneHost } from "../src/herdr/app.ts";
import type { HerdrCore } from "../src/herdr/core.ts";
import { PaneSession } from "../src/herdr/pane_session.ts";
import { HerdrWindow } from "../src/herdr/window.ts";
import { collectObservability, estimateTokenCostUsd } from "../src/runtime/observability.ts";
import {
  generateKeyPair,
  Initiator,
  MessageReader,
  Responder,
  sealData,
  sealMessage,
} from "../src/transport/noise.ts";
import { discoverAgentTools } from "../src/workspace/agent_tools.ts";

describe("P3 Host features", () => {
  it("HerdrWindow discovers Herdr App terminals that only carry labels.where or foreground agent", async () => {
    const fakeCore = {
      available: async () => true,
      call: async (method: string) => {
        if (method === "terminal.list") {
          return {
            terminals: [
              {
                address: "t2p",
                state: "live",
                cwd: "/tmp/baya",
                title: "Claude Code",
                labels: { "herdr.seen": "0", where: "baya / tab 5" },
                status: { app: "claude-code", state: "idle" },
                foreground: { name: "claude", argv: ["claude"], cwd: "/tmp/baya" },
              },
              {
                address: "t2n",
                state: "live",
                cwd: "/tmp/baya",
                title: "DeepSeek",
                labels: { where: "baya / tab 4" },
                status: null,
                foreground: { name: "dsh-tui", argv: ["node", "/bin/dst"], cwd: "/tmp/baya" },
              },
              {
                address: "t2b",
                state: "live",
                cwd: "/tmp/baya",
                title: "~/baya",
                labels: { where: "baya / tab 3" },
                status: null,
                foreground: { name: "fish", argv: ["/usr/bin/fish"], cwd: "/tmp/baya" },
              },
            ],
          };
        }
        return {};
      },
    } as unknown as HerdrCore;

    const win = new HerdrWindow(fakeCore);
    const agents = await win.agents();
    expect(agents).toHaveLength(2);
    expect(agents[0]!.paneId).toBe("t2p");
    expect(agents[0]!.agent).toBe("claude-code");
    expect(agents[0]!.workspace).toBe("baya");
    expect(agents[0]!.tabId).toBe("tab 5");
    expect(agents[1]!.paneId).toBe("t2n");
    expect(agents[1]!.agent).toBe("dsh-tui");
    expect(agents[1]!.workspace).toBe("baya");
  });

  it("Noise compressed framing roundtrips both large JSON messages and DataFrames", () => {
    const prologue = Buffer.from("baya/1");
    const serverKey = generateKeyPair();
    const clientKey = generateKeyPair();
    const init = new Initiator({
      prologue,
      staticKey: clientKey,
      remoteStatic: serverKey.publicKey,
    });
    const resp = new Responder({ prologue, staticKey: serverKey });

    const hello = init.writeMessage(Buffer.from('{"compress":"deflate"}'));
    resp.readMessage(hello);
    const { message: reply, session: serverSession } = resp.writeMessage(
      Buffer.from('{"compress":"deflate"}'),
    );
    const { session: clientSession } = init.readMessage(reply);

    const reader = new MessageReader();
    const bigJson = Buffer.from(
      JSON.stringify({
        updates: Array.from({ length: 300 }, (_, i) => ({ i, text: "hello world ".repeat(20) })),
      }),
    );
    const frames = sealMessage(serverSession.send, bigJson, { compress: true });
    expect(frames.length).toBe(1); // Highly compressible JSON fits into a single frame!
    const wireBytes = frames.reduce((acc, f) => acc + f.length, 0);
    expect(wireBytes).toBeLessThan(bigJson.length / 4);

    let decoded: Buffer | null = null;
    for (const f of frames) {
      const out = reader.read(clientSession.receive, f);
      if (Buffer.isBuffer(out)) decoded = out;
    }
    expect(decoded?.equals(bigJson)).toBe(true);

    const termBurst = Buffer.from("\x1b[32mPASS\x1b[0m test/example.test.ts\n".repeat(400));
    const dataFrame = sealData(serverSession.send, 7, 1024, termBurst, { compress: true });
    expect(dataFrame.length).toBeLessThan(termBurst.length / 5);
    const decodedData = reader.read(clientSession.receive, dataFrame);
    expect(decodedData).not.toBeNull();
    expect(Buffer.isBuffer(decodedData)).toBe(false);
    if (decodedData && !Buffer.isBuffer(decodedData)) {
      expect(decodedData.stream).toBe(7);
      expect(decodedData.offset).toBe(1024);
      expect(decodedData.bytes.equals(termBurst)).toBe(true);
    }
  });

  it("discoverAgentTools finds custom commands, skills, and MCP servers without leaking env", () => {
    const root = mkdtempSync(join(tmpdir(), "baya-tools-"));
    const home = join(root, "home");
    const cwd = join(root, "repo");
    try {
      mkdirSync(join(cwd, ".claude", "commands"), { recursive: true });
      writeFileSync(join(cwd, ".claude", "commands", "deploy.md"), "# Deploy app to staging\n");
      mkdirSync(join(home, ".agents", "skills", "perf-audit"), { recursive: true });
      writeFileSync(
        join(home, ".agents", "skills", "perf-audit", "SKILL.md"),
        "---\nname: perf-audit\ndescription: Audit latency and flamegraphs\n---\n",
      );
      writeFileSync(
        join(cwd, ".mcp.json"),
        JSON.stringify({
          mcpServers: {
            github: {
              command: "/usr/local/bin/mcp-github",
              env: { GITHUB_TOKEN: "ghp_super_secret" },
            },
            docs: { url: "https://mcp.example.com/sse?token=secret123" },
          },
        }),
      );
      mkdirSync(join(home, ".codex"), { recursive: true });
      writeFileSync(
        join(home, ".codex", "config.toml"),
        '[mcp_servers.sqlite]\ncommand = "/usr/bin/mcp-sqlite"\n',
      );

      const tools = discoverAgentTools(cwd, home);
      expect(tools.commands.some((c) => c.name === "deploy")).toBe(true);
      expect(tools.skills.some((s) => s.name === "perf-audit")).toBe(true);
      expect(tools.mcpServers.map((m) => m.name).sort()).toEqual(["docs", "github", "sqlite"]);
      const serialized = JSON.stringify(tools);
      expect(serialized).not.toContain("ghp_super_secret");
      expect(serialized).not.toContain("secret123");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("reconnects to the original prompt receipt and rejects a different pane epoch", async () => {
    const promptSpy = vi.fn().mockResolvedValue({});
    const fakeHost: PaneHost = {
      available: async () => true,
      size: async () => ({ cols: 120, rows: 40 }),
      agents: async () => [],
      prompt: promptSpy,
      sendKeys: async () => ({}),
      sendText: async () => ({}),
      screen: async () => ({ text: "", rows: 40 }),
      terminal: async () => null,
      start: async () => "t1",
      prepare: async () => {},
      close: async () => {},
    };
    const pane = {
      paneId: "t99",
      tabId: "tab1",
      workspaceId: "ws1",
      agent: "claude",
      status: "idle" as const,
      cwd: tmpdir(),
      title: "Dedup test",
      workspace: "demo",
      session: null,
    };
    const sess = new PaneSession(pane, fakeHost, () => {}, 0, { codex: null });
    const phone = {
      key: "phone-test",
      notify: () => {},
      ask: () => ({ id: 1, result: Promise.resolve({}) }),
    };
    const setup = await sess.attach(phone, false);
    const promptEpoch = (setup["_meta"] as { baya: { promptEpoch: string } }).baya.promptEpoch;
    const params = {
      prompt: [{ type: "text", text: "run tests" }],
      _meta: { baya: { messageId: "msg-outbox-123", promptEpoch } },
    };
    const first = sess.prompt(phone, params);
    sess.detach(phone);
    const second = sess.prompt({ ...phone }, params);
    await expect(
      sess.prompt(phone, {
        ...params,
        _meta: { baya: { ...params._meta.baya, promptEpoch: "another-pane" } },
      }),
    ).rejects.toMatchObject({ data: { reason: "prompt_epoch_changed" } });
    expect(promptSpy).toHaveBeenCalledTimes(1);
    sess.update({ ...pane, status: "working" });
    sess.update({ ...pane, status: "done" });
    await expect(Promise.all([first, second])).resolves.toEqual([
      { stopReason: "end_turn" },
      { stopReason: "end_turn" },
    ]);
    sess.destroy();
  });

  it("collectObservability reports host metrics, transport stats, and token cost estimates", () => {
    const fakeHub = { list: () => [] } as unknown as SessionHub;
    const snap = collectObservability(fakeHub);
    expect(snap.host.cpuCount).toBeGreaterThanOrEqual(1);
    expect(snap.host.memoryTotalBytes).toBeGreaterThan(0);
    expect(snap.usage.activeSessions).toBe(0);
    expect(estimateTokenCostUsd(100_000, "claude", "claude-sonnet-4")).toBeGreaterThan(0);
    expect(estimateTokenCostUsd(100_000, "deepseek", "deepseek-chat")).toBeLessThan(
      estimateTokenCostUsd(100_000, "claude", "claude-opus-4"),
    );
  });

  it("agyUsage extracts context tokens and window size from gen_metadata protobuf", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-agy-usage-"));
    const dbPath = join(dir, "session.db");
    try {
      const encVarint = (n: number): number[] => {
        const out: number[] = [];
        let v = n;
        while (v >= 0x80) {
          out.push((v & 0x7f) | 0x80);
          v = Math.floor(v / 128);
        }
        out.push(v);
        return out;
      };
      const fieldVarint = (num: number, val: number) => [...encVarint(num * 8), ...encVarint(val)];
      const fieldBytes = (num: number, payload: number[]) => [
        ...encVarint(num * 8 + 2),
        ...encVarint(payload.length),
        ...payload,
      ];
      // Build 1.9.10.{1: 293199, 4: 512000}
      const f10 = [...fieldVarint(1, 293199), ...fieldVarint(4, 512000)];
      const f9 = fieldBytes(10, f10);
      const f1 = fieldBytes(9, f9);
      const blob = new Uint8Array(fieldBytes(1, f1));

      const db = new DatabaseSync(dbPath);
      db.exec("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER)");
      db.prepare("INSERT INTO gen_metadata (idx, data, size) VALUES (1, ?, 0)").run(blob);
      db.close();

      expect(agyUsage(dbPath)).toEqual({ used: 293199, size: 512000, model: null });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
