/**
 * The herdr-app window (herdr's desktop app): spaces, tabs and panes over
 * herdr-core's terminals. A terminal labelled `herdr.space=<id>` shows up in
 * that space, so Baya starts each agent with herdr-core and the label, and
 * the person sees it in the window. Reads and keys go through herdr-core.
 */
import { execFile } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import { folderName } from "../session/registry.ts";
import { findExecutable } from "../workspace/directories.ts";
import { herdrApp, type PaneAgent, type PaneHost } from "./app.ts";
import { type HerdrCore, herdr } from "./core.ts";
import { mirrorFor } from "./mirrors.ts";

/** Labels Baya puts on the terminals it starts. */
const AGENT = "baya.agent";
const AGENT_SESSION = "baya.agent_session";
const SPACE = "herdr.space";
/** The session's name on its terminal, for the phone's terminal list. */
const TITLE_LABEL = "baya.title";
/** The phone workspace it was started in: its group, whatever the window calls it. */
const WORKSPACE = "baya.space";

/** Agents that take their conversation's id at start. */
const PRESET_ID = new Set(["claude", "pi"]);

const sameFolder = (a: string, b: string) => {
  const norm = (p: string) => p.replace(/[\\/]+$/u, "").toLowerCase();
  return norm(a) === norm(b);
};

