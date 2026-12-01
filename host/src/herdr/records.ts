/**
 * An agent's own record of a conversation, read as the chat the phone
 * shows. Claude Code, Codex and Pi each keep one JSONL file per session;
 * this turns each into the ACP `session/update`s the app already draws:
 * the user's and the agent's messages, thoughts, and tool calls with their
 * results, in order. The agent in its herdr pane is the only one writing;
 * Baya only reads, so the chat and the terminal never disagree.
 */

import { closeSync, existsSync, openSync, readdirSync, readSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { StringDecoder } from "node:string_decoder";
import { zstdDecompressSync } from "node:zlib";
import { isObject, type Json } from "../acp/jsonrpc.ts";
import { agyRecord, agyRecordsIn, agyUsage, lastWrite } from "./agy.ts";
import {
  fromAgy,
  fromClaude,
  fromCodex,
  fromDsh,
  fromPi,
  personText,
  type Update,
} from "./record_parsers.ts";

export type { Update };

/** Validates an external agent session id so it cannot traverse paths or inject shell args. */
export function isSafeSessionId(sessionId: string): boolean {
  return (
    sessionId.length > 0 &&
    sessionId.length <= 128 &&
    /^[A-Za-z0-9._-]+$/u.test(sessionId) &&
    sessionId !== "." &&
    sessionId !== ".." &&
    !sessionId.includes("..")
  );
}

/** Where [agent] keeps the conversation [sessionId] begun in [cwd]. */
export function locateRecord(agent: string, sessionId: string, cwd: string): string | null {
  if (!isSafeSessionId(sessionId)) return null;
  const home = homedir();
  switch (agentFamily(agent)) {
    case "claude": {
      const file = join(home, ".claude", "projects", claudeFolder(cwd), `${sessionId}.jsonl`);
      return existsSync(file) ? file : null;
    }
    case "pi":
      return findFile(join(home, ".pi", "agent", "sessions"), (name) =>
        name.endsWith(`_${sessionId}.jsonl`),
      );
    case "codex":
      return findFile(join(home, ".codex", "sessions"), (name) =>
        name.endsWith(`-${sessionId}.jsonl`),
      );
    case "dsh": {
      const file = join(home, ".dsh", "sessions", piFolder(cwd), sessionId, DSH_RECORD);
      return existsSync(file) ? file : null;
    }
    case "agy":
      return agyRecord(sessionId);
    default:
      return null;
  }
}

/** DeepSeek's dsh keeps each conversation's record, zstd frames appended. */
const DSH_RECORD = "session.v4.jsonl.zstd";

/** The agent's conversations in [cwd], newest first: their ids and files. */
export function recordsIn(agent: string, cwd: string): { id: string; path: string; at: number }[] {
  const home = homedir();
  let files: string[] = [];
  switch (agentFamily(agent)) {
    case "claude": {
      const dir = join(home, ".claude", "projects", claudeFolder(cwd));
      files = existsSync(dir)
        ? readdirSync(dir)
            .filter((n) => n.endsWith(".jsonl"))
            .map((n) => join(dir, n))
        : [];
      break;
    }
    case "pi": {
      const dir = join(home, ".pi", "agent", "sessions", piFolder(cwd));
      files = existsSync(dir)
        ? readdirSync(dir)
            .filter((n) => n.endsWith(".jsonl"))
            .map((n) => join(dir, n))
        : [];
      break;
    }
    case "codex": {
      // By day: ~/.codex/sessions/YYYY/MM/DD/rollout-…-<id>.jsonl, the
      // folder in its first line. The last week is enough for a pane.
      const root = join(home, ".codex", "sessions");
      const days: string[] = [];
      for (let back = 0; back < 7; back++) {
        const day = new Date(Date.now() - back * 86_400_000);
        days.push(
          join(
            root,
            String(day.getFullYear()),
            String(day.getMonth() + 1).padStart(2, "0"),
            String(day.getDate()).padStart(2, "0"),
          ),
        );
      }
      files = days
        .filter((dir) => existsSync(dir))
        .flatMap((dir) =>
          readdirSync(dir)
            .filter((n) => n.endsWith(".jsonl"))
            .map((n) => join(dir, n)),
        )
        .filter((file) => codexFolder(file) === cwd.replace(/[\\/]+$/u, ""));
      break;
    }
    case "dsh": {
      const dir = join(home, ".dsh", "sessions", piFolder(cwd));
      files = existsSync(dir)
        ? readdirSync(dir)
            .map((n) => join(dir, n, DSH_RECORD))
            .filter((f) => existsSync(f))
        : [];
      break;
    }
    case "agy":
      return agyRecordsIn(cwd);
    default:
      return [];
  }
  return files
    .map((path) => ({ path, id: idOf(agent, path), at: statSync(path).mtimeMs }))
    .filter((r) => r.id)
    .sort((a, b) => b.at - a.at);
}

/** claude, claude-code → claude; codex; pi; deepseek, dsh-tui → dsh. */
export function agentFamily(agent: string): "claude" | "codex" | "pi" | "dsh" | "agy" | null {
  const a = agent.toLowerCase();
  if (a === "agy" || a.startsWith("antigravity")) return "agy";
  if (a.startsWith("claude")) return "claude";
  if (a.startsWith("codex")) return "codex";
  if (a === "pi" || a.startsWith("pi-")) return "pi";
  if (a === "deepseek" || a.startsWith("dsh")) return "dsh";
  return null;
}

/** A conversation's id, from its record's path. */
export function idOf(agent: string, path: string): string {
  const name = path.split(/[\\/]/u).pop() ?? "";
  switch (agentFamily(agent)) {
    case "claude":
      return name.replace(/\.jsonl$/u, "");
    case "pi":
      return (
        name
          .replace(/\.jsonl$/u, "")
          .split("_")
          .pop() ?? ""
      );
    case "codex":
      // rollout-<time>-<uuid>.jsonl
      return name.replace(/\.jsonl$/u, "").slice(-36);
    case "dsh":
      // …/sessions/<folder>/<id>/session.v4.jsonl.zstd
      return path.split(/[\\/]/u).at(-2) ?? "";
    case "agy":
      // conversations/<id>.db
      return name.replace(/\.db$/u, "");
    default:
      return "";
  }
}

/** The folder a Codex record began in: its first line, `session_meta`. */
function codexFolder(file: string): string | null {
  try {
    const fd = openSync(file, "r");
    try {
      // Its first line carries the instructions too: read up to its end.
      let first = "";
      const decoder = new StringDecoder("utf8");
      const buffer = Buffer.alloc(65_536);
      for (let at = 0; at < 4_000_000; at += buffer.length) {
        const got = readSync(fd, buffer, 0, buffer.length, at);
        const chunk = buffer.subarray(0, got);
        const end = chunk.indexOf(0x0a);
        first += decoder.write(end < 0 ? chunk : chunk.subarray(0, end));
        if (end >= 0 || got < buffer.length) break;
      }
      const meta = JSON.parse(first) as Json;
      const cwd = (meta["payload"] as Json | undefined)?.["cwd"];
      return typeof cwd === "string" ? cwd.replace(/[\\/]+$/u, "") : null;
    } finally {
      closeSync(fd);
    }
  } catch {
    return null;
  }
}

/** Claude Code's folder for a project: every other character a dash. */
export function claudeFolder(cwd: string): string {
  return cwd.replace(/[^A-Za-z0-9]/gu, "-");
}

/** Pi's: `--home-me-x--` for /home/me/x. */
function piFolder(cwd: string): string {
  return `--${cwd.replace(/^[\\/]+/u, "").replace(/[\\/:]+/gu, "-")}--`;
}

function findFile(root: string, match: (name: string) => boolean, depth = 4): string | null {
  if (!existsSync(root) || depth < 0) return null;
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    const path = join(root, entry.name);
    if (entry.isFile() && match(entry.name)) return path;
    if (entry.isDirectory()) {
      const found = findFile(path, match, depth - 1);
      if (found) return found;
    }
  }
  return null;
}

