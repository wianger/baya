/**
 * Reads the user's desktop Ghostty terminal color theme (`background`,
 * `foreground`, `cursor-color`, and `palette = N=#RRGGBB`) so the mobile
 * terminal can match the computer's colors 1:1.
 */
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

export interface TerminalTheme {
  background?: string;
  foreground?: string;
  cursor?: string;
  /** Sparse map of ANSI palette index (0..255) -> `#RRGGBB`. */
  palette: Record<string, string>;
  source: string;
}

const HEX_COLOR = /^#?([0-9a-fA-F]{6})$/u;

function normalizeHex(raw: string): string | null {
  const m = HEX_COLOR.exec(raw.trim().replace(/^["']|["']$/gu, ""));
  return m ? `#${m[1]!.toUpperCase()}` : null;
}

/** Parses Ghostty config syntax into a [TerminalTheme] (or null if no colors set). */
export function parseGhosttyTheme(content: string, source: string): TerminalTheme | null {
  let background: string | undefined;
  let foreground: string | undefined;
  let cursor: string | undefined;
  const palette: Record<string, string> = {};

  for (const rawLine of content.split(/\r?\n/u)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    const key = line.slice(0, eq).trim();
    const val = line.slice(eq + 1).trim();
    if (key === "background") {
      const hex = normalizeHex(val);
      if (hex) background = hex;
    } else if (key === "foreground") {
      const hex = normalizeHex(val);
      if (hex) foreground = hex;
    } else if (key === "cursor-color") {
      const hex = normalizeHex(val);
      if (hex) cursor = hex;
    } else if (key === "palette") {
      const palEq = val.indexOf("=");
      if (palEq <= 0) continue;
      const idx = Number(val.slice(0, palEq).trim());
      const hex = normalizeHex(val.slice(palEq + 1));
      if (Number.isInteger(idx) && idx >= 0 && idx <= 255 && hex) {
        palette[String(idx)] = hex;
      }
    }
  }

  if (!background && !foreground && !cursor && Object.keys(palette).length === 0) {
    return null;
  }
  return {
    ...(background ? { background } : {}),
    ...(foreground ? { foreground } : {}),
    ...(cursor ? { cursor } : {}),
    palette,
    source,
  };
}

/** Candidate Ghostty configuration file paths for the current OS. */
export function ghosttyConfigPaths(): string[] {
  const home = homedir();
  const xdg = process.env["XDG_CONFIG_HOME"]?.trim() || join(home, ".config");
  const paths = [join(xdg, "ghostty", "config")];
  if (process.platform === "darwin") {
    paths.push(join(home, "Library", "Application Support", "com.mitchellh.ghostty", "config"));
  }
  if (process.platform === "win32") {
    const appData = process.env["APPDATA"]?.trim();
    if (appData) paths.push(join(appData, "ghostty", "config"));
  }
  return paths;
}

/** Reads the first Ghostty config containing explicit colors, or null. */
export function readDesktopTerminalTheme(paths = ghosttyConfigPaths()): TerminalTheme | null {
  for (const path of paths) {
    if (!existsSync(path)) continue;
    try {
      const parsed = parseGhosttyTheme(readFileSync(path, "utf8"), path);
      if (parsed) return parsed;
    } catch {
      // Unreadable file: try next candidate.
    }
  }
  return null;
}
