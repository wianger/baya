/**
 * Antigravity's CLI (agy) keeps each conversation as a SQLite database,
 * ~/.gemini/antigravity-cli/conversations/<id>.db, one row per step, the
 * step itself protobuf. Its schema isn't published: the fields read here
 * were found in its records (agy 1.5) and are the few the phone shows.
 */
import { existsSync, readdirSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

/** One protobuf field: its number and its value (bytes for length-delimited, varint for wire 0). */
interface Field {
  n: number;
  bytes: Uint8Array | null;
  varint?: number;
}

function varint(b: Uint8Array, at: number): [number, number] {
  let value = 0;
  let shift = 0;
  for (let i = at; i < b.length; i++) {
    const byte = b[i]!;
    value += (byte & 0x7f) * 2 ** shift;
    shift += 7;
    if (byte < 0x80) return [value, i + 1];
  }
  throw new Error("truncated varint");
}

/** A message's fields, or null where [b] isn't one. */
export function fields(b: Uint8Array): Field[] | null {
  const out: Field[] = [];
  let i = 0;
  try {
    while (i < b.length) {
      const [key, next] = varint(b, i);
      i = next;
      const n = Math.floor(key / 8);
      const wire = key & 7;
      if (n === 0) return null;
      if (wire === 0) {
        const [v, after] = varint(b, i);
        i = after;
        out.push({ n, bytes: null, varint: v });
        continue;
      }
      if (wire === 1) i += 8;
      else if (wire === 5) i += 4;
      else if (wire === 2) {
        const [len, start] = varint(b, i);
        if (start + len > b.length) return null;
        out.push({ n, bytes: b.subarray(start, start + len) });
        i = start + len;
        continue;
      } else return null;
      out.push({ n, bytes: null });
    }
  } catch {
    return null;
  }
  return i === b.length ? out : null;
}

/** Varint value at [path] (length-delimited parents followed by a wire-0 leaf), or 0. */
function varintAt(b: Uint8Array | null, ...path: number[]): number {
  if (!b || path.length === 0) return 0;
  const parent = path.length > 1 ? at(b, ...path.slice(0, -1)) : b;
  if (!parent) return 0;
  const leaf = path[path.length - 1]!;
  return fields(parent)?.find((f) => f.n === leaf && f.varint !== undefined)?.varint ?? 0;
}

/** The bytes at [path] (field numbers, first of each), or null. */
export function at(b: Uint8Array | null, ...path: number[]): Uint8Array | null {
  let here = b;
  for (const n of path) {
    if (!here) return null;
    here = fields(here)?.find((f) => f.n === n)?.bytes ?? null;
  }
  return here;
}

/** Every value of field [n] in [b]. */
function all(b: Uint8Array | null, n: number): Uint8Array[] {
  return (b ? (fields(b) ?? []) : []).filter((f) => f.n === n && f.bytes).map((f) => f.bytes!);
}

const decoder = new TextDecoder("utf-8", { fatal: true });

function text(b: Uint8Array | null): string | null {
  if (!b) return null;
  try {
    return decoder.decode(b);
  } catch {
    return null;
  }
}

/** The longest text anywhere in [b], outside the fields in [skip]. */
function longest(b: Uint8Array, skip: Set<number>, depth = 0): string {
  let best = "";
  for (const f of fields(b) ?? []) {
    if (!f.bytes || (depth === 0 && skip.has(f.n))) continue;
    const inner = depth < 10 ? fields(f.bytes) : null;
    const candidate = inner?.length ? longest(f.bytes, skip, depth + 1) : (text(f.bytes) ?? "");
    if (candidate.length > best.length) best = candidate;
  }
  return best;
}

/**
 * What a tool gave back, as the model read it (field 140.2.1): its times
 * dropped, a command's output alone, failed when it exited non-zero. Else
 * the longest text outside the step's header (field 5, the call again).
 */
export function result(payload: Uint8Array): { output: string; failed: boolean } {
  const told = text(at(payload, 140, 2, 1));
  if (!told) return { output: longest(payload, new Set([5])), failed: false };
  const body = told.replace(/\r\n/gu, "\n").replace(/^(?:Created At|Completed At): .*\n/gmu, "");
  const exit = /^Command exited with code (-?\d+)\./mu.exec(body);
  const output = /\nCommand output:\n([\s\S]*)$/u.exec(body)?.[1] ?? body;
  return { output: output.trim(), failed: exit !== null && exit[1] !== "0" };
}

const USER = 14;
const REPLY = 15;
const MSG = 101;
const TOOL = 132;

/** Extracts user message text from field 19.2 or repeated 19.3.1 blocks. */
function extractUserText(payload: Uint8Array): string | null {
  const userMsg = at(payload, 19);
  if (!userMsg) return null;
  const direct = text(at(userMsg, 2))?.trim();
  if (direct) return direct;
  const parts: string[] = [];
  for (const item of all(userMsg, 3)) {
    const piece = text(at(item, 1))?.trim();
    if (piece) parts.push(piece);
  }
  return parts.length > 0 ? parts.join("\n") : null;
}

/** Extracts a mid-turn user-queued message delivered via step_type 101, if any. */
function extractQueuedUserText(payload: Uint8Array): string | null {
  const raw = longest(payload, new Set([5]));
  if (!raw) return null;
  const req = /<USER_REQUEST>\s*([\s\S]*?)\s*<\/USER_REQUEST>/u.exec(raw)?.[1]?.trim();
  if (req) return req;
  if (/sender=user\b/u.test(raw)) {
    const content = /\bcontent=([\s\S]+)$/u.exec(raw)?.[1]?.trim();
    if (content) return content;
  }
  return null;
}

/** One thing a conversation holds, in its order. */
export type AgyStep =
  | { kind: "user" | "thought" | "reply"; id: string; text: string }
  | { kind: "call"; id: string; name: string; input: unknown }
  | { kind: "result"; id: string; output: string; failed: boolean };

/** The conversation in [path], step by step. */
export function agySteps(path: string): AgyStep[] {
  const db = new DatabaseSync(path, { readOnly: true });
  const steps: AgyStep[] = [];
  try {
    const rows = db
      .prepare("SELECT idx, step_type, step_payload FROM steps ORDER BY idx")
      .all() as { idx: number; step_type: number; step_payload: Uint8Array | null }[];
    for (const row of rows) {
      const payload = row.step_payload ? new Uint8Array(row.step_payload) : null;
      if (!payload) continue;
      const id = `agy-${row.idx}`;
      if (row.step_type === USER) {
        const said = extractUserText(payload);
        if (said) steps.push({ kind: "user", id, text: said });
      } else if (row.step_type === MSG) {
        const queued = extractQueuedUserText(payload);
        if (queued) steps.push({ kind: "user", id, text: queued });
      } else if (row.step_type === REPLY) {
        const reply = at(payload, 20);
        const thought = text(at(reply, 3))?.trim();
        if (thought) steps.push({ kind: "thought", id: `${id}:thought`, text: thought });
        const said = text(at(reply, 1))?.trim();
        if (said) steps.push({ kind: "reply", id, text: said });
        for (const call of all(reply, 7)) {
          const callId = text(at(call, 1));
          if (!callId) continue;
          const raw = text(at(call, 3)) ?? "";
          let input: unknown = raw;
          try {
            input = JSON.parse(raw);
          } catch {
            // Not JSON: shown as it is.
          }
          steps.push({ kind: "call", id: callId, name: text(at(call, 2)) ?? "tool", input });
        }
      } else if (row.step_type === TOOL) {
        const callId = text(at(payload, 5, 4, 1));
        if (callId) steps.push({ kind: "result", id: callId, ...result(payload) });
      }
    }
  } finally {
    db.close();
  }
  return steps;
}

const conversations = () => join(homedir(), ".gemini", "antigravity-cli", "conversations");

/** Its conversation [id]'s database, if there. */
export function agyRecord(id: string): string | null {
  if (!id || id.length > 128 || !/^[A-Za-z0-9._-]+$/u.test(id) || id.includes("..")) return null;
  const file = join(conversations(), `${id}.db`);
  return existsSync(file) ? file : null;
}

/** Inspects [path] once: its workspace folder, step count, and user turns (step_type = 14). */
function agyInspect(path: string): {
  folder: string | null;
  hasUserSteps: boolean;
  hasAnySteps: boolean;
} {
  const db = new DatabaseSync(path, { readOnly: true });
  try {
    const row = db.prepare("SELECT data FROM trajectory_metadata_blob LIMIT 1").get() as
      | { data: Uint8Array | null }
      | undefined;
    const url = text(at(row?.data ? new Uint8Array(row.data) : null, 1, 1));
    const folder = url?.startsWith("file://") ? fileURLToPath(url) : null;
    const userRow = db.prepare("SELECT 1 FROM steps WHERE step_type = 14 LIMIT 1").get();
    const anyRow = db.prepare("SELECT 1 FROM steps LIMIT 1").get();
    return { folder, hasUserSteps: userRow !== undefined, hasAnySteps: anyRow !== undefined };
  } catch {
    return { folder: null, hasUserSteps: false, hasAnySteps: false };
  } finally {
    db.close();
  }
}

/** True when [path] is a user-driven conversation (not an internal subagent database). */
export function agyHasUserSteps(path: string): boolean {
  return agyInspect(path).hasUserSteps;
}

/**
 * True ONLY when [path] has recorded steps yet zero `step_type = 14` user turns
 * (i.e. an internal subagent database, distinct from a brand-new empty session).
 */
export function agyIsSubagent(path: string): boolean {
  const info = agyInspect(path);
  return info.hasAnySteps && !info.hasUserSteps;
}

/** The folder a conversation ran in, from its metadata's workspace URL. */
export function agyFolder(path: string): string | null {
  return agyInspect(path).folder;
}

/**
 * The user conversations in [cwd], newest first.
 * Excludes Antigravity subagent databases (which have zero `step_type = 14` user turns)
 * so chat mirroring never latches onto a finished subagent instead of the main thread.
 */
export function agyRecordsIn(
  cwd: string,
  dir = conversations(),
): { id: string; path: string; at: number }[] {
  if (!existsSync(dir)) return [];
  const folder = cwd.replace(/[\\/]+$/u, "");
  const allMatched: { id: string; path: string; at: number; hasUserSteps: boolean }[] = [];
  for (const name of readdirSync(dir)) {
    if (!name.endsWith(".db")) continue;
    const path = join(dir, name);
    // Snapshot mtime BEFORE opening SQLite so WAL read-only open never skews ordering.
    const at = lastWrite(path);
    const meta = agyInspect(path);
    if (meta.folder?.replace(/[\\/]+$/u, "") !== folder) continue;
    allMatched.push({
      path,
      id: name.slice(0, -3),
      at,
      hasUserSteps: meta.hasUserSteps,
    });
  }
  const userThreads = allMatched.filter((item) => item.hasUserSteps);
  const chosen = userThreads.length > 0 ? userThreads : allMatched;
  return chosen.sort((a, b) => b.at - a.at).map(({ id, path, at }) => ({ id, path, at }));
}

/**
 * Latest context window usage recorded in Antigravity's `gen_metadata` table.
 * Protobuf paths observed in agy SQLite records:
 *   - `1.9.10.1`: active context tokens used
 *   - `1.9.10.4`: context window limit (e.g. 512000)
 *   - `1.4.2` / `1.4.5` / `1.4.3`: uncached input / cached input / output tokens (fallback)
 */
export function agyUsage(
  path: string,
): { used: number; size: number; model: string | null } | null {
  const db = new DatabaseSync(path, { readOnly: true });
  try {
    const rows = db.prepare("SELECT data FROM gen_metadata ORDER BY idx DESC LIMIT 12").all() as {
      data: Uint8Array | null;
    }[];
    let fallbackWindow = 0;
    for (const row of rows) {
      if (!row.data) continue;
      const buf = new Uint8Array(row.data);
      const cfgWindow = varintAt(buf, 3, 6);
      if (cfgWindow > fallbackWindow) fallbackWindow = cfgWindow;
      const ctxUsed = varintAt(buf, 1, 9, 10, 1);
      const ctxMax = varintAt(buf, 1, 9, 10, 4);
      const inTok = varintAt(buf, 1, 4, 2);
      const outTok = varintAt(buf, 1, 4, 3);
      const cacheTok = varintAt(buf, 1, 4, 5);
      const used = ctxUsed || inTok + cacheTok + outTok;
      if (used > 0) {
        const size = ctxMax || fallbackWindow || 512_000;
        return { used, size, model: null };
      }
    }
    return null;
  } catch {
    return null;
  } finally {
    db.close();
  }
}

/** Its last write: the database or, in WAL mode, its log. */
export function lastWrite(path: string): number {
  const times = [path, `${path}-wal`].filter((p) => existsSync(p)).map((p) => statSync(p).mtimeMs);
  return Math.max(0, ...times);
}
