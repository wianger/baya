import { describe, expect, it } from "vitest";
import { modelOption, parsePiModels } from "../src/herdr/models.ts";

describe("models a pane's agent switches between", () => {
  it("reads Pi's catalog", () => {
    const table = [
      "provider  model                     context  max-out  thinking  images",
      "magpie    kiro/auto                 1M       64K      yes       yes",
      "openai    gpt-5                     400K     128K     yes       yes",
      "",
    ].join("\n");
    expect(parsePiModels(table)).toEqual([
      { value: "magpie/kiro/auto", name: "kiro/auto", context: 1_000_000 },
      { value: "openai/gpt-5", name: "gpt-5", context: 400_000 },
    ]);
  });

  it("offers them as the phone's model picker", () => {
    const option = modelOption([{ value: "opus", name: "Opus" }], null);
    expect(option).toMatchObject({ id: "model", category: "model", currentValue: "opus" });
  });
});

describe("how full a pane conversation's context is", () => {
  it("reads Claude's last reply and Pi's with its model", async () => {
    const { usageOf } = await import("../src/herdr/records.ts");
    expect(
      usageOf("claude", [
        {
          type: "assistant",
          message: {
            usage: {
              input_tokens: 2,
              cache_creation_input_tokens: 1000,
              cache_read_input_tokens: 9000,
              output_tokens: 500,
            },
          },
        },
      ]),
    ).toEqual({ used: 10_502, size: 200_000, model: null });
    expect(
      usageOf("pi", [
        {
          type: "message",
          message: {
            role: "assistant",
            provider: "magpie",
            model: "kiro/auto",
            usage: { input: 3001, output: 67, cacheRead: 8576, cacheWrite: 0 },
          },
        },
      ]),
    ).toEqual({ used: 11_644, size: 0, model: "magpie/kiro/auto" });
  });

  it("knows a Pi model's window from its catalog", () => {
    const [model] = parsePiModels("provider model context\nmagpie kiro/auto 1.0M 64K yes yes\n");
    expect(model?.context).toBe(1_000_000);
  });
});

describe("settings typed into a pane's TUI", () => {
  it("types each agent's own command", async () => {
    const { optionCommand, offers } = await import("../src/herdr/models.ts");
    const effort = {
      id: "effort",
      category: "thought_level",
      options: [{ value: "high", name: "High" }],
    };
    expect(optionCommand("claude-code", effort, "high")).toBe("/effort high");
    expect(optionCommand("pi", { id: "thought_level", category: "thought_level" }, "low")).toBe(
      "/thinking low",
    );
    expect(optionCommand("pi", { id: "model", category: "model" }, "a/b")).toBe("/model a/b");
    expect(offers(effort, "high")).toBe(true);
    expect(offers(effort, "max")).toBe(false);
  });
});

describe("DeepSeek's context, from its status line", () => {
  it("reads ctx N% (used/size)", async () => {
    const { screenUsage } = await import("../src/herdr/pane_session.ts");
    expect(screenUsage("  deepseek-flash · max · carve      ctx 33% (349k/1.0m)\n")).toEqual({
      used: 349_000,
      size: 1_000_000,
    });
    expect(screenUsage("no status here")).toBeNull();
  });
});

describe("a photo for a pane agent", () => {
  it("is written where it belongs, whatever type the phone names", async () => {
    const { BAYA_HOME } = await import("../src/config.ts");
    const { imageFile } = await import("../src/herdr/pane_session.ts");
    const { dirname, join } = await import("node:path");
    const { readFileSync, statSync } = await import("node:fs");
    const file = imageFile(Buffer.from("png!").toString("base64"), "image/../../escape");
    expect(dirname(file)).toBe(join(BAYA_HOME, "tmp", "images"));
    expect(file.endsWith(".png")).toBe(true);
    expect(readFileSync(file, "utf8")).toBe("png!");
    if (process.platform !== "win32") expect(statSync(file).mode & 0o777).toBe(0o600);
    expect(imageFile("", "image/jpeg").endsWith(".jpg")).toBe(true);
  });
});

