import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import { describe, expect, it } from "vitest";
import { agyFolder, agyRecordsIn } from "../src/herdr/agy.ts";
import { agentFamily, readRecord } from "../src/herdr/records.ts";

/** Protobuf, as agy writes it: length-delimited fields only. */
const enc = new TextEncoder();
function varint(n: number): number[] {
  const out: number[] = [];
  while (n >= 0x80) {
    out.push((n & 0x7f) | 0x80);
    n = Math.floor(n / 128);
  }
  out.push(n);
  return out;
}
function field(n: number, value: Uint8Array | string): Uint8Array {
  const bytes = typeof value === "string" ? enc.encode(value) : value;
  return Uint8Array.from([...varint(n * 8 + 2), ...varint(bytes.length), ...bytes]);
}
const msg = (...parts: Uint8Array[]) => Uint8Array.from(parts.flatMap((p) => [...p]));

function conversation(cwd: string): string {
  const path = join(mkdtempSync(join(tmpdir(), "agy-")), "c.db");
  const db = new DatabaseSync(path);
  db.exec(
    "CREATE TABLE steps (idx integer, step_type integer, step_payload blob); CREATE TABLE trajectory_metadata_blob (id text, data blob);",
  );
  const add = db.prepare("INSERT INTO steps VALUES (?, ?, ?)");
  add.run(0, 14, msg(field(19, msg(field(2, "List the files")))));
  add.run(
    1,
    15,
    msg(
      field(
        20,
        msg(
          field(3, "Listing them."),
          field(
            7,
            msg(field(1, "call_1"), field(2, "run_command"), field(3, '{"CommandLine":"ls"}')),
          ),
        ),
      ),
    ),
  );
  add.run(
    2,
    132,
    msg(
      field(5, msg(field(4, msg(field(1, "call_1"))))),
      field(
        140,
        msg(
          field(
            2,
            msg(
              field(
                1,
                "Created At: 2026-11-29T10:00:00Z\r\nCompleted At: 2026-11-29T10:00:01Z\r\nCommand exited with code 2.\r\n\r\nCommand output:\r\nls: nope\r\n",
              ),
            ),
          ),
        ),
      ),
    ),
  );
  add.run(3, 15, msg(field(20, msg(field(1, "Done.")))));
  db.prepare("INSERT INTO trajectory_metadata_blob VALUES ('main', ?)").run(
    msg(field(1, msg(field(1, pathToFileURL(cwd).href)))),
  );
  db.close();
  return path;
}

describe("Antigravity's CLI (agy)", () => {
  it("is its own family", () => {
    expect(agentFamily("agy")).toBe("agy");
    expect(agentFamily("antigravity-cli")).toBe("agy");
  });

  it("reads a conversation's steps as the chat", () => {
    const path = conversation("/w/project");
    const { updates, title } = readRecord("agy", path);
    expect(title).toBe("List the files");
    expect(updates.map((u) => u["sessionUpdate"])).toEqual([
      "user_message_chunk",
      "agent_thought_chunk",
      "tool_call",
      "tool_call_update",
      "agent_message_chunk",
    ]);
    expect(updates[2]).toMatchObject({
      toolCallId: "call_1",
      kind: "execute",
      rawInput: { command: "ls" },
    });
    // A command's output alone, failed for its non-zero exit.
    expect(updates[3]).toMatchObject({
      status: "failed",
      content: [{ content: { text: "ls: nope" } }],
    });
    expect(agyFolder(path)).toBe("/w/project");
  });

  it("ignores subagent databases (no step_type=14 user turns) in agyRecordsIn", () => {
    const dir = mkdtempSync(join(tmpdir(), "agy-list-"));
    const mainDb = new DatabaseSync(join(dir, "main-conv.db"));
    mainDb.exec(
      "CREATE TABLE steps (idx integer, step_type integer, step_payload blob); CREATE TABLE trajectory_metadata_blob (id text, data blob);",
    );
    mainDb
      .prepare("INSERT INTO steps VALUES (?, ?, ?)")
      .run(0, 14, msg(field(19, msg(field(2, "Hello main")))));
    mainDb
      .prepare("INSERT INTO trajectory_metadata_blob VALUES ('main', ?)")
      .run(msg(field(1, msg(field(1, pathToFileURL("/w/project").href)))));
    mainDb.close();

    const subDb = new DatabaseSync(join(dir, "subagent-conv.db"));
    subDb.exec(
      "CREATE TABLE steps (idx integer, step_type integer, step_payload blob); CREATE TABLE trajectory_metadata_blob (id text, data blob);",
    );
    subDb
      .prepare("INSERT INTO steps VALUES (?, ?, ?)")
      .run(0, 15, msg(field(20, msg(field(1, "Subagent done")))));
    subDb
      .prepare("INSERT INTO trajectory_metadata_blob VALUES ('main', ?)")
      .run(msg(field(1, msg(field(1, pathToFileURL("/w/project").href)))));
    subDb.close();

    const listed = agyRecordsIn("/w/project", dir);
    expect(listed.map((r) => r.id)).toEqual(["main-conv"]);
  });
});