/** One word for a shell line, safely quoted against shell metacharacters. */
const quote = (word: string) => {
  if (/[\0\r\n]/u.test(word)) {
    throw new Error("Terminal command argument contains control characters.");
  }
  if (/^[\w./:=@-]+$/u.test(word)) return word;
  if (process.platform === "win32") {
    if (/[&|<>^%!"]/u.test(word)) {
      return word.replace(/([&|<>^%!()"\s])/gu, "^$1");
    }
    return `"${word}"`;
  }
  return `'${word.replace(/'/gu, "'\\''")}'`;
};

interface SpaceInfo {
  id: string;
  name: string;
  folder: string;
}

/** Shells that never count as coding agents on their own. */
const SHELL_NAMES = new Set([
  "sh",
  "bash",
  "zsh",
  "fish",
  "nu",
  "nushell",
  "dash",
  "ash",
  "pwsh",
  "powershell",
  "cmd",
  "cmd.exe",
]);

/** Extracts workspace and tab names from herdr-core's `where` label (`baya / tab 5`). */
function parseWhere(where: string | undefined): { workspace?: string; tab?: string } {
  if (!where) return {};
  const parts = where
    .split("/")
    .map((part) => part.trim())
    .filter(Boolean);
  if (parts.length === 0) return {};
  return {
    ...(parts[0] ? { workspace: parts[0] } : {}),
    ...(parts[1] ? { tab: parts.slice(1).join(" / ") } : {}),
  };
}

/**
 * Each space's id by its name: from Herdr App's own list where this
 * computer can read it, else from terminals that carry both a space and a
 * `where` naming it.
 */
export function namedSpaces(terminals: Json[], spaces: SpaceInfo[]): Map<string, string> {
  const named = new Map<string, string>();
  for (const terminal of terminals) {
    const labels = (terminal["labels"] as Record<string, string> | undefined) ?? {};
    const name = parseWhere(labels["where"]).workspace?.toLowerCase();
    if (name && labels[SPACE] && !named.has(name)) named.set(name, labels[SPACE]);
  }
  for (const space of spaces) if (space.name) named.set(space.name.toLowerCase(), space.id);
  return named;
}

/**
 * Infers a coding agent name from a live terminal's foreground process when
 * `status.app` has not been reported yet (e.g. an agent just launched inside
 * a plain shell tab in Herdr App).
 */
function inferAgentFromForeground(foreground: Json | undefined): string {
  if (!foreground) return "";
  const rawName = typeof foreground["name"] === "string" ? foreground["name"].trim() : "";
  const argv = Array.isArray(foreground["argv"])
    ? foreground["argv"].filter((x): x is string => typeof x === "string")
    : [];
  const candidates = [rawName, ...argv.slice(0, 3).map((arg) => arg.split(/[\\/]/u).pop() ?? arg)]
    .map((s) => s.toLowerCase().replace(/\.exe$/u, ""))
    .filter(Boolean);

  for (const token of candidates) {
    if (SHELL_NAMES.has(token)) continue;
    if (token === "claude" || token === "claude-code") return "claude-code";
    if (token === "codex" || token === "codex-acp") return "codex";
    if (token === "dsh" || token === "dsh-tui" || token === "dst") return "dsh-tui";
    if (token === "pi" || token === "pi-acp") return "pi";
    if (token === "agy" || token === "antigravity" || token === "antigravity-cli") {
      return "antigravity";
    }
  }
  return "";
}

export class HerdrWindow implements PaneHost {
  readonly inWindow = true;

  private readonly core: HerdrCore;
  private readonly readSpaces: () => Promise<SpaceInfo[]>;
  private spaces: { at: number; list: SpaceInfo[] } = { at: 0, list: [] };

  constructor(core: HerdrCore = herdr, readSpaces = windowLs) {
    this.core = core;
    this.readSpaces = readSpaces;
  }

  async available(): Promise<boolean> {
    return this.core.available();
  }

  async prepare(): Promise<void> {}

  async agents(): Promise<PaneAgent[]> {
    return (await this.list()).agents;
  }

  async list(): Promise<{ agents: PaneAgent[]; workspaces: string[] }> {
    const listed = await this.core.call("terminal.list", {});
    const terminals = (listed["terminals"] as Json[] | undefined) ?? [];
    const spaces = await this.spaceList();
    const spaceNamed = namedSpaces(terminals, spaces);
    const agents = terminals.flatMap((terminal): PaneAgent[] => {
      const labels = (terminal["labels"] as Record<string, string> | undefined) ?? {};
      const foreground = terminal["foreground"] as Json | undefined;
      const status = terminal["status"] as Json | null | undefined;
      const agent =
        labels[AGENT] ??
        (typeof status?.["app"] === "string" && status["app"].trim() ? status["app"].trim() : "") ??
        inferAgentFromForeground(foreground);
      const resolvedAgent = agent || inferAgentFromForeground(foreground);
      // Any live herdr-core terminal running an agent (whether started by Baya,
      // Herdr App with `herdr.space`, or a fresh Herdr App tab with `where`).
      if (!resolvedAgent || terminal["state"] !== "live") return [];
      // Baya's own short look at an agent's limits: not a session.
      if (labels["baya.probe"]) return [];
      const cwd = String(foreground?.["cwd"] ?? terminal["cwd"] ?? "");
      const parsedWhere = parseWhere(labels["where"]);
      // A newer Herdr App tab names only its space (`where`): the space of
      // that name, so its terminals sit with the others there.
      const named = parsedWhere.workspace?.toLowerCase();
      const space =
        labels[SPACE] ||
        (named ? spaceNamed.get(named) : undefined) ||
        (named ? `where-${createHash("sha256").update(named).digest("hex").slice(0, 12)}` : "");
      if (!space) return [];
      const state = String(status?.["state"] ?? "unknown");
      const session = labels[AGENT_SESSION];
      const blockedKind =
        typeof status?.["kind"] === "string" && status["kind"].trim()
          ? status["kind"].trim()
          : undefined;
      const blockedMessage =
        typeof status?.["msg"] === "string" && status["msg"].trim()
          ? status["msg"].trim()
          : undefined;
      return [
        {
          paneId: String(terminal["address"]),
          tabId: labels["herdr.tab"] ?? parsedWhere.tab ?? "",
          workspaceId: space,
          agent: resolvedAgent,
          status: (["idle", "working", "blocked", "done"].includes(state)
            ? state
            : state === "error"
              ? "idle"
              : "unknown") as PaneAgent["status"],
          cwd,
          title: String(terminal["title"] ?? ""),
          workspace:
            labels[WORKSPACE] ||
            spaces.find((s) => s.id === space)?.name ||
            parsedWhere.workspace ||
            folderName(cwd),
          session: session ? { kind: "id", value: session } : null,
          ...(blockedKind ? { blockedKind } : {}),
          ...(blockedMessage ? { blockedMessage } : {}),
          ...(typeof terminal["created_ms"] === "number"
            ? { createdAt: terminal["created_ms"] }
            : {}),
          ...(typeof terminal["turn"] === "number" ? { turn: terminal["turn"] } : {}),
          ours: labels[AGENT] !== undefined,
        },
      ];
    });
    return { agents, workspaces: spaces.map((space) => space.name) };
  }

  prompt(paneId: string, text: string): Promise<Json> {
    return this.core.call("terminal.send", { terminal: paneId, text });
  }

  async size(paneId: string): Promise<{ cols: number; rows: number } | null> {
    const terminal = await this.terminal(paneId).catch(() => null);
    const cols = Number(terminal?.["cols"]);
    const rows = Number(terminal?.["rows"]);
    return cols > 0 && rows > 0 ? { cols, rows } : null;
  }

  sendKeys(paneId: string, keys: string[]): Promise<Json> {
    return this.core.call("terminal.keys", { terminal: paneId, keys });
  }

  sendText(paneId: string, text: string): Promise<Json> {
    const normalized = text.replace(/\r\n/gu, "\n");
    const keys = [...normalized].map((c) => {
      if (c === " ") return "space";
      if (c === "\n" || c === "\r") return "enter";
      if (c === "\t") return "tab";
      return c;
    });
    return this.core.call("terminal.keys", { terminal: paneId, keys });
  }

  async screen(paneId: string): Promise<{ text: string; rows: number }> {
    // herdr-core reads text alone; the tab mirroring it in herdr's TUI
    // shows the same screen with its colours.
    const mirror = mirrorFor(paneId);
    if (mirror) {
      const coloured = await herdrApp.screen(mirror).catch(() => null);
      if (coloured?.text.trim()) return coloured;
    }
    const read = await this.core.call("terminal.read", { terminal: paneId, lines: 0 });
    const text = String(read["text"] ?? "");
    return { text, rows: text.split("\n").length };
  }

  /** Ends its program and removes the terminal: its pane leaves the window. */
  async close(paneId: string): Promise<void> {
    await this.core.call("terminal.kill", { terminal: paneId }).catch(() => {});
    await this.core.call("terminal.rm", { terminal: paneId });
  }

  /** Syncs a session rename from Baya into Herdr App's tab/pane and any Herdr TUI mirror tab. */
  async rename(paneId: string, title: string): Promise<void> {
    const clean = title.trim();
    // The phone names the terminal as its session (none: its own title).
    await this.core
      .call("terminal.label", { terminal: paneId, labels: { [TITLE_LABEL]: clean } })
      .catch(() => {});
    const located = await windowFindTerminal(paneId).catch(() => null);
    if (located) {
      await windowDo("tab.rename", { id: located.tabId, name: clean }).catch(() => {});
      await windowDo("pane.rename", { pane: located.paneId, name: clean }).catch(() => {});
    }
    const mirror = mirrorFor(paneId);
    if (mirror) {
      const mirrorLabel = clean ? `${clean} (${paneId})` : paneId;
      await herdrApp.rename(mirror, mirrorLabel).catch(() => {});
    }
  }

  async terminal(paneId: string): Promise<Json | null> {
    const listed = await this.core.call("terminal.list", {});
    const terminals = (listed["terminals"] as Json[] | undefined) ?? [];
    return terminals.find((t) => t["address"] === paneId && t["state"] === "live") ?? null;
  }

  /**
   * Starts [kind] in [cwd], in the window's space named [space] (the
   * phone's workspace, so a workspace's sessions share one space), else
   * its folder's.
   */
  async start(
    kind: string,
    cwd: string,
    args: string[] = [],
    space?: string,
    size?: { cols: number; rows: number } | null,
  ): Promise<string> {
    const spaceId = space ? await this.namedSpace(space) : await this.spaceFor(cwd);
    const labels: Record<string, string> = {
      [SPACE]: spaceId,
      ...(space ? { [WORKSPACE]: space } : {}),
      [AGENT]: kind,
    };
    let argv = args;
    // A new conversation gets its id now, so its record is found at once.
    if (!args.length && PRESET_ID.has(kind)) {
      const id = randomUUID();
      argv = ["--session-id", id];
      labels[AGENT_SESSION] = id;
    }
    const resumed = args.indexOf("--resume") >= 0 ? args[args.indexOf("--resume") + 1] : undefined;
    const fixed =
      args.indexOf("--session-id") >= 0 ? args[args.indexOf("--session-id") + 1] : undefined;
    if (resumed ?? fixed) labels[AGENT_SESSION] = (resumed ?? fixed)!;
    const run = await this.core.call("terminal.run", {
      // A shell line: the agent may be a script shim (claude.cmd).
      line: [kind, ...argv].map(quote).join(" "),
      cwd,
      labels,
      // The size it had elsewhere (a pane moved from the TUI), not 200x120.
      ...(size ? { size } : {}),
      keep: true,
      no_parent: true,
      outlive_parent: true,
      no_notify: true,
    });
    // A space the window made for it is named after the folder: given the
    // workspace's name instead.
    if (space) void this.nameSpace(spaceId, space);
    return String(run["address"] ?? (run["terminal"] as Json | undefined)?.["address"] ?? "");
  }

  /** The window's space called [name], else the id of one made for it. */
  private async namedSpace(name: string): Promise<string> {
    const found = (await this.spaceList(true)).find((s) => s.name === name);
    if (found) return found.id;
    return `baya-ws-${createHash("sha256").update(name).digest("hex").slice(0, 12)}`;
  }

  /** Names space [id] [name] once the window shows it (it may be closed). */
  private async nameSpace(id: string, name: string): Promise<void> {
    for (let tries = 0; tries < 5; tries++) {
      await new Promise((resolve) => setTimeout(resolve, 1000));
      const space = (await this.spaceList(true)).find((s) => s.id === id);
      if (space?.name === name) return;
      if (space) {
        await windowDo("space.rename", { id, name }).catch(() => {});
        return;
      }
    }
  }

  /** The window's space for [cwd]: the one there, else one of its own. */
  private async spaceFor(cwd: string): Promise<string> {
    const found = (await this.spaceList(true)).find((s) => s.folder && sameFolder(s.folder, cwd));
    if (found) return found.id;
    // An id the window doesn't know becomes a space, named after the folder.
    return `baya-${createHash("sha256").update(cwd.toLowerCase()).digest("hex").slice(0, 12)}`;
  }

  /** The window's spaces, read at most every 10 s; none when it is closed. */
  private async spaceList(fresh = false): Promise<SpaceInfo[]> {
    if (!fresh && Date.now() - this.spaces.at < 10_000) return this.spaces.list;
    const list = await this.readSpaces().catch(() => null);
    if (list) this.spaces = { at: Date.now(), list };
    return this.spaces.list;
  }
}

/** The herdr-app command, where it is installed. */
async function windowApp(): Promise<string | null> {
  return (
    (await findExecutable("herdr-app")) ??
    (process.platform === "win32"
      ? join(
          process.env["LOCALAPPDATA"] ?? join(homedir(), "AppData", "Local"),
          "Programs",
          "herdr-app",
          "herdr-app.exe",
        )
      : null)
  );
}

function runWindow(args: string[]): Promise<string> {
  return windowApp().then(
    (app) =>
      new Promise<string>((resolve, reject) => {
        if (!app) {
          reject(new Error("herdr-app is not installed"));
          return;
        }
        execFile(app, args, { timeout: 10_000, windowsHide: true }, (error, stdout) =>
          error ? reject(error) : resolve(`${stdout}`),
        );
      }),
  );
}

/** `herdr-app do <command> <json>`: a command for the open window. */
function windowDo(command: string, args: Json): Promise<string> {
  return runWindow(["do", command, JSON.stringify(args)]);
}

/** `herdr-app ls`: the open window's spaces. */
async function windowLs(): Promise<SpaceInfo[]> {
  const out = await runWindow(["ls"]).catch(() => null);
  if (!out) return [];
  const parsed = JSON.parse(out) as Json;
  return ((parsed["spaces"] as Json[] | undefined) ?? []).map((space) => ({
    id: String(space["id"] ?? ""),
    name: String(space["name"] ?? ""),
    folder: String(space["folder"] ?? ""),
  }));
}

/** Finds the Herdr App tab and pane hosting herdr-core terminal [terminalAddress]. */
async function windowFindTerminal(
  terminalAddress: string,
): Promise<{ spaceId: string; tabId: string; paneId: string } | null> {
  const out = await runWindow(["ls"]).catch(() => null);
  if (!out) return null;
  const parsed = JSON.parse(out) as Json;
  for (const space of (parsed["spaces"] as Json[] | undefined) ?? []) {
    const spaceId = String(space["id"] ?? "");
    for (const tab of (space["tabs"] as Json[] | undefined) ?? []) {
      const tabId = String(tab["id"] ?? "");
      for (const term of (tab["terminals"] as Json[] | undefined) ?? []) {
        if (String(term["terminal"] ?? "") === terminalAddress) {
          return { spaceId, tabId, paneId: String(term["pane"] ?? "") };
        }
      }
    }
  }
  return null;
}

/**
 * Where this computer's agents live in panes: the herdr-app window on
 * Windows (herdr's server runs there with no window of its own), herdr's
 * server elsewhere.
 */
export const herdrWindow = new HerdrWindow();
