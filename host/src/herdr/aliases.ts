/**
 * Which Baya session each herdr pane holds, for conversations Baya ran
 * before they moved into herdr: the phone keeps knowing them by the id it
 * always had. Kept in `~/.baya/pane-aliases.json` across restarts.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";

const path = () => join(BAYA_HOME, "pane-aliases.json");
const titlesPath = () => join(BAYA_HOME, "session-titles.json");

function loadMap(file: string): Record<string, string> {
  try {
    if (!existsSync(file)) return {};
    const value: unknown = JSON.parse(readFileSync(file, "utf8"));
    return value && typeof value === "object" ? (value as Record<string, string>) : {};
  } catch {
    return {};
  }
}

let aliases: Record<string, string> | null = null;
let aliasesFile: string | null = null;
let titles: Record<string, string> | null = null;
let titlesFile: string | null = null;

function aliasMap(): Record<string, string> {
  const file = path();
  if (aliases === null || aliasesFile !== file) {
    aliases = loadMap(file);
    aliasesFile = file;
  }
  return aliases;
}

function titleMap(): Record<string, string> {
  const file = titlesPath();
  if (titles === null || titlesFile !== file) {
    titles = loadMap(file);
    titlesFile = file;
  }
  return titles;
}

export function sessionForPane(paneId: string): string | undefined {
  return aliasMap()[paneId];
}

export function setSessionForPane(paneId: string, sessionId: string | null): void {
  const map = aliasMap();
  if (sessionId) map[paneId] = sessionId;
  else delete map[paneId];
  writeFileAtomicSync(path(), JSON.stringify(map), 0o600);
}

export function titleForSession(sessionId: string): string | undefined {
  return titleMap()[sessionId];
}

export function setTitleForSession(sessionId: string, title: string | null): void {
  const map = titleMap();
  if (title) map[sessionId] = title;
  else delete map[sessionId];
  writeFileAtomicSync(titlesPath(), JSON.stringify(map), 0o600);
}

/** What reopens [agent]'s conversation [sessionId] in its TUI, as arguments. */
export function resumeArgs(
  agent: string,
  sessionId: string,
  conversationExists: boolean,
): string[] | null {
  if (
    !sessionId ||
    sessionId.length > 128 ||
    !/^[A-Za-z0-9._-]+$/u.test(sessionId) ||
    sessionId === "." ||
    sessionId === ".." ||
    sessionId.includes("..")
  ) {
    return null;
  }
  switch (agent) {
    case "claude":
      // Nothing said yet: no file to resume, so it starts under that id.
      return conversationExists ? ["--resume", sessionId] : ["--session-id", sessionId];
    case "codex":
      return ["resume", sessionId];
    case "pi":
      // Opens the folder's session with this id, or starts it.
      return ["--session-id", sessionId];
    case "deepseek":
      return conversationExists ? ["--resume", sessionId] : null;
    case "agy":
      return conversationExists ? ["--conversation", sessionId] : null;
    default:
      return null;
  }
}