/** What has been read of a record: its lines so far, and where to go on. */
interface Read {
  bytes: number;
  partial: string;
  lines: Json[];
  decoder: StringDecoder;
  /** A zstd record's last frame, still being written. */
  frame?: Buffer;
}

/** A zstd standard frame begins with these bytes (0xFD2FB528 little-endian). */
const ZSTD_MAGIC = 0xfd2fb528;
const ZSTD_SKIPPABLE_MASK = 0xfffffff0;
const ZSTD_SKIPPABLE_MAGIC = 0x184d2a50;
const ZSTD = Buffer.from([0x28, 0xb5, 0x2f, 0xfd]);

/**
 * Parses an RFC 8878 Zstandard (or skippable) frame header and block headers at
 * [offset] to find the frame's exact byte length without being fooled by magic
 * bytes appearing inside compressed payloads.
 *
 * Returns:
 * - `> 0`: exact byte length of the complete frame at [offset]
 * - `null`: frame header or blocks are truncated (still being written)
 * - `-1`: [offset] does not start with a valid frame or has a reserved block type
 */
export function zstdFrameLength(bytes: Buffer, offset: number): number | null {
  if (offset + 4 > bytes.length) return null;
  const magic = bytes.readUInt32LE(offset);
  if ((magic & ZSTD_SKIPPABLE_MASK) === ZSTD_SKIPPABLE_MAGIC) {
    if (offset + 8 > bytes.length) return null;
    const total = 8 + bytes.readUInt32LE(offset + 4);
    return offset + total <= bytes.length ? total : null;
  }
  if (magic !== ZSTD_MAGIC) return -1;
  if (offset + 5 > bytes.length) return null;
  const fhd = bytes[offset + 4]!;
  const fcsFlag = (fhd >>> 6) & 3;
  const singleSegment = (fhd & 0x20) !== 0;
  const contentChecksum = (fhd & 0x04) !== 0;
  const dictIdFlag = fhd & 3;
  const dictIdSize = [0, 1, 2, 4][dictIdFlag]!;
  const fcsSize = fcsFlag === 0 ? (singleSegment ? 1 : 0) : [0, 2, 4, 8][fcsFlag]!;
  let pos = offset + 5 + (singleSegment ? 0 : 1) + dictIdSize + fcsSize;
  if (pos > bytes.length) return null;

  for (;;) {
    if (pos + 3 > bytes.length) return null;
    const blockHeader = bytes[pos]! | (bytes[pos + 1]! << 8) | (bytes[pos + 2]! << 16);
    pos += 3;
    const lastBlock = blockHeader & 1;
    const blockType = (blockHeader >>> 1) & 3;
    const blockSize = blockHeader >>> 3;
    if (blockType === 3) return -1; // Reserved block type.
    pos += blockType === 1 ? 1 : blockSize; // RLE block payload is always 1 byte.
    if (pos > bytes.length) return null;
    if (lastBlock === 1) break;
  }
  if (contentChecksum) {
    pos += 4;
    if (pos > bytes.length) return null;
  }
  return pos - offset;
}

