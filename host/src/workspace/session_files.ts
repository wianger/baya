import { execFile } from "node:child_process";
import { open, readdir, realpath, stat } from "node:fs/promises";
import { basename, dirname, isAbsolute, join, relative, sep } from "node:path";
import { promisify } from "node:util";
import { writeFileAtomicSync } from "../atomic_file.ts";
import type {
  FileGrepMatch,
  FileGrepResult,
  FileSearchEntry,
  FileSearchResult,
  SessionDirectory,
  SessionFileContent,
  SessionFileEntry,
} from "./types.ts";

const exec = promisify(execFile);
const SEARCH_TIMEOUT_MS = 8_000;
const MAX_SEARCH_BUFFER = 4 * 1024 * 1024;
const IGNORED_DIRS = new Set([".git", "node_modules", "build", "dist", ".dart_tool", ".gradle"]);

const MAX_ENTRIES = 500;
const MAX_FILE_BYTES = 256 * 1024;
const MAX_PATH_LENGTH = 4096;

function validatePath(input: string | undefined): string {
  if (
    input !== undefined &&
    (typeof input !== "string" || input.length > MAX_PATH_LENGTH || input.includes("\0"))
  ) {
    throw new Error("Invalid file path.");
  }
  return input?.trim() || "";
}

function isInside(root: string, candidate: string): boolean {
  const rel = relative(root, candidate);
  return rel === "" || (rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel));
}

async function resolveRoot(cwd: string): Promise<string> {
  const root = await realpath(cwd);
  if (!(await stat(root)).isDirectory()) {
    throw new Error("The session directory is unavailable.");
  }
  return root;
}

async function resolveInside(root: string, input?: string): Promise<string> {
  const requestPath = validatePath(input);
  if (requestPath && !isAbsolute(requestPath)) {
    throw new Error("Use a path inside this session directory.");
  }
  const candidate = await realpath(requestPath || root);
  if (!isInside(root, candidate)) {
    throw new Error("That path is outside this session directory.");
  }
  return candidate;
}

function compareEntries(left: SessionFileEntry, right: SessionFileEntry): number {
  if (left.type !== right.type) return left.type === "directory" ? -1 : 1;
  return left.name.localeCompare(right.name, undefined, {
    numeric: true,
    sensitivity: "base",
  });
}

export async function browseSessionFiles(
  cwd: string,
  input?: string,
  showHidden = false,
): Promise<SessionDirectory> {
  const root = await resolveRoot(cwd);
  const path = await resolveInside(root, input);
  if (!(await stat(path)).isDirectory()) {
    throw new Error("Choose a directory, not a file.");
  }

  const entries: SessionFileEntry[] = [];
  const directoryEntries = await readdir(path, { withFileTypes: true });
  for (const entry of directoryEntries) {
    if (!showHidden && entry.name.startsWith(".")) continue;
    if (entries.length >= MAX_ENTRIES) break;
    const entryPath = `${path}${path.endsWith(sep) ? "" : sep}${entry.name}`;
    try {
      const canonical = await realpath(entryPath);
      if (!isInside(root, canonical)) continue;
      const info = await stat(canonical);
      if (info.isDirectory()) {
        entries.push({
          name: entry.name,
          path: canonical,
          type: "directory",
          size: null,
          modifiedAt: Math.round(info.mtimeMs),
        });
      } else if (info.isFile()) {
        entries.push({
          name: entry.name,
          path: canonical,
          type: "file",
          size: info.size,
          modifiedAt: Math.round(info.mtimeMs),
        });
      }
    } catch {
      // Ignore dangling links and entries that disappear during the read.
    }
  }
  entries.sort(compareEntries);
  const parent = path === root ? null : path.slice(0, Math.max(path.lastIndexOf(sep), 0)) || null;
  return {
    root,
    path,
    parent,
    entries,
    truncated: directoryEntries.length > MAX_ENTRIES,
  };
}

export async function readSessionFile(cwd: string, input: string): Promise<SessionFileContent> {
  const requestPath = validatePath(input);
  if (!requestPath) throw new Error("Choose a file to open.");
  const root = await resolveRoot(cwd);
  const path = await resolveInside(root, requestPath);
  const info = await stat(path);
  if (!info.isFile()) throw new Error("Choose a file, not a directory.");

  const length = Math.min(info.size, MAX_FILE_BYTES);
  const buffer = Buffer.alloc(length);
  const handle = await open(path, "r");
  try {
    if (length > 0) await handle.read(buffer, 0, length, 0);
  } finally {
    await handle.close();
  }
  const binary = buffer.includes(0);
  return {
    name: path.slice(path.lastIndexOf(sep) + 1),
    path,
    size: info.size,
    modifiedAt: Math.round(info.mtimeMs),
    content: binary ? null : buffer.toString("utf8"),
    binary,
    truncated: info.size > MAX_FILE_BYTES,
  };
}

