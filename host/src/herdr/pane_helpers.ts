/**
 * Pure helpers shared by PaneSession: agent display names, persistent image
 * handoff to TUIs, panel screen parsing, context usage extraction, and ids.
 */
import { saveMediaImage } from "./media_store.ts";
import { tokens } from "./models.ts";
import { agentFamily } from "./records.ts";

/** How an agent herdr recognizes is named to a person. */
export function agentLabel(agent: string): string {
  switch (agentFamily(agent)) {
    case "claude":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "pi":
      return "Pi";
    case "dsh":
      return "DeepSeek";
    case "agy":
      return "Antigravity";
    default:
      return agent;
  }
}

/**
 * A photo from the phone, persisted in Baya's content-addressed LRU media
 * cache (`~/.baya/media/<sha256>.<ext>`): a TUI takes text, so the image goes
 * in as its path and remains viewable when scrolling conversation history.
 */
export function imageFile(base64: string, mime: string): string {
  return saveMediaImage(base64, mime);
}

/**
 * What to type for [text]: ending on an `@file` mention, a TUI's file
 * picker is open and would take the Enter that sends it, so a space closes
 * it first.
 */
export function typedPrompt(text: string): string {
  return /(?:^|\s)@\S*$/u.test(text) ? `${text} ` : text;
}

/** Claude Code's commands that open a panel and write nothing to its record. */
const PANELS = new Set(["/usage", "/status", "/stats", "/cost"]);

export function isPanelCommand(agent: string, text: string): boolean {
  return agentFamily(agent) === "claude" && PANELS.has(text.trim().split(/\s+/u)[0] ?? "");
}

/** Colour and cursor codes, as a screen read with them carries. */
const ANSI = new RegExp(`${String.fromCharCode(27)}\\[[0-9;?]*[ -/]*[@-~]`, "gu");
/** Colour codes and window titles. */
const ANSI_ALL = new RegExp(
  `${String.fromCharCode(27)}(?:\\[[0-9;?]*[ -/]*[@-~]|\\][^${String.fromCharCode(7)}]*${String.fromCharCode(7)})`,
  "gu",
);

/** A panel as the screen shows it: its lines, uncoloured, the blank ends cut. */
export function panelText(screen: string): string {
  const lines = screen
    .replace(ANSI_ALL, "")
    .split("\n")
    .map((line) => line.trimEnd());
  // What sits above the panel's top rule (the TUI's banner) isn't it.
  const rule = lines.findIndex((line) => /^\s*[▔─━]{8,}\s*$/u.test(line));
  if (rule >= 0 && rule < 10) lines.splice(0, rule + 1);
  while (lines.length && !lines[0]!.trim()) lines.shift();
  while (lines.length && !lines.at(-1)!.trim()) lines.pop();
  return lines.slice(-40).join("\n");
}

/** A TUI status line's `ctx 33% (349k/1.0m)`: what the context holds. */
export function screenUsage(text: string): { used: number; size: number } | null {
  const plain = text.replace(ANSI, "");
  const m = /ctx\s+\d+%\s*\(([\d.]+[km]?)\s*\/\s*([\d.]+[km]?)\)/iu.exec(plain);
  if (!m) return null;
  const used = tokens(m[1]) ?? 0;
  const size = tokens(m[2]) ?? 0;
  return used > 0 && size > 0 ? { used, size } : null;
}

/** The same words, whatever the spacing and line breaks. */
export const words = (text: string) => text.replace(/\s+/gu, " ").trim();

/** Baya's id for the conversation in [paneId]. */
export const paneSessionId = (paneId: string): string => `herdr-${paneId.replace(":", "-")}`;