/** [bytes] of whole zstd frames as text; an unfinished last one is kept back. */
export function unzstd(bytes: Buffer, decoder: StringDecoder): { text: string; rest: Buffer } {
  let text = "";
  let pos = 0;
  while (pos < bytes.length) {
    if (bytes.length - pos < 4) {
      return { text, rest: Buffer.from(bytes.subarray(pos)) };
    }
    const len = zstdFrameLength(bytes, pos);
    if (len === null) {
      return { text, rest: Buffer.from(bytes.subarray(pos)) };
    }
    if (len < 0) {
      const next = bytes.indexOf(ZSTD, pos + 1);
      if (next < 0) {
        return { text, rest: Buffer.from(bytes.subarray(Math.max(pos, bytes.length - 3))) };
      }
      pos = next;
      continue;
    }
    const frame = bytes.subarray(pos, pos + len);
    pos += len;
    if (frame.readUInt32LE(0) === ZSTD_MAGIC) {
      try {
        text += decoder.write(zstdDecompressSync(frame));
      } catch {
        // Skip corrupt frame cleanly without poisoning subsequent appended frames.
      }
    }
  }
  return { text, rest: Buffer.alloc(0) };
}

const reads = new Map<string, Read>();

/** Releases the cached lines for [path] when its session is destroyed. */
export function forgetRecord(path: string): void {
  reads.delete(path);
}

