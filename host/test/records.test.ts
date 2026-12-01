import { appendFileSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { zstdCompressSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import {
  agentFamily,
  claudeFolder,
  forgetRecord,
  readRecord,
  recordLines,
} from "../src/herdr/records.ts";

function record(lines: object[]): string {
  const path = join(mkdtempSync(join(tmpdir(), "baya-records-")), "r.jsonl");
  writeFileSync(path, `${lines.map((l) => JSON.stringify(l)).join("\n")}\n`);
  return path;
}

const kinds = (updates: Record<string, unknown>[]) => updates.map((u) => u["sessionUpdate"]);

describe("an agent's own record, read as the chat", () => {
  it.each(["jsonl", "zstd"])("preserves split UTF-8 bytes in %s records", (ext) => {
    const dir = mkdtempSync(join(tmpdir(), "baya-utf8-"));
    const path = join(dir, `record.${ext}`);
    const encode = ext === "zstd" ? zstdCompressSync : (bytes: Buffer) => bytes;
    try {
      writeFileSync(path, encode(Buffer.from('{"text":"')));
      const data = Buffer.from('中文🙂"}\n');
      for (const byte of data) {
        expect(recordLines(path)).toEqual([]);
        appendFileSync(path, encode(Buffer.from([byte])));
      }
      expect(recordLines(path)).toEqual([{ text: "中文🙂" }]);
    } finally {
      forgetRecord(path);
      rmSync(dir, { recursive: true, force: true });
    }
  });
  it("Claude Code: the live branch, its title, tools with their results", () => {
    const path = record([
      { type: "ai-title", aiTitle: "Fix the login" },
      { type: "user", uuid: "u1", parentUuid: null, message: { role: "user", content: "fix it" } },
      { type: "attachment", uuid: "a1", parentUuid: "u1" },
      {
        type: "assistant",
        uuid: "m1",
        parentUuid: "a1",
        message: {
          id: "msg1",
          role: "assistant",
          content: [
            { type: "text", text: "Looking." },
            { type: "tool_use", id: "t1", name: "Bash", input: { command: "ls src" } },
          ],
        },
      },
      {
        type: "user",
        uuid: "r1",
        parentUuid: "m1",
        message: {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "t1", content: "a.ts" }],
        },
      },
      // A rewound branch: not on the live path.
      { type: "user", uuid: "x1", parentUuid: "u1", message: { role: "user", content: "old try" } },
      { type: "user", uuid: "u2", parentUuid: "r1", message: { role: "user", content: "thanks" } },
    ]);
    const { updates, title } = readRecord("claude-code", path);
    expect(title).toBe("Fix the login");
    expect(kinds(updates)).toEqual([
      "user_message_chunk",
      "agent_message_chunk",
      "tool_call",
      "tool_call_update",
      "user_message_chunk",
    ]);
    expect(updates[2]).toMatchObject({ toolCallId: "t1", kind: "execute", title: "ls src" });
    expect(updates[3]).toMatchObject({ toolCallId: "t1", status: "completed" });
  });

  it("Pi: messages, thinking and tool results", () => {
    const path = record([
      { type: "session", id: "s1", cwd: "/w" },
      {
        type: "message",
        id: "1",
        parentId: null,
        message: { role: "user", content: [{ type: "text", text: "hi" }] },
      },
      {
        type: "message",
        id: "2",
        parentId: "1",
        message: {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "greet" },
            { type: "toolCall", id: "c1", name: "read", arguments: { path: "/w/a" } },
          ],
        },
      },
      {
        type: "message",
        id: "3",
        parentId: "2",
        message: {
          role: "toolResult",
          toolCallId: "c1",
          content: [{ type: "text", text: "data" }],
        },
      },
    ]);
    const { updates } = readRecord("pi", path);
    expect(kinds(updates)).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "tool_call",
      "tool_call_update",
    ]);
    expect(updates[2]).toMatchObject({ kind: "read", locations: [{ path: "/w/a" }] });
  });

  it("Codex: messages and calls, not its setup", () => {
    const path = record([
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "developer",
          content: [{ type: "input_text", text: "rules" }],
        },
      },
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: "<environment_context>x" }],
        },
      },
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: "run tests" }],
        },
      },
      {
        type: "response_item",
        payload: {
          type: "function_call",
          name: "shell",
          call_id: "k",
          arguments: '{"command":"npm test"}',
        },
      },
      {
        type: "response_item",
        payload: { type: "function_call_output", call_id: "k", output: "ok" },
      },
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "assistant",
          content: [{ type: "output_text", text: "Done." }],
        },
      },
    ]);
    const { updates } = readRecord("codex", path);
    expect(kinds(updates)).toEqual([
      "user_message_chunk",
      "tool_call",
      "tool_call_update",
      "agent_message_chunk",
    ]);
  });

  it("names the agents and their folders", () => {
    expect(agentFamily("claude-code")).toBe("claude");
    expect(agentFamily("pi")).toBe("pi");
    expect(agentFamily("dsh-tui")).toBe("dsh");
    expect(agentFamily("deepseek")).toBe("dsh");
    expect(agentFamily("gemini")).toBeNull();
    expect(claudeFolder("/home/me/my.app")).toBe("-home-me-my-app");
  });
});

