/**
 * Content-addressed persistent LRU media cache (`~/.baya/media/<sha256>.<ext>`).
 *
 * Replaces ephemeral 24-hour UUID temp images so screenshots remain viewable
 * when scrolling back through conversation history, deduplicates identical
 * uploads, and keeps disk usage strictly bounded via age + byte-budget LRU.
 */
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readdirSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { BAYA_HOME } from "../config.ts";

const MEDIA_EXTENSIONS: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/webp": "webp",
  "image/gif": "gif",
  "image/heic": "heic",
};

export const DEFAULT_MEDIA_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000; // 30 days
export const DEFAULT_MEDIA_MAX_BYTES = 200 * 1024 * 1024; // 200 MiB

export interface MediaStoreOptions {
  bayaHome?: string;
  maxAgeMs?: number;
  maxBytes?: number;
  nowMs?: number;
}

/**
 * Stores a base64-encoded image under `<bayaHome>/media/<sha256[0..24]>.<ext>`,
 * deduplicating identical payloads and pruning entries exceeding [maxAgeMs] or
 * [maxBytes] (least-recently-used first).
 */
export function saveMediaImage(base64: string, mime: string, options?: MediaStoreOptions): string {
  const bayaHome = options?.bayaHome ?? BAYA_HOME;
  const maxAgeMs = options?.maxAgeMs ?? DEFAULT_MEDIA_MAX_AGE_MS;
  const maxBytes = options?.maxBytes ?? DEFAULT_MEDIA_MAX_BYTES;
  const nowMs = options?.nowMs ?? Date.now();

  const dir = join(bayaHome, "media");
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  try {
    chmodSync(dir, 0o700);
  } catch {
    // Windows ignores POSIX directory mode bits.
  }

  const bytes = Buffer.from(base64, "base64");
  const digest = createHash("sha256").update(bytes).digest("hex").slice(0, 24);
  const ext = MEDIA_EXTENSIONS[mime] ?? "png";
  const filename = `${digest}.${ext}`;
  const filePath = join(dir, filename);

  if (existsSync(filePath)) {
    try {
      const stamp = new Date(nowMs);
      utimesSync(filePath, stamp, stamp);
    } catch {
      // Best-effort LRU touch.
    }
  } else {
    writeFileSync(filePath, bytes, { mode: 0o600 });
  }

  pruneMediaDir(dir, filename, nowMs - maxAgeMs, maxBytes);
  return filePath;
}

/** Removes expired entries and evicts least-recently-used files over [maxBytes]. */
export function pruneMediaDir(
  dir: string,
  keepFilename: string | null,
  cutoffMs: number,
  maxBytes: number,
): void {
  const entries: Array<{ name: string; path: string; size: number; mtimeMs: number }> = [];
  let totalBytes = 0;
  try {
    for (const name of readdirSync(dir)) {
      const path = join(dir, name);
      try {
        const st = statSync(path);
        if (!st.isFile()) continue;
        if (name !== keepFilename && st.mtimeMs < cutoffMs) {
          rmSync(path, { force: true });
          continue;
        }
        entries.push({ name, path, size: st.size, mtimeMs: st.mtimeMs });
        totalBytes += st.size;
      } catch {
        // Already removed or unreadable.
      }
    }
  } catch {
    return;
  }

  if (totalBytes <= maxBytes) return;
  entries.sort((a, b) => a.mtimeMs - b.mtimeMs);
  for (const item of entries) {
    if (totalBytes <= maxBytes) break;
    if (item.name === keepFilename) continue;
    try {
      rmSync(item.path, { force: true });
      totalBytes = Math.max(0, totalBytes - item.size);
    } catch {
      // Best-effort eviction.
    }
  }
}