/** Writes UTF-8 text atomically to an existing or new file inside [cwd]. */
export async function writeSessionFile(
  cwd: string,
  input: string,
  content: string,
  expectedModifiedAt?: number,
): Promise<SessionFileContent> {
  const requestPath = validatePath(input);
  if (!requestPath) throw new Error("Choose a file to save.");
  if (!isAbsolute(requestPath)) {
    throw new Error("Use a path inside this session directory.");
  }
  const bytes = Buffer.byteLength(content, "utf8");
  if (bytes > MAX_FILE_BYTES) {
    throw new Error("File content exceeds the 256 KiB inline edit limit.");
  }
  const root = await resolveRoot(cwd);
  let target: string;
  try {
    target = await resolveInside(root, requestPath);
    const info = await stat(target);
    if (!info.isFile()) throw new Error("Choose a file, not a directory.");
    if (
      expectedModifiedAt !== undefined &&
      Math.abs(Math.round(info.mtimeMs) - expectedModifiedAt) > 1000
    ) {
      throw new Error("This file changed on disk since it was opened; refresh before saving.");
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") throw error;
    const parent = await resolveInside(root, dirname(requestPath));
    target = join(parent, basename(requestPath));
    if (!isInside(root, target)) {
      throw new Error("That path is outside this session directory.");
    }
  }
  writeFileAtomicSync(target, content);
  return readSessionFile(cwd, target);
}

async function listWorkspaceRelativeFiles(root: string): Promise<string[]> {
  for (const [cmd, args] of [
    ["rg", ["--files", "--color", "never"]],
    ["git", ["ls-files", "--cached", "--others", "--exclude-standard"]],
  ] as const) {
    try {
      const { stdout } = await exec(cmd, args, {
        cwd: root,
        timeout: SEARCH_TIMEOUT_MS,
        maxBuffer: MAX_SEARCH_BUFFER,
        windowsHide: true,
        encoding: "utf8",
      });
      return stdout
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter(Boolean);
    } catch {
      // Fall through to the next file-listing strategy.
    }
  }
  const collected: string[] = [];
  const walk = async (dir: string, relPrefix: string): Promise<void> => {
    if (collected.length >= 10_000) return;
    const items = await readdir(dir, { withFileTypes: true }).catch(() => []);
    for (const item of items) {
      if (collected.length >= 10_000) break;
      if (item.isDirectory()) {
        if (IGNORED_DIRS.has(item.name)) continue;
        await walk(join(dir, item.name), relPrefix ? `${relPrefix}/${item.name}` : item.name);
      } else if (item.isFile()) {
        collected.push(relPrefix ? `${relPrefix}/${item.name}` : item.name);
      }
    }
  };
  await walk(root, "");
  return collected;
}

/** Fast workspace file-name search using `rg --files` / `git ls-files` / walk fallback. */
export async function searchSessionFiles(
  cwd: string,
  query: string,
  limit = 100,
): Promise<FileSearchResult> {
  const root = await resolveRoot(cwd);
  const needle = query.trim().toLowerCase();
  const max = Math.max(1, Math.min(200, Math.floor(limit)));
  const all = await listWorkspaceRelativeFiles(root);
  const scored: Array<{ score: number; entry: FileSearchEntry }> = [];
  for (const rel of all) {
    const normalized = rel.replace(/\\/gu, "/");
    const lower = normalized.toLowerCase();
    const base = basename(normalized).toLowerCase();
    let score = 0;
    if (!needle) {
      score = 1;
    } else if (base === needle) {
      score = 100;
    } else if (base.startsWith(needle)) {
      score = 80;
    } else if (base.includes(needle)) {
      score = 60;
    } else if (lower.includes(needle)) {
      score = 40;
    } else {
      continue;
    }
    scored.push({
      score,
      entry: {
        name: basename(normalized),
        path: join(root, normalized),
        relativePath: normalized,
      },
    });
  }
  scored.sort(
    (a, b) =>
      b.score - a.score ||
      a.entry.relativePath.length - b.entry.relativePath.length ||
      a.entry.relativePath.localeCompare(b.entry.relativePath),
  );
  return {
    root,
    query: query.trim(),
    files: scored.slice(0, max).map((s) => s.entry),
    truncated: scored.length > max,
  };
}

/** Workspace-wide case-insensitive text search using `rg --json` or `git grep`. */
export async function grepSessionFiles(
  cwd: string,
  query: string,
  limit = 120,
): Promise<FileGrepResult> {
  const root = await resolveRoot(cwd);
  const needle = query.trim();
  const max = Math.max(1, Math.min(250, Math.floor(limit)));
  if (!needle) return { root, query: "", matches: [], truncated: false };

  const matches: FileGrepMatch[] = [];
  let truncated = false;

  try {
    const { stdout } = await exec(
      "rg",
      [
        "--json",
        "--fixed-strings",
        "--ignore-case",
        "--max-count",
        "5",
        "--max-filesize",
        "512K",
        "--",
        needle,
        ".",
      ],
      {
        cwd: root,
        timeout: SEARCH_TIMEOUT_MS,
        maxBuffer: MAX_SEARCH_BUFFER,
        windowsHide: true,
        encoding: "utf8",
      },
    ).catch((error: { code?: number; stdout?: string }) => {
      // rg exits 1 when no matches are found.
      if (error.code === 1) return { stdout: error.stdout ?? "" };
      throw error;
    });

    for (const line of stdout.split(/\r?\n/u)) {
      if (!line.trim()) continue;
      let parsed: Record<string, unknown>;
      try {
        parsed = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      if (parsed["type"] !== "match") continue;
      const data = parsed["data"] as Record<string, unknown> | undefined;
      const rel = String((data?.["path"] as Record<string, unknown> | undefined)?.["text"] ?? "")
        .replace(/\\/gu, "/")
        .replace(/^\.\//u, "");
      const lineNum = Number(data?.["line_number"] ?? 0);
      const rawText = String(
        (data?.["lines"] as Record<string, unknown> | undefined)?.["text"] ?? "",
      )
        .replace(/\r?\n$/u, "")
        .slice(0, 240);
      const submatches = Array.isArray(data?.["submatches"])
        ? (data["submatches"] as Array<Record<string, unknown>>)
        : [];
      const column = Number(submatches[0]?.["start"] ?? 0) + 1;
      if (!rel || lineNum <= 0) continue;
      if (matches.length >= max) {
        truncated = true;
        break;
      }
      matches.push({
        path: join(root, rel),
        relativePath: rel,
        line: lineNum,
        column,
        text: rawText,
      });
    }
    return { root, query: needle, matches, truncated };
  } catch {
    // Fallback to `git grep` when ripgrep is not installed.
  }

  try {
    const { stdout } = await exec("git", ["grep", "-n", "-I", "-i", "-F", "--", needle], {
      cwd: root,
      timeout: SEARCH_TIMEOUT_MS,
      maxBuffer: MAX_SEARCH_BUFFER,
      windowsHide: true,
      encoding: "utf8",
    }).catch((error: { code?: number; stdout?: string }) => {
      if (error.code === 1) return { stdout: error.stdout ?? "" };
      throw error;
    });
    for (const row of stdout.split(/\r?\n/u)) {
      if (!row) continue;
      const first = row.indexOf(":");
      const second = first >= 0 ? row.indexOf(":", first + 1) : -1;
      if (first < 0 || second < 0) continue;
      const rel = row.slice(0, first).replace(/\\/gu, "/");
      const lineNum = Number(row.slice(first + 1, second));
      const text = row.slice(second + 1).slice(0, 240);
      if (!rel || !Number.isFinite(lineNum) || lineNum <= 0) continue;
      if (matches.length >= max) {
        truncated = true;
        break;
      }
      matches.push({
        path: join(root, rel),
        relativePath: rel,
        line: lineNum,
        column: 1,
        text,
      });
    }
    return { root, query: needle, matches, truncated };
  } catch {
    // Neither rg nor git grep available in this folder: fall back to pure-Node scan.
  }

  const lowerNeedle = needle.toLowerCase();
  const relFiles = await listWorkspaceRelativeFiles(root);
  for (const rel of relFiles) {
    if (matches.length >= max) {
      truncated = true;
      break;
    }
    const full = join(root, rel);
    try {
      const info = await stat(full);
      if (!info.isFile() || info.size === 0 || info.size > MAX_FILE_BYTES) continue;
      const buf = Buffer.alloc(info.size);
      const handle = await open(full, "r");
      try {
        await handle.read(buf, 0, info.size, 0);
      } finally {
        await handle.close();
      }
      if (buf.includes(0)) continue;
      const lines = buf.toString("utf8").split(/\r?\n/u);
      let fileHits = 0;
      for (let i = 0; i < lines.length; i++) {
        const lineText = lines[i]!;
        const colIdx = lineText.toLowerCase().indexOf(lowerNeedle);
        if (colIdx < 0) continue;
        if (matches.length >= max) {
          truncated = true;
          break;
        }
        matches.push({
          path: full,
          relativePath: rel.replace(/\\/gu, "/"),
          line: i + 1,
          column: colIdx + 1,
          text: lineText.slice(0, 240),
        });
        fileHits++;
        if (fileHits >= 5) break;
      }
    } catch {
      // Skip unreadable files.
    }
  }

  return { root, query: needle, matches, truncated };
}