/** Past this, a tool's output keeps its start and end only. */
const KEEP = 20_000;

const cutText = (text: string): string =>
  text.length <= KEEP ? text : `${text.slice(0, KEEP / 2)}\n…\n${text.slice(-KEEP / 2)}`;

/**
 * A line as the chat needs it: tool output cut to its start and end, and
 * images without their data (they are what makes records huge).
 */
function slim(line: Json): Json {
  const message = line["message"];
  if (!isObject(message) || !Array.isArray(message["content"])) return line;
  const shrink = (block: unknown): unknown => {
    if (!isObject(block)) return block;
    if (block["type"] === "image") return { type: "image" };
    if (typeof block["text"] === "string") return { ...block, text: cutText(block["text"]) };
    if (block["type"] === "tool_result") {
      const content = block["content"];
      return {
        ...block,
        content:
          typeof content === "string"
            ? cutText(content)
            : Array.isArray(content)
              ? content.map(shrink)
              : content,
      };
    }
    return block;
  };
  return { ...line, message: { ...message, content: message["content"].map(shrink) } };
}

/** Bounded chunk size per read so opening huge JSONL files avoids multi-hundred-MB spikes. */
const READ_CHUNK = 4 * 1024 * 1024;

/**
 * A record's lines, parsed once each: an agent only appends to its record,
 * so each read takes in what was added since the last (a long Claude
 * conversation's record runs to hundreds of megabytes).
 */
export function recordLines(path: string): Json[] {
  let size: number;
  try {
    size = statSync(path).size;
  } catch {
    reads.delete(path);
    return [];
  }
  let read = reads.get(path);
  // Rewritten, not appended to: start over.
  if (!read || size < read.bytes) {
    read = { bytes: 0, partial: "", lines: [], decoder: new StringDecoder("utf8") };
  }
  if (size > read.bytes) {
    const fd = openSync(path, "r");
    try {
      const isZstd = path.endsWith(".zstd");
      const buffer = Buffer.allocUnsafe(Math.min(READ_CHUNK, size - read.bytes));
      while (read.bytes < size) {
        const want = Math.min(buffer.length, size - read.bytes);
        const got = readSync(fd, buffer, 0, want, read.bytes);
        if (got <= 0) break;
        read.bytes += got;
        const chunk = buffer.subarray(0, got);
        let added: string;
        if (isZstd) {
          const { text, rest } = unzstd(
            read.frame?.length ? Buffer.concat([read.frame, chunk]) : chunk,
            read.decoder,
          );
          read.frame = rest;
          added = text;
        } else {
          added = read.decoder.write(chunk);
        }
        const text = read.partial + added;
        const cut = text.lastIndexOf("\n");
        read.partial = cut < 0 ? text : text.slice(cut + 1);
        for (const line of cut < 0 ? [] : text.slice(0, cut).split("\n")) {
          if (!line.trim()) continue;
          try {
            const value: unknown = JSON.parse(line);
            if (isObject(value)) read.lines.push(slim(value));
          } catch {
            // A line still being written is skipped; whole ones always parse.
          }
        }
      }
    } finally {
      closeSync(fd);
    }
  }
  reads.set(path, read);
  return read.lines;
}

