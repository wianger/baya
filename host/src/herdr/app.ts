/**
 * The herdr app's server: its workspaces, tabs and panes, and the coding
 * agents it recognizes in them. Baya speaks its socket API (one JSON
 * request and one JSON reply per line), the same one the `herdr` CLI uses.
 */
import { execFile } from "node:child_process";
import { connect } from "node:net";
import { homedir } from "node:os";
import { join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";

class HerdrAppError extends Error {
  readonly code: string | undefined;
  constructor(message: string, code?: string) {
    super(message);
    this.code = code;
  }
}

/** One agent in a pane, as herdr reports it. */
export interface PaneAgent {
  paneId: string;
  tabId: string;
  workspaceId: string;
  agent: string;
  status: "idle" | "working" | "blocked" | "done" | "unknown";
  cwd: string;
  title: string;
  /** The herdr workspace it sits in, by name. */
  workspace: string;
  /** The agent's own session, when its integration reported it. */
  session: { kind: "id" | "path"; value: string } | null;
  /** Structured reason why the agent is blocked (e.g. permission/question/auth). */
  blockedKind?: string;
  blockedMessage?: string;
  /** Terminal creation epoch in milliseconds, when reported by herdr-core. */
  createdAt?: number;
  /** Completed turn count reported by herdr-core (0 for a brand-new untouched terminal). */
  turn?: number;
  /** Started by Baya (or moved here by it): it has a tab in herdr's TUI. */
  ours?: boolean;
}

/**
 * Where agents run in panes on this computer: herdr's server (its TUI), or
 * the herdr-app window over herdr-core. One conversation per pane.
 */
export interface PaneHost {
  /** herdr-core's terminals (shown in the herdr-app window), not the TUI's panes. */
  readonly inWindow?: boolean;
  available(): Promise<boolean>;
  /** [paneId]'s size on the computer, in cells; null when unknown. */
  size(paneId: string): Promise<{ cols: number; rows: number } | null>;
  agents(): Promise<PaneAgent[]>;
  /** Types [text] into the agent in [paneId] and presses Enter. */
  prompt(paneId: string, text: string): Promise<unknown>;
  sendKeys(paneId: string, keys: string[]): Promise<unknown>;
  /** Types [text] without pressing Enter. */
  sendText(paneId: string, text: string): Promise<unknown>;
  screen(paneId: string): Promise<{ text: string; rows: number }>;
  /**
   * herdr-core's terminal behind [paneId], for the phone to attach to and
   * stream (colours, live): null when the pane is not one.
   */
  terminal(paneId: string): Promise<Record<string, unknown> | null>;
  /** A new tab in [cwd]'s workspace running [kind] with [args]: its pane. */
  start(kind: string, cwd: string, args?: string[], label?: string): Promise<string>;
  /** Integrations that make panes report their agent's session. */
  prepare(): Promise<void>;
  /** Ends the agent in [paneId] and closes its pane on the computer. */
  close(paneId: string): Promise<void>;
  /** Renames the pane/tab in herdr TUI and/or herdr-app (best-effort). */
  rename?(paneId: string, title: string, tabId?: string): Promise<void>;
}

/** Where herdr's server listens on this computer. */
function herdrSocketPath(): string {
  const override = process.env["HERDR_SOCKET_PATH"];
  if (override) return override;
  if (process.platform === "win32") {
    return join(
      process.env["APPDATA"] ?? join(homedir(), "AppData", "Roaming"),
      "herdr",
      "herdr.sock",
    );
  }
  if (process.platform === "darwin") {
    return join(homedir(), "Library", "Application Support", "herdr", "herdr.sock");
  }
  return join(process.env["XDG_CONFIG_HOME"] ?? join(homedir(), ".config"), "herdr", "herdr.sock");
}

let next = 0;

class HerdrApp implements PaneHost {
  private readonly path: () => string;

  constructor(path: () => string = herdrSocketPath) {
    this.path = path;
  }

  /** One request on its own connection: its result, or why not. */
  call(method: string, params: Json = {}, timeoutMs = 15_000): Promise<Json> {
    // On Windows herdr listens on an AF_UNIX socket, which Node cannot open
    // (it takes the path for a named pipe): its own CLI makes the call.
    if (process.platform === "win32") return viaCli(method, params, timeoutMs);
    return new Promise((resolve, reject) => {
      const id = `baya-${++next}`;
      const socket = connect(this.path());
      let buffer = "";
      const timer = setTimeout(() => {
        socket.destroy();
        reject(new HerdrAppError(`herdr did not answer ${method}.`, "timeout"));
      }, timeoutMs);
      const done = (fn: () => void) => {
        clearTimeout(timer);
        socket.destroy();
        fn();
      };
      socket.setEncoding("utf8");
      socket.on("connect", () => socket.write(`${JSON.stringify({ id, method, params })}\n`));
      socket.on("data", (chunk: string) => {
        buffer += chunk;
        let newline = buffer.indexOf("\n");
        while (newline >= 0) {
          const line = buffer.slice(0, newline);
          buffer = buffer.slice(newline + 1);
          newline = buffer.indexOf("\n");
          let reply: Json;
          try {
            reply = JSON.parse(line) as Json;
          } catch {
            continue;
          }
          if (reply["id"] !== id) continue;
          const error = reply["error"] as Json | undefined;
          if (error) {
            return done(() =>
              reject(
                new HerdrAppError(String(error["message"] ?? method), String(error["code"] ?? "")),
              ),
            );
          }
          return done(() => resolve((reply["result"] as Json) ?? {}));
        }
      });
      socket.on("error", (error) =>
        done(() =>
          reject(new HerdrAppError(`herdr is not running (${error.message}).`, "unavailable")),
        ),
      );
    });
  }

  async available(): Promise<boolean> {
    try {
      await this.call("agent.list", {}, 3_000);
      return true;
    } catch {
      return false;
    }
  }

  /**
   * herdr's integrations for the agents Baya reads (hooks that tell herdr
   * which conversation each pane holds), installed once where missing.
   */
  async prepare(): Promise<void> {
    const list = await this.call("integration.list", {});
    const integrations = (list["integrations"] as Json[] | undefined) ?? [];
    for (const target of ["claude", "codex", "pi", "antigravity-cli"]) {
      const entry = integrations.find((i) => i["target"] === target);
      // Not listed (the CLI on Windows lists none): install anyway, it is
      // idempotent; listed: only where the agent is there and it is missing.
      if (entry && (entry["available"] !== true || entry["state"] !== "not_installed")) continue;
      await this.call("integration.install", { target }).catch(() => {});
    }
  }

  /** Every pane with a recognized agent, and its session where known. */
  async agents(): Promise<PaneAgent[]> {
    return (await this.list()).agents;
  }

  /** Every pane's id and title, and the agents among them. */
  async list(): Promise<{
    ids: Set<string>;
    titles: Map<string, string>;
    agents: PaneAgent[];
    workspaces: string[];
  }> {
    const result = await this.call("pane.list", {});
    const panes = (result["panes"] as Json[] | undefined) ?? [];
    const ids = new Set(panes.map((pane) => String(pane["pane_id"])));
    const titles = new Map(
      panes.map((pane) => [
        String(pane["pane_id"]),
        String(pane["terminal_title_stripped"] ?? pane["terminal_title"] ?? ""),
      ]),
    );
    const spaces = await this.call("workspace.list", {}).catch(() => ({}) as Json);
    const label = new Map(
      ((spaces["workspaces"] as Json[] | undefined) ?? []).map((w) => [
        String(w["workspace_id"]),
        String(w["label"] ?? ""),
      ]),
    );
    const agents = panes.flatMap((pane): PaneAgent[] => {
      const agent = pane["agent"];
      if (typeof agent !== "string" || !agent) return [];
      const session = pane["agent_session"] as Json | null | undefined;
      return [
        {
          paneId: String(pane["pane_id"]),
          tabId: String(pane["tab_id"]),
          workspaceId: String(pane["workspace_id"]),
          agent,
          status: (pane["agent_status"] as PaneAgent["status"]) ?? "unknown",
          // A folder deleted under a running program reads `… (deleted)`.
          cwd: String(pane["foreground_cwd"] ?? pane["cwd"] ?? "").replace(/ \(deleted\)$/u, ""),
          title: String(pane["terminal_title_stripped"] ?? ""),
          workspace: label.get(String(pane["workspace_id"])) ?? "",
          session:
            session && (session["kind"] === "id" || session["kind"] === "path")
              ? { kind: session["kind"], value: String(session["value"]) }
              : null,
        },
      ];
    });
    return { ids, titles, agents, workspaces: [...label.values()] };
  }

  /** Types [text] into the agent in [paneId] and presses Enter. */
  /**
   * herdr's own way to prompt its agents; a pane someone started by hand
   * isn't a named agent there, so its text is typed and Enter pressed.
   */
  async prompt(paneId: string, text: string): Promise<Json> {
    try {
      return await this.call("agent.prompt", { target: paneId, text });
    } catch {
      await this.sendText(paneId, text);
      return this.sendKeys(paneId, ["enter"]);
    }
  }

  sendKeys(paneId: string, keys: string[]): Promise<Json> {
    return this.call("pane.send_keys", { pane_id: paneId, keys });
  }

  async size(paneId: string): Promise<{ cols: number; rows: number } | null> {
    const reply = await this.call("pane.layout", { pane_id: paneId }).catch(() => null);
    const layout = (reply?.["layout"] ?? null) as Json | null;
    const panes = (layout?.["panes"] as Json[] | undefined) ?? [];
    const rect = panes.find((p) => p["pane_id"] === paneId)?.["rect"] as Json | undefined;
    const cols = Number(rect?.["width"]);
    const rows = Number(rect?.["height"]);
    return cols > 0 && rows > 0 ? { cols, rows } : null;
  }

  sendText(paneId: string, text: string): Promise<Json> {
    return this.call("pane.send_text", { pane_id: paneId, text });
  }

  /** What [paneId] shows now, with its colours, and how many rows it has. */
  /** herdr's own panes are not herdr-core terminals. */
  async terminal(_paneId: string): Promise<null> {
    return null;
  }

  async screen(paneId: string): Promise<{ text: string; rows: number }> {
    const read = await this.call("pane.read", {
      pane_id: paneId,
      source: "visible",
      format: "ansi",
      strip_ansi: false,
    });
    const text = String((read["read"] as Json | undefined)?.["text"] ?? "");
    return { text, rows: text.split("\n").length };
  }

  /**
   * A tab in [cwd]'s workspace showing herdr-core's terminal [terminal]
   * (`hc attach`): an agent that runs in the herdr-app window, seen and
   * typed into here too. Its pane.
   */
  async openMirror(cwd: string, terminal: string, label: string, space?: string): Promise<string> {
    if (!/^[A-Za-z0-9._:@/-]+$/u.test(terminal)) {
      throw new Error("Invalid terminal address.");
    }
    const cleanLabel = label.replace(/[\0\r\n'"]/gu, "").trim() || terminal;
    const tabLabel = `${cleanLabel} (${terminal})`;
    const pane = await this.tabFor(cwd, tabLabel, space);
    // Emit a clean OSC title so the TUI tab never displays raw `sh -c 'while :; do ...'`,
    // and keep re-attaching if herdr-core restarts.
    const attach =
      process.platform === "win32"
        ? `hc attach ${terminal}`
        : `sh -c 'printf "\\033]0;%s\\007" "$1"; while :; do hc attach "$2"; sleep 1; done' baya-mirror '${tabLabel}' ${terminal}`;
    await this.call("pane.send_text", { pane_id: pane, text: attach });
    await this.call("pane.send_keys", { pane_id: pane, keys: ["enter"] });
    return pane;
  }

  /** Tells herdr [paneId] holds [agent] in [state], as an integration would. */
  reportAgent(paneId: string, agent: string, state: string, sessionId?: string): Promise<Json> {
    return this.call("pane.report_agent", {
      pane_id: paneId,
      source: "baya",
      agent,
      state,
      seq: Date.now(),
      ...(sessionId ? { agent_session_id: sessionId } : {}),
    });
  }

  closePane(paneId: string): Promise<Json> {
    return this.call("pane.close", { pane_id: paneId });
  }

  async close(paneId: string): Promise<void> {
    await this.closePane(paneId);
  }

  /** Syncs a session rename from Baya into Herdr TUI's pane and tab labels. */
  async rename(paneId: string, title: string, tabId?: string): Promise<void> {
    const clean = title.trim();
    await this.call("pane.rename", { pane_id: paneId, label: clean || null }).catch(() => {});
    let resolvedTabId = tabId?.trim() || "";
    if (!resolvedTabId) {
      const listed = await this.call("pane.list", {}).catch(() => null);
      const panes = (listed?.["panes"] as Json[] | undefined) ?? [];
      const found = panes.find((p) => String(p["pane_id"]) === paneId);
      if (found && typeof found["tab_id"] === "string") {
        resolvedTabId = found["tab_id"];
      }
    }
    if (resolvedTabId && clean) {
      await this.call("tab.rename", { tab_id: resolvedTabId, label: clean }).catch(() => {});
    }
  }

  /**
   * A fresh pane for [cwd]: a new tab in the workspace named [space] (the
   * phone's workspace) or else in its folder's, or the first tab of a
   * workspace made for it (no empty shell left beside it).
   */
  private async tabFor(cwd: string, label?: string, space?: string): Promise<string> {
    if (space) {
      const listed = await this.call("workspace.list", {});
      const named = ((listed["workspaces"] as Json[] | undefined) ?? []).find(
        (w) => w["label"] === space,
      );
      if (!named) {
        const made = await this.call("workspace.create", { cwd, label: space, focus: false });
        return String((made["root_pane"] as Json)["pane_id"]);
      }
      const tab = await this.call("tab.create", {
        workspace_id: String(named["workspace_id"]),
        cwd,
        focus: false,
        ...(label ? { label } : {}),
      });
      return String((tab["root_pane"] as Json)["pane_id"]);
    }
    // Workspaces don't say their folder; their panes do.
    const list = await this.call("pane.list", {});
    const panes = (list["panes"] as Json[] | undefined) ?? [];
    const norm = (p: unknown) =>
      String(p ?? "")
        .replace(/[\\/]+$/u, "")
        .toLowerCase();
    const found = panes.find((p) => norm(p["cwd"]) === norm(cwd));
    if (!found) {
      const made = await this.call("workspace.create", { cwd, focus: false });
      return String((made["root_pane"] as Json)["pane_id"]);
    }
    const tab = await this.call("tab.create", {
      workspace_id: String(found["workspace_id"]),
      cwd,
      focus: false,
      ...(label ? { label } : {}),
    });
    return String((tab["root_pane"] as Json)["pane_id"]);
  }

  /**
   * A new tab in [cwd]'s workspace with [kind] (claude, codex, pi...)
   * started in it, [args] passed to the agent. Its pane.
   */
  async start(kind: string, cwd: string, args: string[] = [], label?: string): Promise<string> {
    const pane = await this.tabFor(cwd, label);
    const name = `baya-${pane.replace(/[^a-z0-9]/giu, "").toLowerCase()}`;
    // A new tab's shell takes a moment to be ready for its agent.
    for (let attempt = 0; ; attempt++) {
      try {
        await this.call("agent.start", { name, kind, pane_id: pane, args }, 60_000);
        return pane;
      } catch (error) {
        // Ready or not (a trust prompt, a login), the agent is in the pane.
        if (error instanceof HerdrAppError && error.code === "agent_not_ready") return pane;
        if (error instanceof HerdrAppError && error.code === "agent_pane_busy" && attempt < 6) {
          await new Promise((resolve) => setTimeout(resolve, 500));
          continue;
        }
        // No empty tab left behind.
        await this.closePane(pane).catch(() => {});
        throw error;
      }
    }
  }
}

export const herdrApp = new HerdrApp();

/** The `herdr` command line for an API method, where it has one. */
function cliArgs(method: string, params: Json): string[] {
  const str = (key: string) => String(params[key] ?? "");
  switch (method) {
    case "pane.list":
      return ["pane", "list"];
    case "agent.list":
      return ["agent", "list"];
    case "agent.prompt":
      return ["agent", "prompt", str("target"), str("text")];
    case "pane.send_keys":
      return ["pane", "send-keys", str("pane_id"), ...((params["keys"] as string[]) ?? [])];
    case "workspace.list":
      return ["workspace", "list"];
    case "workspace.create":
      return [
        "workspace",
        "create",
        "--cwd",
        str("cwd"),
        "--no-focus",
        ...(params["label"] ? ["--label", str("label")] : []),
      ];
    case "tab.create":
      return [
        "tab",
        "create",
        "--workspace",
        str("workspace_id"),
        "--cwd",
        str("cwd"),
        "--no-focus",
        ...(params["label"] ? ["--label", str("label")] : []),
      ];
    case "agent.start":
      return [
        "agent",
        "start",
        str("name"),
        "--kind",
        str("kind"),
        "--pane",
        str("pane_id"),
        ...(((params["args"] as string[]) ?? []).length
          ? ["--", ...(params["args"] as string[])]
          : []),
      ];
    case "integration.install":
      return ["integration", "install", str("target")];
    case "pane.send_text":
      return ["pane", "send-text", str("pane_id"), str("text")];
    case "pane.report_agent":
      return [
        "pane",
        "report-agent",
        "--source",
        str("source"),
        "--agent",
        str("agent"),
        "--state",
        str("state"),
        "--seq",
        str("seq"),
        ...(params["agent_session_id"] ? ["--agent-session-id", str("agent_session_id")] : []),
        str("pane_id"),
      ];
    case "pane.close":
      return ["pane", "close", str("pane_id")];
    case "pane.rename":
      return params["label"]
        ? ["pane", "rename", str("pane_id"), str("label")]
        : ["pane", "rename", str("pane_id"), "--clear"];
    case "tab.rename":
      return ["tab", "rename", str("tab_id"), str("label")];
    case "pane.read":
      return ["pane", "read", str("pane_id"), "--source", "visible", "--ansi"];
    case "pane.layout":
      return ["pane", "layout", "--pane", str("pane_id")];
    default:
      throw new HerdrAppError(`herdr's CLI has no ${method}.`, "unsupported");
  }
}

function viaCli(method: string, params: Json, timeoutMs: number): Promise<Json> {
  // The list of integrations comes as text from the CLI: installing the
  // three Baya reads is idempotent, so the list is left empty here.
  if (method === "integration.list") return Promise.resolve({ integrations: [] });
  return new Promise((resolve, reject) => {
    execFile(
      "herdr",
      cliArgs(method, params),
      { timeout: timeoutMs, windowsHide: true, maxBuffer: 16 * 1024 * 1024 },
      (error, stdout, stderr) => {
        const text = `${stdout}`.trim() || `${stderr}`.trim();
        let reply: Json | null = null;
        try {
          reply = JSON.parse(text.split("\n").find((l) => l.startsWith("{")) ?? "") as Json;
        } catch {
          reply = null;
        }
        const failure = reply?.["error"] as Json | undefined;
        if (failure) {
          return reject(
            new HerdrAppError(String(failure["message"] ?? method), String(failure["code"] ?? "")),
          );
        }
        if (reply && "result" in reply) return resolve((reply["result"] as Json) ?? {});
        // `pane read` prints the screen itself.
        if (!error && method === "pane.read") return resolve({ read: { text: `${stdout}` } });
        if (error)
          return reject(
            new HerdrAppError(`herdr is not running (${error.message}).`, "unavailable"),
          );
        resolve({});
      },
    );
  });
}
