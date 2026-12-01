/**
 * Pure transcript deduplication, incremental delta diffing, queue matching,
 * file-stamp checking, and resume cursor parsing for [PaneSession].
 */
import { createHash } from "node:crypto";
import { statSync } from "node:fs";
import type { Json } from "../acp/jsonrpc.ts";
import { BAYA_META } from "../acp/schema.ts";
import { piContext } from "./models.ts";
import { words } from "./pane_helpers.ts";
import type { RecordUsage, Update } from "./records.ts";

/** Updates kept per session for a phone that comes back (PROTOCOL: 4,000). */
export const REPLAY_LIMIT = 4_000;

/** Confirmed prompt receipts kept for retries, per session. */
export const RECEIPT_LIMIT = 512;

/** Dedupe caches kept per session; dynamically sized above active record length so scanning from 0 never thrashes. */
export const SHOWN_LIMIT = 4_000;
export const SENT_TEXT_LIMIT = 4_000;

/** Compact SHA-256 digest for non-text update deduplication (avoids retaining huge tool/image JSON). */
export function updateDigest(update: Update): string {
  return createHash("sha256").update(JSON.stringify(update)).digest("base64url");
}

/** Drops the oldest entries of a Map/Set once it grows past [limit]. */
export function trimOldest(container: Map<unknown, unknown> | Set<unknown>, limit: number): void {
  while (container.size > limit) {
    const oldest = container.keys().next().value;
    if (oldest === undefined) return;
    container.delete(oldest);
  }
}

export function parseResume(value: unknown): { epoch: string; seq: number } | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const point = value as Json;
  const epoch = point["epoch"];
  const seq = point["seq"];
  return typeof epoch === "string" &&
    typeof seq === "number" &&
    Number.isSafeInteger(seq) &&
    seq >= 0
    ? { epoch, seq }
    : null;
}

export function recordStamp(path: string): string {
  const part = (file: string) => {
    try {
      const info = statSync(file);
      return `${info.size}:${info.mtimeMs}`;
    } catch {
      return "-";
    }
  };
  return `${part(path)}|${part(`${path}-wal`)}`;
}

export function usageUpdateOf(usage: RecordUsage | null): Update | null {
  if (!usage || usage.used <= 0) return null;
  const size = usage.size || piContext(usage.model);
  if (!size) return null;
  return { sessionUpdate: "usage_update", used: usage.used, size } as Update;
}

export function extractTextKey(
  update: Update,
  counts: Map<string, number>,
): { key: string; text: string; content: Json } | null {
  const kind = update["sessionUpdate"];
  if (
    kind !== "user_message_chunk" &&
    kind !== "agent_message_chunk" &&
    kind !== "agent_thought_chunk"
  ) {
    return null;
  }
  const id = update["messageId"];
  const content = update["content"] as Json | undefined;
  if (typeof id !== "string" || !id || !content || typeof content["text"] !== "string") {
    return null;
  }
  const base = `${kind}:${id}`;
  const idx = counts.get(base) ?? 0;
  counts.set(base, idx + 1);
  return { key: `${base}#${idx}`, text: content["text"], content };
}

export interface QueuedPromptEntry {
  id: string;
  text: string;
  images: string[];
  after: number;
}

const stripAttachmentLines = (raw: string) =>
  raw
    .split(/\r?\n/u)
    .filter(
      (line) =>
        !/^\s*@?(?:[A-Za-z]:)?[^\s]*?(?:\.baya[\\/](?:tmp[\\/]images|uploads)[\\/][^\s]+\.(?:png|jpe?g|webp|gif|heic))\s*$/iu.test(
          line,
        ),
    )
    .join("\n");

const userChunkText = (u: Update): string | null => {
  const content = u["content"] as Json | undefined;
  return u["sessionUpdate"] === "user_message_chunk" && typeof content?.["text"] === "string"
    ? content["text"]
    : null;
};

/** Removes locally queued prompts once their words or images appear in the agent's transcript record. */
export function filterRemainingQueued<T extends QueuedPromptEntry>(
  queued: T[],
  updates: Update[],
): T[] {
  return queued.filter((q) => {
    const target = words(q.text);
    const targetStripped = words(stripAttachmentLines(q.text));
    if (!target && !targetStripped) return false;
    const from = Math.max(0, Math.min(q.after, updates.length) - 2);
    const tail = updates.slice(from);
    const typedLines = q.text.split(/\r?\n/u).map((line) => line.trim().replace(/^@/u, ""));
    return !tail.some((u, index) => {
      const content = u["content"] as Json | undefined;
      if (u["sessionUpdate"] === "user_message_chunk" && content?.["type"] === "image") {
        const meta = (u["_meta"] as Json | undefined)?.[BAYA_META] as Json | undefined;
        const path = meta?.["attachmentPath"];
        if (typeof path === "string") return typedLines.includes(path);
        return (
          from + index >= q.after &&
          typeof content["data"] === "string" &&
          q.images.includes(content["data"])
        );
      }
      const raw = userChunkText(u);
      if (raw === null) return false;
      const text = words(raw);
      const stripped = words(stripAttachmentLines(raw));
      return (
        (targetStripped === "" && typedLines.includes(raw.trim().replace(/^@/u, ""))) ||
        (target !== "" && (text === target || text.includes(target))) ||
        (targetStripped !== "" &&
          (stripped === targetStripped || stripped.includes(targetStripped)))
      );
    });
  });
}