/**
 * When the conversation in [path] last had something said in it: its last
 * message's time, not the file's. Agents append bookkeeping to their
 * records long after a turn (titles, modes, latches), which isn't news.
 * Null when it has no message yet.
 */
export function lastSaid(agent: string, path: string): number | null {
  // A database: its last write (its WAL log's) is its last step.
  if (agentFamily(agent) === "agy") return lastWrite(path) || null;
  const lines = recordLines(path);
  const said = (line: Json): boolean => {
    switch (agentFamily(agent)) {
      case "claude":
        return line["type"] === "user" || line["type"] === "assistant";
      case "pi":
        return line["type"] === "message";
      case "codex":
        return line["type"] === "response_item";
      case "dsh":
        return line["type"] === "user/message" || line["type"] === "assistant/message";
      default:
        return false;
    }
  };
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i]!;
    if (!said(line)) continue;
    const at = line["timestamp"] ?? line["time"];
    const ms = typeof at === "number" ? at : typeof at === "string" ? Date.parse(at) : Number.NaN;
    if (Number.isFinite(ms)) return ms;
  }
  return null;
}

/** The record's conversation as chat updates, and the title it gives. */
export function readRecord(
  agent: string,
  path: string,
): {
  updates: Update[];
  title: string | null;
  usage?: RecordUsage | null;
  /** The agent's own queue, where its record keeps one (Claude Code). */
  queue?: string[];
} {
  if (agentFamily(agent) === "agy") return { ...fromAgy(path), usage: agyUsage(path) };
  const lines = recordLines(path);
  const usage = usageOf(agent, lines);
  const chat = chatOf(agent, lines);
  return {
    ...chat,
    updates: unrepeated(chat.updates),
    usage,
    ...(chat.queue ? { queue: chat.queue } : {}),
  };
}

/** The same prompt sent again and again (an agent's automatic retries) reads once. */
function unrepeated(updates: Update[]): Update[] {
  const said = (u: Update) =>
    u["sessionUpdate"] === "user_message_chunk" &&
    typeof (u["content"] as Json)?.["text"] === "string"
      ? ((u["content"] as Json)["text"] as string)
      : null;
  return updates.filter((u, i) => {
    const text = said(u);
    if (text === null) return true;
    for (let j = i - 1; j >= 0; j--) {
      const before = said(updates[j]!);
      if (before !== null) return before !== text;
      const kind = updates[j]!["sessionUpdate"];
      // Only what the agent said in between makes it a new prompt.
      if (kind === "agent_message_chunk" || kind === "tool_call") return true;
    }
    return true;
  });
}

function chatOf(
  agent: string,
  lines: Json[],
): { updates: Update[]; title: string | null; queue?: string[] } {
  switch (agentFamily(agent)) {
    case "claude":
      return { ...fromClaude(lines), queue: claudeQueue(lines) };
    case "pi":
      return fromPi(lines);
    case "codex":
      return fromCodex(lines);
    case "dsh":
      return fromDsh(lines);
    default:
      return { updates: [], title: null };
  }
}

/**
 * What waits in Claude Code's own queue now: messages sent while it worked
 * (from its TUI or the phone), in order, until it takes them.
 */
export function claudeQueue(lines: Json[]): string[] {
  const queue: string[] = [];
  for (const line of lines) {
    if (line["type"] !== "queue-operation") continue;
    const rawContent = line["content"];
    const content =
      typeof rawContent === "string"
        ? rawContent
        : Array.isArray(rawContent)
          ? rawContent
              .filter(isObject)
              .map((b) => (typeof b["text"] === "string" ? b["text"] : ""))
              .filter(Boolean)
              .join("\n")
          : null;
    if (line["operation"] === "enqueue") {
      if (content !== null && content.length > 0) queue.push(content);
    } else if (content === null) {
      // `dequeue`: the oldest taken.
      queue.shift();
    } else {
      const at = queue.indexOf(content);
      if (at >= 0) queue.splice(at, 1);
    }
  }
  // What Claude Code queues for itself (task notifications, subagents'
  // reports) is not the person's; a paste is its words, unwrapped.
  return queue.flatMap((content) => personText(content) ?? []);
}

