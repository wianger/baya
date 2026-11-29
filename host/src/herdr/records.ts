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
import { zstdDecompressSync } from "node:zlib";
import { isObject, type Json } from "../acp/jsonrpc.ts";
import { agyRecord, agyRecordsIn, agySteps, lastWrite } from "./agy.ts";

export type Update = Json;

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
      const buffer = Buffer.alloc(65_536);
      for (let at = 0; at < 4_000_000; at += buffer.length) {
        const got = readSync(fd, buffer, 0, buffer.length, at);
        const chunk = buffer.subarray(0, got).toString("utf8");
        const end = chunk.indexOf("\n");
        first += end < 0 ? chunk : chunk.slice(0, end);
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
  /** A zstd record's last frame, still being written. */
  frame?: Buffer;
}

/** A zstd frame begins with these bytes. */
const ZSTD = Buffer.from([0x28, 0xb5, 0x2f, 0xfd]);

/** [bytes] of whole zstd frames as text; an unfinished last one is kept back. */
function unzstd(bytes: Buffer): { text: string; rest: Buffer } {
  const starts: number[] = [];
  for (let at = bytes.indexOf(ZSTD); at >= 0; at = bytes.indexOf(ZSTD, at + 4)) starts.push(at);
  let text = "";
  for (let i = 0; i < starts.length; i++) {
    const frame = bytes.subarray(starts[i], starts[i + 1] ?? bytes.length);
    try {
      text += zstdDecompressSync(frame).toString("utf8");
    } catch {
      // The newest frame, half written: read again with what follows.
      if (i === starts.length - 1) return { text, rest: Buffer.from(frame) };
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
  if (!read || size < read.bytes) read = { bytes: 0, partial: "", lines: [] };
  if (size > read.bytes) {
    const fd = openSync(path, "r");
    try {
      const buffer = Buffer.alloc(size - read.bytes);
      const got = readSync(fd, buffer, 0, buffer.length, read.bytes);
      read.bytes += got;
      let added = buffer.subarray(0, got).toString("utf8");
      if (path.endsWith(".zstd")) {
        const { text, rest } = unzstd(
          Buffer.concat([read.frame ?? Buffer.alloc(0), buffer.subarray(0, got)]),
        );
        read.frame = rest;
        added = text;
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
  if (agentFamily(agent) === "agy") return { ...fromAgy(path), usage: null };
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
    u["sessionUpdate"] === "user_message_chunk"
      ? String((u["content"] as Json | undefined)?.["text"] ?? "")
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
    const content = typeof line["content"] === "string" ? line["content"] : null;
    if (line["operation"] === "enqueue") {
      if (content !== null) queue.push(content);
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

/** Text the agent's harness wrote for itself: `<task-notification>…`. */
const isSystemText = (text: string) => /^\s*<[a-z][\w-]*[\s>]/u.test(text);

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
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i]!;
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

// ── updates ─────────────────────────────────────────────────────────────

const text = (kind: string, value: string, messageId: string): Update => ({
  sessionUpdate: kind,
  messageId,
  content: { type: "text", text: value },
});

function toolCall(id: string, name: string, input: unknown): Update {
  const args = isObject(input) ? input : {};
  const lower = name.toLowerCase();
  const field = (...keys: string[]) => {
    for (const key of keys) {
      const value = args[key];
      if (typeof value === "string" && value.trim()) return value.trim();
    }
    return null;
  };
  const command = field("command", "cmd");
  const path = field("file_path", "path", "notebook_path");
  const pattern = field("pattern", "query");
  const kind = /bash|shell|exec|command/u.test(lower)
    ? "execute"
    : /^(read|view|cat)/u.test(lower)
      ? "read"
      : /edit|write|patch|multiedit/u.test(lower)
        ? "edit"
        : /grep|glob|search|find/u.test(lower)
          ? "search"
          : /fetch|web/u.test(lower)
            ? "fetch"
            : "other";
  const title =
    kind === "execute" && command
      ? command.split("\n")[0]!
      : path
        ? `${name} ${path}`
        : pattern
          ? `${name} ${pattern}`
          : name;
  return {
    sessionUpdate: "tool_call",
    toolCallId: id,
    title,
    kind,
    status: "in_progress",
    rawInput: args,
    ...(path ? { locations: [{ path }] } : {}),
  };
}

function toolResult(id: string, output: string, failed: boolean): Update {
  return {
    sessionUpdate: "tool_call_update",
    toolCallId: id,
    status: failed ? "failed" : "completed",
    content: output ? [{ type: "content", content: { type: "text", text: output } }] : [],
  };
}

const blocks = (content: unknown): Json[] =>
  Array.isArray(content)
    ? content.filter(isObject)
    : typeof content === "string"
      ? [{ type: "text", text: content }]
      : [];

const plain = (content: unknown): string =>
  blocks(content)
    .map((b) => (typeof b["text"] === "string" ? b["text"] : ""))
    .join("\n");

/** Text a person typed: not a command echo, a hook note or a reminder. */
/**
 * What the person typed, as they typed it: a slash command
 * (`<command-name>/deep-research</command-name>…<command-args>x`) reads
 * `/deep-research x`; the harness's own notes are null.
 */
function personText(value: string): string | null {
  // `!cmd` run in the TUI: the command, as typed; its output isn't said.
  const bash = /^\s*<bash-input>([\s\S]*?)<\/bash-input>/u.exec(value)?.[1]?.trim();
  if (bash) return `! ${bash}`;
  const name = /<command-name>([^<]*)<\/command-name>/u.exec(value)?.[1]?.trim();
  if (name) {
    const args = /<command-args>([\s\S]*?)<\/command-args>/u.exec(value)?.[1]?.trim() ?? "";
    return args ? `${name} ${args}` : name;
  }
  // A paste, wrapped by Claude Code: the pasted words; a photo it took in
  // leaves `[Image #3]` where its path was (the phone shows the photo).
  const unwrapped = value
    .replace(/<\/?pasted_content[^>]*>/gu, "")
    .replace(/\[Image #\d+\]/gu, "")
    .trim();
  const pasted = /<pasted_content/u.test(value);
  return isPersonText(unwrapped) && (pasted || !isSystemText(value)) ? unwrapped : null;
}

function isPersonText(value: string): boolean {
  const t = value.trim();
  return (
    t.length > 0 &&
    !t.startsWith("<command-") &&
    !t.startsWith("<local-command") &&
    !t.startsWith("<system-reminder>") &&
    !t.startsWith("<task-notification>") &&
    !t.startsWith("Caveat:") &&
    !t.startsWith("[Request interrupted")
  );
}

// ── Claude Code ─────────────────────────────────────────────────────────

function fromClaude(lines: Json[]): { updates: Update[]; title: string | null } {
  let title: string | null = null;
  const byId = new Map<string, Json>();
  let last: Json | null = null;
  for (const line of lines) {
    if (line["type"] === "ai-title" && typeof line["aiTitle"] === "string") title = line["aiTitle"];
    if (line["type"] === "custom-title" && typeof line["customTitle"] === "string") {
      title = line["customTitle"];
    }
    if (line["isSidechain"] === true) continue;
    // Every entry with an id is a link in the chain (attachments and
    // system notes sit between messages); only messages are shown.
    if (typeof line["uuid"] === "string") byId.set(line["uuid"], line);
    if (line["type"] === "user" || line["type"] === "assistant") last = line;
  }
  // The live branch: from the newest message back through its parents, so
  // a rewound conversation shows as it now stands.
  const chain: Json[] = [];
  const seen = new Set<Json>();
  for (let at: Json | undefined = last ?? undefined; at && !seen.has(at); ) {
    seen.add(at);
    chain.push(at);
    // A compacted conversation continues from before the summary.
    const parent = at["parentUuid"] ?? at["logicalParentUuid"];
    at = typeof parent === "string" ? byId.get(parent) : undefined;
  }
  chain.reverse();
  const updates: Update[] = [];
  for (const line of chain) {
    // A message sent while the agent worked, taken in mid-turn.
    const queued = line["attachment"];
    if (
      line["type"] === "attachment" &&
      isObject(queued) &&
      queued["type"] === "queued_command" &&
      typeof queued["prompt"] === "string"
    ) {
      const said = personText(queued["prompt"]);
      const id = typeof line["uuid"] === "string" ? line["uuid"] : String(updates.length);
      if (said) updates.push(text("user_message_chunk", said, id));
      continue;
    }
    if (line["type"] !== "user" && line["type"] !== "assistant") continue;
    const message = isObject(line["message"]) ? line["message"] : {};
    const id = typeof line["uuid"] === "string" ? line["uuid"] : String(updates.length);
    if (line["type"] === "user") {
      if (line["isMeta"] === true) continue;
      // What Claude Code answered itself (a command's output) is not said:
      // only the command, which names itself.
      const own =
        typeof message["content"] === "string" ? message["content"] : plain(message["content"]);
      if (line["rowSource"] === "local" && !own.includes("<command-name>")) continue;
      // The summary a compaction left: a mark, not the person's words.
      if (line["isCompactSummary"] === true) {
        updates.push({ sessionUpdate: "compaction_update", compactionId: id, status: "completed" });
        continue;
      }
      for (const block of blocks(message["content"])) {
        if (block["type"] === "tool_result") {
          const out =
            typeof block["content"] === "string" ? block["content"] : plain(block["content"]);
          updates.push(toolResult(String(block["tool_use_id"]), out, block["is_error"] === true));
        } else if (block["type"] === "text" && typeof block["text"] === "string") {
          const said = personText(block["text"]);
          if (said) updates.push(text("user_message_chunk", said, id));
        }
      }
    } else {
      const messageId = typeof message["id"] === "string" ? message["id"] : id;
      for (const block of blocks(message["content"])) {
        if (block["type"] === "text" && typeof block["text"] === "string" && block["text"].trim()) {
          updates.push(text("agent_message_chunk", block["text"], messageId));
        } else if (
          block["type"] === "thinking" &&
          typeof block["thinking"] === "string" &&
          block["thinking"].trim()
        ) {
          updates.push(text("agent_thought_chunk", block["thinking"], `${messageId}:thought`));
        } else if (block["type"] === "tool_use") {
          updates.push(
            toolCall(String(block["id"]), String(block["name"] ?? "tool"), block["input"]),
          );
        }
      }
    }
  }
  return { updates, title };
}

// ── Antigravity (agy) ───────────────────────────────────────────────

/** agy's argument names, as the phone's tool cards read them. */
const AGY_ARGS: Record<string, string> = {
  CommandLine: "command",
  AbsolutePath: "path",
  Path: "path",
  TargetFile: "path",
  Query: "query",
  Pattern: "pattern",
};

function fromAgy(path: string): { updates: Update[]; title: string | null } {
  const updates: Update[] = [];
  let title: string | null = null;
  for (const step of agySteps(path)) {
    switch (step.kind) {
      case "user":
        title ??= step.text.split("\n")[0]!.slice(0, 80);
        updates.push(text("user_message_chunk", step.text, step.id));
        break;
      case "thought":
        updates.push(text("agent_thought_chunk", step.text, step.id));
        break;
      case "reply":
        updates.push(text("agent_message_chunk", step.text, step.id));
        break;
      case "call": {
        const input = isObject(step.input)
          ? Object.fromEntries(
              Object.entries(step.input).map(([key, value]) => [AGY_ARGS[key] ?? key, value]),
            )
          : step.input;
        updates.push(toolCall(step.id, step.name, input));
        break;
      }
      case "result":
        updates.push(toolResult(step.id, step.output, step.failed));
        break;
    }
  }
  return { updates, title };
}

// ── Pi ──────────────────────────────────────────────────────────────────

function fromPi(lines: Json[]): { updates: Update[]; title: string | null } {
  const byId = new Map<string, Json>();
  let last: Json | null = null;
  let title: string | null = null;
  for (const line of lines) {
    if (line["type"] === "session_info" && typeof line["name"] === "string") title = line["name"];
    if (line["type"] !== "message") continue;
    if (typeof line["id"] === "string") byId.set(line["id"], line);
    last = line;
  }
  const chain: Json[] = [];
  const seen = new Set<Json>();
  for (let at: Json | undefined = last ?? undefined; at && !seen.has(at); ) {
    seen.add(at);
    chain.push(at);
    const parent = at["parentId"];
    at = typeof parent === "string" ? byId.get(parent) : undefined;
  }
  chain.reverse();
  const updates: Update[] = [];
  for (const line of chain) {
    const message = isObject(line["message"]) ? line["message"] : {};
    const id = String(line["id"]);
    const role = message["role"];
    if (role === "user") {
      const value = plain(message["content"]);
      if (isPersonText(value)) updates.push(text("user_message_chunk", value, id));
    } else if (role === "assistant") {
      for (const block of blocks(message["content"])) {
        if (block["type"] === "text" && typeof block["text"] === "string" && block["text"].trim()) {
          updates.push(text("agent_message_chunk", block["text"], id));
        } else if (
          block["type"] === "thinking" &&
          typeof block["thinking"] === "string" &&
          block["thinking"].trim()
        ) {
          updates.push(text("agent_thought_chunk", block["thinking"], `${id}:thought`));
        } else if (block["type"] === "toolCall") {
          updates.push(
            toolCall(String(block["id"]), String(block["name"] ?? "tool"), block["arguments"]),
          );
        }
      }
    } else if (role === "toolResult") {
      updates.push(
        toolResult(
          String(message["toolCallId"]),
          plain(message["content"]),
          message["isError"] === true,
        ),
      );
    }
  }
  return { updates, title };
}

// ── Codex ───────────────────────────────────────────────────────────────

function fromCodex(lines: Json[]): { updates: Update[]; title: string | null } {
  const updates: Update[] = [];
  let n = 0;
  for (const line of lines) {
    if (line["type"] !== "response_item") continue;
    const item = isObject(line["payload"]) ? line["payload"] : {};
    const id = typeof item["id"] === "string" ? item["id"] : `codex-${n++}`;
    switch (item["type"]) {
      case "message": {
        const value = blocks(item["content"])
          .map((b) => (typeof b["text"] === "string" ? b["text"] : ""))
          .join("\n");
        if (item["role"] === "user" && isPersonText(value) && !isSystemText(value)) {
          updates.push(text("user_message_chunk", value, id));
        } else if (item["role"] === "assistant" && value.trim()) {
          updates.push(text("agent_message_chunk", value, id));
        }
        break;
      }
      case "reasoning": {
        const summary = blocks(item["summary"])
          .map((b) => (typeof b["text"] === "string" ? b["text"] : ""))
          .join("\n");
        if (summary.trim()) updates.push(text("agent_thought_chunk", summary, id));
        break;
      }
      case "function_call":
      case "custom_tool_call": {
        let input: unknown = item["input"] ?? item["arguments"];
        if (typeof input === "string") {
          try {
            input = JSON.parse(input);
          } catch {
            input = { command: input };
          }
        }
        updates.push(toolCall(String(item["call_id"]), String(item["name"] ?? "tool"), input));
        break;
      }
      case "function_call_output":
      case "custom_tool_call_output": {
        const output = item["output"];
        const value = typeof output === "string" ? output : plain(output);
        updates.push(toolResult(String(item["call_id"]), value, false));
        break;
      }
      default:
    }
  }
  return { updates, title: null };
}

/**
 * DeepSeek's dsh record: `user/message`, `assistant/message` (text,
 * reasoning, tool calls), `tool/result`, `session/title`. Notes dsh writes
 * for itself (approval changes, spliced context) are not the person's words.
 */
function fromDsh(lines: Json[]): { updates: Update[]; title: string | null } {
  let title: string | null = null;
  const updates: Update[] = [];
  for (const line of lines) {
    const data = isObject(line["data"]) ? line["data"] : {};
    switch (line["type"]) {
      case "session/title":
        if (typeof data["title"] === "string") title = data["title"];
        break;
      case "user/message": {
        const source = isObject(data["source"]) ? data["source"]["kind"] : undefined;
        if (source !== undefined && source !== "user") break;
        const id = typeof data["id"] === "string" ? data["id"] : String(line["seq"]);
        for (const block of blocks(data["content"])) {
          if (block["type"] === "text" && typeof block["text"] === "string") {
            updates.push(text("user_message_chunk", block["text"], id));
          }
        }
        break;
      }
      case "assistant/message": {
        const message = isObject(data["message"]) ? data["message"] : {};
        const id = `${String(data["turn"])}:${String(data["step"])}`;
        for (const block of blocks(message["content"])) {
          if (
            block["type"] === "text" &&
            typeof block["text"] === "string" &&
            block["text"].trim()
          ) {
            updates.push(text("agent_message_chunk", block["text"], id));
          } else if (
            block["type"] === "reasoning" &&
            typeof block["text"] === "string" &&
            block["text"].trim()
          ) {
            updates.push(text("agent_thought_chunk", block["text"], `${id}:thought`));
          } else if (block["type"] === "tool-call") {
            let input: unknown = block["arguments"];
            try {
              input = typeof input === "string" ? JSON.parse(input) : input;
            } catch {
              // Arguments that aren't JSON are shown as they are.
            }
            updates.push(toolCall(String(block["id"]), String(block["name"] ?? "tool"), input));
          }
        }
        break;
      }
      case "tool/result": {
        const message = isObject(data["message"]) ? data["message"] : {};
        updates.push(
          toolResult(
            String(message["toolCallId"]),
            plain(message["content"]),
            message["isError"] === true,
          ),
        );
        break;
      }
    }
  }
  return { updates, title };
}
