/**
 * Per-agent transcript parsers that turn Claude Code, Antigravity (agy), Pi,
 * Codex and DeepSeek (dsh) disk records into ACP session/update entries.
 */
import { existsSync, readFileSync, statSync } from "node:fs";
import { extname } from "node:path";
import { isObject, type Json } from "../acp/jsonrpc.ts";
import { agySteps } from "./agy.ts";

export type Update = Json;

const BAYA_IMAGE_PATH_LINE =
  /^\s*@?((?:[A-Za-z]:)?[^\s]*?(?:\.baya[\\/](?:media|tmp[\\/]images|uploads)[\\/][^\s]+\.(?:png|jpe?g|webp|gif|heic)))\s*$/iu;

const MIME_BY_EXT: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
};

const MAX_INLINE_IMAGE_BYTES = 2 * 1024 * 1024;
const IMAGE_CACHE_LIMIT = 48;
/** Base64 text kept for user photos, across all cached entries. */
const IMAGE_CACHE_BYTES = 32 * 1024 * 1024;
let imageCacheBytes = 0;
const imageCache = new Map<string, { mtimeMs: number; data: string; mimeType: string }>();

function readCachedUserImage(path: string): { data: string; mimeType: string } | null {
  try {
    if (!existsSync(path)) return null;
    const stat = statSync(path);
    if (!stat.isFile() || stat.size <= 0 || stat.size > MAX_INLINE_IMAGE_BYTES) return null;
    const cached = imageCache.get(path);
    if (cached && cached.mtimeMs === stat.mtimeMs) {
      return { data: cached.data, mimeType: cached.mimeType };
    }
    if (cached) {
      imageCache.delete(path);
      imageCacheBytes -= cached.data.length;
    }
    const mimeType = MIME_BY_EXT[extname(path).toLowerCase()];
    if (!mimeType) return null;
    const data = readFileSync(path).toString("base64");
    imageCache.set(path, { mtimeMs: stat.mtimeMs, data, mimeType });
    imageCacheBytes += data.length;
    while (imageCache.size > IMAGE_CACHE_LIMIT || imageCacheBytes > IMAGE_CACHE_BYTES) {
      const oldest = imageCache.keys().next().value;
      if (oldest === undefined) break;
      const dropped = imageCache.get(oldest);
      imageCache.delete(oldest);
      if (dropped) imageCacheBytes -= dropped.data.length;
    }
    return { data, mimeType };
  } catch {
    return null;
  }
}

/**
 * Turns a user message that includes local Baya uploaded image paths into clean
 * text + inline image `user_message_chunk` updates sharing [messageId], so the
 * mobile chat bubble displays side-by-side image thumbnails instead of raw paths.
 */
export function userMessageUpdates(rawText: string, messageId: string): Update[] {
  const lines = rawText.split(/\r?\n/u);
  const keptLines: string[] = [];
  const images: { data: string; mimeType: string; path: string }[] = [];
  let strippedMissingImage = false;
  for (const line of lines) {
    const match = BAYA_IMAGE_PATH_LINE.exec(line);
    if (match) {
      const loaded = readCachedUserImage(match[1]!);
      if (loaded) {
        images.push({ ...loaded, path: match[1]! });
      } else {
        // Never leak Baya's own expired temp image path back into the chat text,
        // which also prevents PaneDiffState from emitting the path as a phantom delta.
        strippedMissingImage = true;
      }
      continue;
    }
    keptLines.push(line);
  }
  if (images.length === 0 && !strippedMissingImage) {
    return [text("user_message_chunk", rawText, messageId)];
  }
  const updates: Update[] = [];
  const caption = keptLines.join("\n").trim();
  if (caption) {
    updates.push(text("user_message_chunk", caption, messageId));
  }
  for (const img of images) {
    updates.push({
      sessionUpdate: "user_message_chunk",
      messageId,
      content: { type: "image", data: img.data, mimeType: img.mimeType },
      _meta: { baya: { attachmentPath: img.path } },
    });
  }
  return updates;
}

/** Text the agent's harness wrote for itself: `<task-notification>…`. */
const isSystemText = (text: string) => /^\s*<[a-z][\w-]*[\s>]/u.test(text);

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

/**
 * What the person typed, as they typed it: a slash command
 * (`<command-name>/deep-research</command-name>…<command-args>x`) reads
 * `/deep-research x`; the harness's own notes are null.
 */
