import { appendFileSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { StringDecoder } from "node:string_decoder";
import { zstdCompressSync } from "node:zlib";
import { afterEach, describe, expect, test } from "vitest";
import {
  forgetRecord,
  readRecord,
  recordLines,
  type Update,
  unzstd,
  zstdFrameLength,
} from "../src/herdr/records.ts";

const VALID_ACP_UPDATES = new Set([
  "user_message_chunk",
  "agent_message_chunk",
  "agent_thought_chunk",
  "tool_call",
  "tool_call_update",
  "usage_update",
  "plan",
  "compaction_notice",
]);

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function assertValidAcpContract(updates: Update[]): void {
  let prevWasThought = false;
  for (const u of updates) {
    const kind = u["sessionUpdate"];
    expect(typeof kind === "string" && VALID_ACP_UPDATES.has(kind)).toBe(true);
    if (kind === "agent_thought_chunk") {
      // Adjacent reasoning steps must be coalesced so mobile never stacks
      // multiple consecutive "Thought process >" rows.
      expect(prevWasThought).toBe(false);
      prevWasThought = true;
    } else {
      prevWasThought = false;
    }
  }
}

/** Builds a valid RFC 8878 single-segment raw-block Zstd frame with arbitrary bytes. */
function makeRawZstdFrame(payload: Buffer): Buffer {
  const header = Buffer.alloc(6);
  header.writeUInt32LE(0xfd2fb528, 0); // Standard Zstd magic
  header[4] = 0x20; // Single_Segment_Flag = 1, FCS_Flag = 0 (1-byte FCS)
  header[5] = payload.length & 0xff;
  // Block_Header: Last_Block=1, Block_Type=0 (Raw), Block_Size=payload.length
  const bh = (payload.length << 3) | 1;
  const blockHdr = Buffer.from([bh & 0xff, (bh >>> 8) & 0xff, (bh >>> 16) & 0xff]);
  return Buffer.concat([header, blockHdr, payload]);
}

function makeSkippableZstdFrame(payload: Buffer): Buffer {
  const header = Buffer.alloc(8);
  header.writeUInt32LE(0x184d2a50, 0); // Skippable frame magic 0x184D2A50
  header.writeUInt32LE(payload.length, 4);
  return Buffer.concat([header, payload]);
}

afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("RFC 8878 Zstd frame boundary parser", () => {
  test("never splits a raw frame whose payload contains literal Zstd magic bytes", () => {
    const tricky = Buffer.concat([
      Buffer.from('{"text":"before '),
      Buffer.from([0x28, 0xb5, 0x2f, 0xfd]), // Literal Zstd magic bytes inside payload
      Buffer.from(' after"}\n'),
    ]);
    const frame1 = makeRawZstdFrame(tricky);
    const frame2 = zstdCompressSync(Buffer.from('{"text":"second"}\n'));
    const stream = Buffer.concat([frame1, frame2]);

    expect(zstdFrameLength(stream, 0)).toBe(frame1.length);
    expect(zstdFrameLength(stream, frame1.length)).toBe(frame2.length);

    const out = unzstd(stream, new StringDecoder("utf8"));
    expect(out.rest.length).toBe(0);
    expect(out.text).toContain("before ");
    expect(out.text).toContain('{"text":"second"}\n');
  });

  test("handles skippable frames and resumes truncated trailing frames cleanly", () => {
    const f1 = zstdCompressSync(Buffer.from('{"n":1}\n'));
    const skip = makeSkippableZstdFrame(Buffer.from("metadata-skip"));
    const f2 = zstdCompressSync(Buffer.from('{"n":2}\n'));
    const combined = Buffer.concat([f1, skip, f2]);

    // Cut in the middle of f2 to simulate a concurrent writer.
    const splitAt = f1.length + skip.length + Math.floor(f2.length / 2);
    const decoder = new StringDecoder("utf8");
    const first = unzstd(combined.subarray(0, splitAt), decoder);
    expect(first.text).toBe('{"n":1}\n');
    expect(first.rest.length).toBeGreaterThan(0);

    const second = unzstd(Buffer.concat([first.rest, combined.subarray(splitAt)]), decoder);
    expect(second.text).toBe('{"n":2}\n');
    expect(second.rest.length).toBe(0);
  });
});

describe("Golden fixture replay contracts across all 5 agents", () => {
  test("Claude Code JSONL: coalesces adjacent thoughts, preserves tools, and survives incremental appends", () => {
    const dir = makeTempDir("baya-contract-claude-");
    const path = join(dir, "session.jsonl");
    const lines = [
      {
        type: "user",
        uuid: "u1",
        parentUuid: null,
        message: { role: "user", content: "audit transport" },
      },
      {
        type: "assistant",
        uuid: "a1",
        parentUuid: "u1",
        message: {
          id: "m1",
          role: "assistant",
          content: [{ type: "thinking", thinking: "Step 1" }],
        },
      },
      {
        type: "assistant",
        uuid: "a2",
        parentUuid: "a1",
        message: {
          id: "m2",
          role: "assistant",
          content: [{ type: "thinking", thinking: "Step 2" }],
        },
      },
      {
        type: "assistant",
        uuid: "a3",
        parentUuid: "a2",
        message: {
          id: "m3",
          role: "assistant",
          content: [{ type: "tool_use", id: "t1", name: "Bash", input: { command: "pnpm test" } }],
        },
      },
      {
        type: "user",
        uuid: "u2",
        parentUuid: "a3",
        message: {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "t1", content: "183 passed" }],
        },
      },
      {
        type: "assistant",
        uuid: "a4",
        parentUuid: "u2",
        message: { id: "m4", role: "assistant", content: [{ type: "text", text: "All green." }] },
      },
    ];
    // Write first half, parse, then append rest to simulate live tailing.
    writeFileSync(
      path,
      `${lines
        .slice(0, 3)
        .map((l) => JSON.stringify(l))
        .join("\n")}\n`,
    );
    const first = readRecord("claude", path);
    assertValidAcpContract(first.updates);
    expect(first.updates.filter((u) => u["sessionUpdate"] === "agent_thought_chunk")).toHaveLength(
      1,
    );

    appendFileSync(
      path,
      `${lines
        .slice(3)
        .map((l) => JSON.stringify(l))
        .join("\n")}\n`,
    );
    const full = readRecord("claude", path);
    forgetRecord(path);
    assertValidAcpContract(full.updates);
    expect(full.updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "tool_call",
      "tool_call_update",
      "agent_message_chunk",
    ]);
    const thought = full.updates.find((u) => u["sessionUpdate"] === "agent_thought_chunk");
    expect(((thought?.["content"] ?? {}) as Record<string, unknown>)["text"]).toBe(
      "Step 1\n\nStep 2",
    );
  });

  test("Codex rollout JSONL: coalesces multiple reasoning items and parses function calls", () => {
    const dir = makeTempDir("baya-contract-codex-");
    const path = join(dir, "rollout-2026-12-01-abc.jsonl");
    const lines = [
      { type: "session_meta", payload: { cwd: "/repo" } },
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: "check quic" }],
        },
      },
      {
        type: "response_item",
        payload: { type: "reasoning", summary: [{ type: "summary_text", text: "Check window" }] },
      },
      {
        type: "response_item",
        payload: { type: "reasoning", summary: [{ type: "summary_text", text: "Check replay" }] },
      },
      {
        type: "response_item",
        payload: {
          type: "function_call",
          call_id: "call_1",
          name: "exec_command",
          arguments: JSON.stringify({ cmd: "pnpm test" }),
        },
      },
      {
        type: "response_item",
        payload: {
          type: "function_call_output",
          call_id: "call_1",
          output: "ok",
        },
      },
      {
        type: "response_item",
        payload: {
          type: "message",
          role: "assistant",
          content: [{ type: "output_text", text: "Verified." }],
        },
      },
    ];
    writeFileSync(path, `${lines.map((l) => JSON.stringify(l)).join("\n")}\n`);
    const parsed = readRecord("codex", path);
    forgetRecord(path);
    assertValidAcpContract(parsed.updates);
    expect(parsed.updates.filter((u) => u["sessionUpdate"] === "agent_thought_chunk")).toHaveLength(
      1,
    );
    const thought = parsed.updates.find((u) => u["sessionUpdate"] === "agent_thought_chunk");
    expect(((thought?.["content"] ?? {}) as Record<string, unknown>)["text"]).toBe(
      "Check window\n\nCheck replay",
    );
  });

  test("Pi JSONL: coalesces adjacent thinking blocks and emits valid ACP updates", () => {
    const dir = makeTempDir("baya-contract-pi-");
    const path = join(dir, "2026-12-01_pi1.jsonl");
    const lines = [
      {
        type: "message",
        id: "p1",
        parentId: null,
        message: { role: "user", content: [{ type: "text", text: "hello pi" }] },
      },
      {
        type: "message",
        id: "p2",
        parentId: "p1",
        message: {
          role: "assistant",
          content: [
            { type: "thinking", thinking: "Think A" },
            { type: "thinking", thinking: "Think B" },
            { type: "text", text: "Hi from Pi." },
          ],
        },
      },
    ];
    writeFileSync(path, `${lines.map((l) => JSON.stringify(l)).join("\n")}\n`);
    const parsed = readRecord("pi", path);
    forgetRecord(path);
    assertValidAcpContract(parsed.updates);
    expect(parsed.updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "agent_message_chunk",
    ]);
    const thought = parsed.updates.find((u) => u["sessionUpdate"] === "agent_thought_chunk");
    expect(((thought?.["content"] ?? {}) as Record<string, unknown>)["text"]).toBe(
      "Think A\n\nThink B",
    );
  });

  test("DeepSeek dsh multi-frame Zstd record: parses appended frames and coalesces reasoning", () => {
    const dir = makeTempDir("baya-contract-dsh-");
    const path = join(dir, "session.v4.jsonl.zstd");
    const frames = [
      {
        type: "user/message",
        seq: 1,
        data: { id: "u1", content: [{ type: "text", text: "check balance" }] },
      },
      {
        type: "assistant/message",
        seq: 2,
        data: {
          turn: 1,
          step: 1,
          message: { content: [{ type: "reasoning", text: "Reason 1" }] },
        },
      },
      {
        type: "assistant/message",
        seq: 3,
        data: {
          turn: 1,
          step: 2,
          message: {
            content: [
              { type: "reasoning", text: "Reason 2" },
              { type: "text", text: "Done." },
            ],
          },
        },
      },
    ].map((obj) => zstdCompressSync(Buffer.from(`${JSON.stringify(obj)}\n`)));
    writeFileSync(path, Buffer.concat(frames));

    expect(recordLines(path)).toHaveLength(3);
    const parsed = readRecord("dsh-tui", path);
    forgetRecord(path);
    assertValidAcpContract(parsed.updates);
    expect(parsed.updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "agent_message_chunk",
    ]);
    const thought = parsed.updates.find((u) => u["sessionUpdate"] === "agent_thought_chunk");
    expect(((thought?.["content"] ?? {}) as Record<string, unknown>)["text"]).toBe(
      "Reason 1\n\nReason 2",
    );
  });

  test("Antigravity (agy) SQLite protobuf DB: coalesces multi-step planner thoughts into one block", () => {
    const pbVarint = (n: number): Buffer => {
      const out: number[] = [];
      let v = n;
      while (v >= 0x80) {
        out.push((v & 0x7f) | 0x80);
        v = Math.floor(v / 128);
      }
      out.push(v);
      return Buffer.from(out);
    };
    const pbBytes = (field: number, data: Buffer | string): Buffer => {
      const payload = typeof data === "string" ? Buffer.from(data, "utf8") : data;
      return Buffer.concat([pbVarint((field << 3) | 2), pbVarint(payload.length), payload]);
    };

    const dir = makeTempDir("baya-contract-agy-");
    const dbPath = join(dir, "conv.db");
    const db = new DatabaseSync(dbPath);
    try {
      db.exec("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB)");
      const ins = db.prepare("INSERT INTO steps (idx, step_type, step_payload) VALUES (?, ?, ?)");
      // step_type 14 = USER: field 19 -> field 2 (text)
      ins.run(1, 14, pbBytes(19, pbBytes(2, "inspect build")));
      // step_type 15 = REPLY: field 20 -> field 3 (thought), field 1 (reply)
      ins.run(2, 15, pbBytes(20, pbBytes(3, "Plan step 1")));
      ins.run(
        3,
        15,
        pbBytes(20, Buffer.concat([pbBytes(3, "Plan step 2"), pbBytes(1, "Build looks healthy.")])),
      );
    } finally {
      db.close();
    }

    const parsed = readRecord("agy", dbPath);
    assertValidAcpContract(parsed.updates);
    expect(parsed.updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "agent_message_chunk",
    ]);
    const thought = parsed.updates.find((u) => u["sessionUpdate"] === "agent_thought_chunk");
    expect(((thought?.["content"] ?? {}) as Record<string, unknown>)["text"]).toBe(
      "Plan step 1\n\nPlan step 2",
    );
  });
});