describe("when a pane's conversation last changed", () => {
  it("is its record's last message, not its last write or the host's start", async () => {
    const { PaneSession } = await import("../src/herdr/pane_session.ts");
    const { mkdtempSync, writeFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const record = join(mkdtempSync(join(tmpdir(), "rec-")), "s.jsonl");
    const hourAgo = new Date(Date.now() - 3_600_000);
    // Its last message an hour ago, then bookkeeping written just now.
    writeFileSync(
      record,
      `${JSON.stringify({ type: "user", uuid: "u1", timestamp: hourAgo.toISOString(), message: { role: "user", content: "hi" } })}\n${JSON.stringify({ type: "atis-latch" })}\n`,
    );
    const pane = {
      paneId: "w1:p1",
      tabId: "w1:t1",
      workspaceId: "w1",
      agent: "claude",
      status: "idle" as const,
      cwd: "/w",
      title: "",
      workspace: "w",
      session: { kind: "path" as const, value: record },
    };
    const session = new PaneSession(pane, {} as never, () => {});
    expect(Date.parse(String(session.info()["updatedAt"]))).toBe(hourAgo.getTime());
    // Without a record, nothing is known: not "just now".
    const bare = new PaneSession(
      { ...pane, agent: "unknown", session: null },
      {} as never,
      () => {},
    );
    expect(bare.info()["updatedAt"]).toBeNull();
  });
});

describe("a prompt typed into a pane", () => {
  it("closes an @file picker before its Enter", async () => {
    const { typedPrompt } = await import("../src/herdr/pane_session.ts");
    expect(typedPrompt("look at this\n@/w/a.txt")).toBe("look at this\n@/w/a.txt ");
    expect(typedPrompt("@a.txt")).toBe("@a.txt ");
    expect(typedPrompt("@a.txt what is it")).toBe("@a.txt what is it");
    expect(typedPrompt("mail me@example.com")).toBe("mail me@example.com");
  });
});

describe("a panel Claude Code shows", () => {
  it("is known by its command, and read off the screen uncoloured", async () => {
    const { isPanelCommand, panelText } = await import("../src/herdr/pane_session.ts");
    expect(isPanelCommand("claude", "/usage")).toBe(true);
    expect(isPanelCommand("claude", " /status ")).toBe(true);
    expect(isPanelCommand("claude", "/compact")).toBe(false);
    expect(isPanelCommand("codex", "/usage")).toBe(false);
    const esc = String.fromCharCode(27);
    expect(panelText(`\n\n${esc}[1mUsage${esc}[0m   \n  5h: 34%\n\n`)).toBe("Usage\n  5h: 34%");
    expect(panelText(" ▝▝ ~/baya\n\n▔▔▔▔▔▔▔▔▔▔▔▔\n  Usage\n  28% used\n")).toBe(
      "  Usage\n  28% used",
    );
  });
});

describe("PaneSession.rename", () => {
  it("persists a custom title and notifies attached phones", async () => {
    const { PaneSession } = await import("../src/herdr/pane_session.ts");
    const { setTitleForSession } = await import("../src/herdr/aliases.ts");
    const sent: unknown[] = [];
    const changes: string[] = [];
    const fakeApp = {
      available: async () => true,
      agents: async () => [],
      prompt: async () => {},
      sendText: async () => {},
      sendKeys: async () => {},
      screen: async () => "",
      size: async () => null,
      terminal: async () => null,
      start: async () => null,
      close: async () => {},
    } as unknown as import("../src/herdr/app.ts").PaneHost;
    const pane = {
      paneId: "rename-test:1",
      tabId: "t1",
      workspaceId: "w1",
      agent: "claude",
      cwd: "/tmp/proj",
      title: "Original",
      status: "idle" as const,
      workspace: "main",
      session: null,
    };
    const session = new PaneSession(pane, fakeApp, (s) => changes.push(s.title));
    const fakePhone: import("../src/acp/phone_link.ts").PhoneLink = {
      key: "phone-1",
      notify: (_method: string, params: unknown) => {
        sent.push(params);
      },
      ask: () => ({ id: 1, result: Promise.resolve({}) }),
    };
    try {
      await session.attach(fakePhone, false);
      session.rename("My Custom Title");
      expect(session.title).toBe("My Custom Title");
      expect(session.record.titleSource).toBe("user");
      expect(changes.at(-1)).toBe("My Custom Title");
      expect(
        sent.some(
          (p) =>
            typeof p === "object" &&
            p !== null &&
            (p as { update?: { sessionUpdate?: string; title?: string } }).update?.sessionUpdate ===
              "session_info_update" &&
            (p as { update?: { title?: string } }).update?.title === "My Custom Title",
        ),
      ).toBe(true);
      // A fresh PaneSession for the same id reloads the persisted title.
      const reloaded = new PaneSession(pane, fakeApp, () => {});
      expect(reloaded.title).toBe("My Custom Title");
      reloaded.destroy();
    } finally {
      session.destroy();
      setTitleForSession(session.id, null);
    }
  });
});