export function personText(value: string): string | null {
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

export function fromClaude(lines: Json[]): { updates: Update[]; title: string | null } {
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
    const queuedAttachment =
      line["type"] === "attachment" &&
      isObject(line["attachment"]) &&
      line["attachment"]["type"] === "queued_command";
    if (line["type"] === "user" || line["type"] === "assistant" || queuedAttachment) {
      last = line;
    }
  }
  // The live branch: from the newest message back through its parents, so
  // a rewound conversation shows as it now stands.
  const order = new Map(lines.map((line, i) => [line, i]));
  const nextParent = (node: Json): Json | undefined => {
    const direct = node["parentUuid"] ?? node["logicalParentUuid"];
    if (typeof direct === "string") {
      const found = byId.get(direct);
      if (found) return found;
    }
    // Claude Code's `compact_boundary` can point `logicalParentUuid` to an
    // ephemeral/unpersisted node; bridge across compaction via compactMetadata
    // or the nearest preceding uuid-bearing message in the transcript.
    if (node["type"] === "system" && node["subtype"] === "compact_boundary") {
      const meta = isObject(node["compactMetadata"]) ? node["compactMetadata"] : null;
      const seg = meta && isObject(meta["preservedSegment"]) ? meta["preservedSegment"] : null;
      for (const key of ["tailUuid", "headUuid"] as const) {
        const candidate = seg?.[key];
        if (typeof candidate === "string" && byId.has(candidate)) {
          return byId.get(candidate);
        }
      }
      const preserved =
        meta && isObject(meta["preservedMessages"]) ? meta["preservedMessages"] : null;
      const uuids = Array.isArray(preserved?.["uuids"]) ? preserved["uuids"] : [];
      for (let j = uuids.length - 1; j >= 0; j--) {
        const u = uuids[j];
        if (typeof u === "string" && byId.has(u)) return byId.get(u);
      }
      const pos = order.get(node) ?? -1;
      for (let j = pos - 1; j >= 0; j--) {
        const prev = lines[j]!;
        if (
          typeof prev["uuid"] === "string" &&
          (prev["type"] === "user" || prev["type"] === "assistant" || prev["type"] === "system")
        ) {
          return prev;
        }
      }
    }
    return undefined;
  };
  const chain: Json[] = [];
  const seen = new Set<Json>();
  for (let at: Json | undefined = last ?? undefined; at && !seen.has(at); ) {
    seen.add(at);
    chain.push(at);
    at = nextParent(at);
  }
  chain.reverse();
  // A message sent as the agent was stopped ("Send now") is written beside
  // the stopped tool's result, on a branch nothing follows: still said.
  // Any other branch off the live path was taken back: not.
  const parents = new Set<string>();
  const stoppedAt = new Set<string>();
  for (const line of chain) {
    const parent = line["parentUuid"];
    const content = isObject(line["message"]) ? line["message"]["content"] : null;
    if (
      line["type"] === "user" &&
      typeof parent === "string" &&
      blocks(content).some((b) => b["type"] === "tool_result")
    ) {
      stoppedAt.add(parent);
    }
  }
  for (const line of byId.values()) {
    const parent = line["parentUuid"];
    if (typeof parent === "string") parents.add(parent);
  }
  for (const line of byId.values()) {
    const parent = line["parentUuid"];
    if (
      line["type"] === "user" &&
      line["isMeta"] !== true &&
      isObject(line["message"]) &&
      typeof line["message"]["content"] === "string" &&
      typeof parent === "string" &&
      stoppedAt.has(parent) &&
      !seen.has(line) &&
      !parents.has(String(line["uuid"])) &&
      seen.has(byId.get(parent) as Json)
    ) {
      chain.push(line);
    }
  }
  chain.sort((a, b) => (order.get(a) ?? 0) - (order.get(b) ?? 0));
  const updates: Update[] = [];
  for (const line of chain) {
    // A message sent while the agent worked, taken in mid-turn: its words
    // alone, or (with photos) its blocks' words and inline images.
    const queued = line["attachment"];
    if (line["type"] === "attachment" && isObject(queued) && queued["type"] === "queued_command") {
      const prompt = queued["prompt"];
      const said = personText(typeof prompt === "string" ? prompt : plain(prompt));
      const id = typeof line["uuid"] === "string" ? line["uuid"] : String(updates.length);
      if (said) {
        updates.push(...userMessageUpdates(said, id));
      } else {
        // Photo-only queued command: emit inline image blocks so the prompt
        // still clears the queue and displays its photo on replay.
        for (const block of blocks(prompt)) {
          if (block["type"] !== "image") continue;
          const source = isObject(block["source"]) ? block["source"] : block;
          const data = typeof source["data"] === "string" ? source["data"] : "";
          const mimeType =
            typeof source["media_type"] === "string"
              ? source["media_type"]
              : typeof source["mimeType"] === "string"
                ? source["mimeType"]
                : "image/png";
          if (data) {
            updates.push({
              sessionUpdate: "user_message_chunk",
              messageId: id,
              content: { type: "image", data, mimeType },
            });
          }
        }
      }
      continue;
    }
    if (line["type"] !== "user" && line["type"] !== "assistant") continue;
    const message = isObject(line["message"]) ? line["message"] : {};
    const id = typeof line["uuid"] === "string" ? line["uuid"] : String(updates.length);
    if (line["type"] === "user") {
      if (line["isMeta"] === true) continue;
      // What Claude Code answered itself (a command's output) is not said:
      // only the command, which names itself. Check `isCompactSummary` BEFORE
      // filtering `rowSource === "local"` because modern Claude Code tags the
      // compaction summary with `rowSource: "local"`.
      const own =
        typeof message["content"] === "string" ? message["content"] : plain(message["content"]);
      if (line["isCompactSummary"] === true) {
        const trimmedSummary = own.trim();
        updates.push({
          sessionUpdate: "compaction_update",
          compactionId: id,
          status: "completed",
          ...(trimmedSummary ? { summary: [{ type: "text", text: trimmedSummary }] } : {}),
        });
        continue;
      }
      if (line["rowSource"] === "local" && !own.includes("<command-name>")) continue;
      for (const block of blocks(message["content"])) {
        if (block["type"] === "tool_result") {
          const out =
            typeof block["content"] === "string" ? block["content"] : plain(block["content"]);
          updates.push(toolResult(String(block["tool_use_id"]), out, block["is_error"] === true));
        } else if (block["type"] === "text" && typeof block["text"] === "string") {
          const said = personText(block["text"]);
          if (said) updates.push(...userMessageUpdates(said, id));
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
  return { updates: coalesceAdjacentThoughts(updates), title };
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

export function fromAgy(path: string): { updates: Update[]; title: string | null } {
  const updates: Update[] = [];
  let title: string | null = null;
  for (const step of agySteps(path)) {
    switch (step.kind) {
      case "user":
        title ??= step.text.split("\n")[0]!.slice(0, 80);
        updates.push(...userMessageUpdates(step.text, step.id));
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
  return { updates: coalesceAdjacentThoughts(updates), title };
}

// ── Pi ──────────────────────────────────────────────────────────────────

export function fromPi(lines: Json[]): { updates: Update[]; title: string | null } {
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
      if (isPersonText(value)) updates.push(...userMessageUpdates(value, id));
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
  return { updates: coalesceAdjacentThoughts(updates), title };
}

// ── Codex ───────────────────────────────────────────────────────────────

export function fromCodex(lines: Json[]): { updates: Update[]; title: string | null } {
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
          updates.push(...userMessageUpdates(value, id));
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
  return { updates: coalesceAdjacentThoughts(updates), title: null };
}

/**
 * DeepSeek's dsh record: `user/message`, `assistant/message` (text,
 * reasoning, tool calls), `tool/result`, `session/title`. Notes dsh writes
 * for itself (approval changes, spliced context) are not the person's words.
 */
export function fromDsh(lines: Json[]): { updates: Update[]; title: string | null } {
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
            updates.push(...userMessageUpdates(block["text"], id));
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
  return { updates: coalesceAdjacentThoughts(updates), title };
}

/**
 * Merges back-to-back `agent_thought_chunk` updates (with no intervening tool,
 * reply, or user update) into one thought block so multi-step reasoning never
 * displays stacked duplicate "Thought process >" rows.
 */
function coalesceAdjacentThoughts(updates: Update[]): Update[] {
  const out: Update[] = [];
  for (const update of updates) {
    const prev = out.at(-1);
    if (
      update["sessionUpdate"] === "agent_thought_chunk" &&
      prev?.["sessionUpdate"] === "agent_thought_chunk"
    ) {
      const prevContent = prev["content"] as Json | undefined;
      const nextContent = update["content"] as Json | undefined;
      if (typeof prevContent?.["text"] === "string" && typeof nextContent?.["text"] === "string") {
        const left = prevContent["text"].trimEnd();
        const right = nextContent["text"].trimStart();
        if (right && left !== right && !left.endsWith(right)) {
          out[out.length - 1] = {
            ...prev,
            content: { ...prevContent, text: left ? `${left}\n\n${right}` : right },
          };
        }
        continue;
      }
    }
    out.push(update);
  }
  return out;
}
