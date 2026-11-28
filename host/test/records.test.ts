import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { agentFamily, claudeFolder, readRecord } from "../src/herdr/records.ts";

function record(lines: object[]): string {
  const path = join(mkdtempSync(join(tmpdir(), "baya-records-")), "r.jsonl");
  writeFileSync(path, `${lines.map((l) => JSON.stringify(l)).join("\n")}\n`);
  return path;
}

const kinds = (updates: Record<string, unknown>[]) => updates.map((u) => u["sessionUpdate"]);

describe("an agent's own record, read as the chat", () => {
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