describe("reading a record as it grows", () => {
  it("takes in only what was appended, and cuts huge tool output", async () => {
    const { mkdtempSync, writeFileSync, appendFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { recordLines } = await import("../src/herdr/records.ts");
    const path = join(mkdtempSync(join(tmpdir(), "rec-")), "r.jsonl");
    writeFileSync(path, `${JSON.stringify({ type: "user", n: 1 })}\n{"type":"assi`);
    expect(recordLines(path)).toHaveLength(1);
    const big = "x".repeat(50_000);
    appendFileSync(
      path,
      `stant","n":2}\n${JSON.stringify({
        type: "user",
        message: { content: [{ type: "tool_result", content: big }] },
      })}\n`,
    );
    const lines = recordLines(path);
    expect(lines.map((l) => l["type"])).toEqual(["user", "assistant", "user"]);
    const result = (
      (lines[2]!["message"] as Record<string, unknown>)["content"] as Record<string, unknown>[]
    )[0]!;
    expect(String(result["content"]).length).toBeLessThan(21_000);
  });
});

describe("DeepSeek's record", () => {
  it("reads zstd frames as they are appended, as the chat", async () => {
    const { mkdtempSync, writeFileSync, appendFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { zstdCompressSync } = await import("node:zlib");
    const { readRecord } = await import("../src/herdr/records.ts");
    const path = join(mkdtempSync(join(tmpdir(), "dsh-")), "session.v4.jsonl.zstd");
    const frame = (value: unknown) => zstdCompressSync(Buffer.from(`${JSON.stringify(value)}\n`));
    writeFileSync(
      path,
      Buffer.concat([
        frame({ type: "session/title", data: { title: "Fix the build" } }),
        frame({
          type: "user/message",
          data: { id: "u1", content: [{ type: "text", text: "fix it" }] },
        }),
        frame({
          type: "user/message",
          data: {
            id: "x",
            content: [{ type: "text", text: "policy changed" }],
            source: { kind: "user-approval" },
          },
        }),
      ]),
    );
    const first = readRecord("dsh-tui", path);
    expect(first.title).toBe("Fix the build");
    expect(first.updates.map((u) => u["sessionUpdate"])).toEqual(["user_message_chunk"]);
    appendFileSync(
      path,
      frame({
        type: "assistant/message",
        data: {
          turn: 1,
          step: 1,
          message: {
            content: [
              { type: "text", text: "Done." },
              { type: "tool-call", id: "c1", name: "bash", arguments: '{"command":"make"}' },
            ],
          },
        },
      }),
    );
    expect(readRecord("dsh-tui", path).updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_message_chunk",
      "tool_call",
    ]);
  });
});

describe("Claude Code's own queue", () => {
  it("holds what was sent while it worked until it takes it in", async () => {
    const { claudeQueue } = await import("../src/herdr/records.ts");
    expect(
      claudeQueue([
        { type: "queue-operation", operation: "enqueue", content: "a" },
        { type: "queue-operation", operation: "enqueue", content: "b" },
        { type: "queue-operation", operation: "remove", content: "a", reason: "absorbed_mid_turn" },
      ]),
    ).toEqual(["b"]);
    // `dequeue` takes the oldest; the harness's own notes aren't the person's.
    expect(
      claudeQueue([
        { type: "queue-operation", operation: "enqueue", content: "first" },
        { type: "queue-operation", operation: "enqueue", content: "<task-notification>x" },
        { type: "queue-operation", operation: "enqueue", content: "second" },
        { type: "queue-operation", operation: "dequeue" },
      ]),
    ).toEqual(["second"]);
  });
});

describe("what Claude Code's record says, as the phone shows it", () => {
  it("shows the person's words, not the harness's", async () => {
    const { mkdtempSync, writeFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { readRecord } = await import("../src/herdr/records.ts");
    let parent: string | null = null;
    let n = 0;
    const line = (fields: Record<string, unknown>) => {
      const uuid = `u${n++}`;
      const out = { parentUuid: parent, uuid, isSidechain: false, ...fields };
      parent = uuid;
      return JSON.stringify(out);
    };
    const user = (content: unknown, extra: Record<string, unknown> = {}) =>
      line({ type: "user", message: { role: "user", content }, ...extra });
    const path = join(mkdtempSync(join(tmpdir(), "claude-")), "s.jsonl");
    writeFileSync(
      path,
      [
        user("This session is being continued from a previous conversation.", {
          isCompactSummary: true,
        }),
        user("<command-name>/deep-research</command-name><command-args>EU AI Act</command-args>", {
          rowSource: "local",
        }),
        user("Commands are in the form `/command [args]`", { rowSource: "local" }),
        user("<bash-input>ls</bash-input>"),
        user("<bash-stdout>a.txt</bash-stdout>"),
        user('\n\n<pasted_content id="x">\nmy paste\n</pasted_content id="x">'),
        user("<task-notification>done</task-notification>"),
        line({
          type: "assistant",
          message: { id: "m1", role: "assistant", content: [{ type: "text", text: "ok" }] },
        }),
      ].join("\n"),
    );
    const updates = readRecord("claude", path).updates;
    expect(updates[0]).toMatchObject({ sessionUpdate: "compaction_update", status: "completed" });
    const said = updates
      .filter((u) => u["sessionUpdate"] === "user_message_chunk")
      .map((u) => (u["content"] as Record<string, unknown>)["text"]);
    expect(said).toEqual(["/deep-research EU AI Act", "! ls", "my paste"]);
  });

  it("reads dsh's context from its request/context and assistant usage", async () => {
    const { usageOf } = await import("../src/herdr/records.ts");
    expect(
      usageOf("dsh-tui", [
        { type: "request/context", data: { contextWindow: 1_048_576 } },
        {
          type: "assistant/message",
          data: {
            message: { role: "assistant", content: [] },
            source: { kind: "model", provider: "deepseek-account", model: "deepseek-flash" },
            usage: {
              inputTokens: 1865,
              outputTokens: 356,
              cacheReadTokens: 7168,
              cacheWriteTokens: 0,
              totalTokens: 9389,
            },
          },
        },
      ]),
    ).toEqual({
      used: 9389,
      size: 1_048_576,
      model: "deepseek-account/deepseek-flash",
    });
  });

  it("reads Codex's context from its token counts", async () => {
    const { usageOf } = await import("../src/herdr/records.ts");
    expect(
      usageOf("codex", [
        {
          type: "event_msg",
          payload: {
            type: "token_count",
            info: {
              last_token_usage: { input_tokens: 1000, output_tokens: 50 },
              model_context_window: 400_000,
            },
          },
        },
      ]),
    ).toEqual({ used: 1050, size: 400_000, model: null });
  });
});

describe("a long prompt Claude Code took as a paste", () => {
  it("is the person's words in its queue and when taken mid-turn", async () => {
    const { claudeQueue } = await import("../src/herdr/records.ts");
    const pasted = '<pasted_content id="df01">\nline one\nline two\n</pasted_content id="df01">';
    expect(
      claudeQueue([
        { type: "queue-operation", operation: "enqueue", content: pasted },
        {
          type: "queue-operation",
          operation: "enqueue",
          content: "<task-notification>x</task-notification>",
        },
      ]),
    ).toEqual(["line one\nline two"]);
    const { mkdtempSync, writeFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { readRecord } = await import("../src/herdr/records.ts");
    const path = join(mkdtempSync(join(tmpdir(), "claude-")), "s.jsonl");
    writeFileSync(
      path,
      `${[
        JSON.stringify({
          type: "attachment",
          uuid: "a1",
          parentUuid: null,
          attachment: { type: "queued_command", prompt: pasted },
        }),
        JSON.stringify({
          type: "assistant",
          uuid: "a2",
          parentUuid: "a1",
          message: { id: "m1", role: "assistant", content: [{ type: "text", text: "ok" }] },
        }),
        JSON.stringify({
          type: "attachment",
          uuid: "a2b",
          parentUuid: "a2",
          attachment: {
            type: "queued_command",
            prompt: [
              { type: "text", text: "[Image #26]buttons between messages" },
              { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "AAAA" } },
            ],
          },
        }),
        JSON.stringify({
          type: "user",
          uuid: "a3",
          parentUuid: "a2b",
          message: {
            role: "user",
            content: [
              { type: "text", text: "[Image #24]look at this" },
              { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "AAAA" } },
            ],
          },
        }),
      ].join("\n")}\n`,
    );
    const said = readRecord("claude", path)
      .updates.filter((u) => u["sessionUpdate"] === "user_message_chunk")
      .map((u) => (u["content"] as Record<string, unknown>)["text"]);
    expect(said).toEqual(["line one\nline two", "buttons between messages", "look at this"]);
  });
});

describe("a conversation's id, from its record's path", () => {
  it("is each agent's own naming", async () => {
    const { idOf } = await import("../src/herdr/records.ts");
    expect(idOf("dsh-tui", "/h/.dsh/sessions/--w--/759e3c3e-07e3/session.v4.jsonl.zstd")).toBe(
      "759e3c3e-07e3",
    );
    expect(idOf("claude", "/h/.claude/projects/-w/768ce15e.jsonl")).toBe("768ce15e");
    expect(idOf("agy", "/h/.gemini/antigravity-cli/conversations/4760e6ef.db")).toBe("4760e6ef");
  });
});

describe("Claude /compact history preservation and postTokens usage", () => {
  it("bridges unpersisted logicalParentUuid, keeps compaction card, and updates usage to postTokens", async () => {
    const { mkdtempSync, writeFileSync } = await import("node:fs");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const { readRecord } = await import("../src/herdr/records.ts");
    const path = join(mkdtempSync(join(tmpdir(), "claude-compact-")), "s.jsonl");
    writeFileSync(
      path,
      `${[
        JSON.stringify({
          type: "user",
          uuid: "u1",
          parentUuid: null,
          message: { role: "user", content: "first question" },
        }),
        JSON.stringify({
          type: "assistant",
          uuid: "a1",
          parentUuid: "u1",
          message: {
            id: "m1",
            role: "assistant",
            content: [{ type: "text", text: "first answer" }],
            usage: { input_tokens: 189816, output_tokens: 0 },
          },
        }),
        JSON.stringify({
          type: "system",
          subtype: "turn_duration",
          uuid: "td1",
          parentUuid: "a1",
        }),
        JSON.stringify({
          type: "system",
          subtype: "compact_boundary",
          uuid: "cb1",
          parentUuid: null,
          logicalParentUuid: "missing-ephemeral-uuid",
          compactMetadata: {
            trigger: "manual",
            preTokens: 189816,
            postTokens: 14603,
            preservedSegment: { headUuid: "a1", tailUuid: "td1" },
          },
        }),
        JSON.stringify({
          type: "user",
          uuid: "sum1",
          parentUuid: "cb1",
          rowSource: "local",
          isCompactSummary: true,
          message: { role: "user", content: "Summary of previous conversation." },
        }),
        JSON.stringify({
          type: "user",
          uuid: "cmd1",
          parentUuid: "sum1",
          rowSource: "local",
          message: {
            role: "user",
            content:
              "<command-name>/compact</command-name><command-message>compact</command-message>",
          },
        }),
      ].join("\n")}\n`,
    );
    const result = readRecord("claude", path);
    expect(result.usage).toEqual({ used: 14603, size: 200_000, model: null });
    expect(result.updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_message_chunk",
      "compaction_update",
      "user_message_chunk",
    ]);
    expect(result.updates[2]).toMatchObject({
      sessionUpdate: "compaction_update",
      compactionId: "sum1",
      status: "completed",
      summary: [{ type: "text", text: "Summary of previous conversation." }],
    });
  });

  it("strips expired .baya/tmp/images paths instead of leaking them into chat text", async () => {
    const { userMessageUpdates } = await import("../src/herdr/record_parsers.ts");
    const updates = userMessageUpdates(
      "这是什么问题\n/home/wiang/.baya/tmp/images/nonexistent-expired-image.jpg",
      "msg-1",
    );
    expect(updates).toEqual([
      {
        sessionUpdate: "user_message_chunk",
        messageId: "msg-1",
        content: { type: "text", text: "这是什么问题" },
      },
    ]);
    const photoOnly = userMessageUpdates(
      "/home/wiang/.baya/tmp/images/nonexistent-expired-image.jpg",
      "msg-2",
    );
    expect(photoOnly).toEqual([]);
  });
});