/** How full the context is: what its last reply was sent with. */
export interface RecordUsage {
  used: number;
  /** Tokens it holds; 0 when not known here. */
  size: number;
  /** The model that last replied, as the record names it. */
  model: string | null;
}

const num = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : 0);

export function usageOf(agent: string, lines: Json[]): RecordUsage | null {
  if (agentFamily(agent) === "dsh") {
    let contextWindow = 0;
    for (const line of lines) {
      const data = isObject(line["data"]) ? line["data"] : {};
      if (line["type"] === "request/context" && typeof data["contextWindow"] === "number") {
        contextWindow = data["contextWindow"];
      }
    }
    for (let i = lines.length - 1; i >= 0; i--) {
      const line = lines[i]!;
      const data = isObject(line["data"]) ? line["data"] : {};
      if (line["type"] !== "assistant/message" || !isObject(data["usage"])) continue;
      const usage = data["usage"];
      const source = isObject(data["source"]) ? data["source"] : {};
      const provider = typeof source["provider"] === "string" ? source["provider"] : "";
      const model = typeof source["model"] === "string" ? source["model"] : "";
      return {
        used:
          num(usage["inputTokens"]) +
          num(usage["cacheReadTokens"]) +
          num(usage["cacheWriteTokens"]) +
          num(usage["outputTokens"]),
        size: contextWindow,
        model: provider && model ? `${provider}/${model}` : model || null,
      };
    }
    return null;
  }
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i]!;
    if (
      agentFamily(agent) === "claude" &&
      line["type"] === "system" &&
      line["subtype"] === "compact_boundary" &&
      isObject(line["compactMetadata"])
    ) {
      const meta = line["compactMetadata"];
      const postTokens = num(meta["postTokens"]);
      const preTokens = num(meta["preTokens"]);
      if (postTokens > 0) {
        return {
          used: postTokens,
          size: Math.max(postTokens, preTokens) > 200_000 ? 1_000_000 : 200_000,
          model: null,
        };
      }
    }
    const message = line["message"] as Json | undefined;
    const usage = message?.["usage"] as Json | undefined;
    if (!usage || !isObject(usage)) continue;
    switch (agentFamily(agent)) {
      case "claude": {
        if (line["type"] !== "assistant") continue;
        const used =
          num(usage["input_tokens"]) +
          num(usage["cache_creation_input_tokens"]) +
          num(usage["cache_read_input_tokens"]) +
          num(usage["output_tokens"]);
        // Claude Code's window: 200K, or 1M once a conversation is past it.
        return { used, size: used > 200_000 ? 1_000_000 : 200_000, model: null };
      }
      case "pi": {
        if (message?.["role"] !== "assistant") continue;
        const used =
          num(usage["input"]) +
          num(usage["cacheRead"]) +
          num(usage["cacheWrite"]) +
          num(usage["output"]);
        const provider = typeof message["provider"] === "string" ? message["provider"] : "";
        const model = typeof message["model"] === "string" ? message["model"] : "";
        return { used, size: 0, model: provider && model ? `${provider}/${model}` : null };
      }
      case "codex":
        // Codex counts in `token_count` events, not on messages.
        break;
      default:
        return null;
    }
  }
  // Codex: the last turn's tokens against the model's window.
  if (agentFamily(agent) === "codex") {
    for (let i = lines.length - 1; i >= 0; i--) {
      const payload = lines[i]!["payload"] as Json | undefined;
      if (payload?.["type"] !== "token_count" || !isObject(payload["info"])) continue;
      const info = payload["info"];
      const last = isObject(info["last_token_usage"]) ? info["last_token_usage"] : {};
      return {
        used: num(last["input_tokens"]) + num(last["output_tokens"]),
        size: num(info["model_context_window"]),
        model: null,
      };
    }
  }
  return null;
}
