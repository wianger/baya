import { randomUUID } from "node:crypto";
import { homedir } from "node:os";
import { type AgentDefinition, defaultAgentId, loadConfig } from "../config.ts";
import { resumeArgs, sessionForPane, setSessionForPane } from "../herdr/aliases.ts";
import { herdrApp, type PaneAgent, type PaneHost } from "../herdr/app.ts";
import { herdr } from "../herdr/core.ts";
import { isMirror, mirrorFor, mirrorList, setMirror } from "../herdr/mirrors.ts";
import { type AgentSettings, useModelFetcher } from "../herdr/models.ts";
import { PaneSession, paneSessionId } from "../herdr/pane_session.ts";
import { agentFamily, locateRecord, recordsIn } from "../herdr/records.ts";
import { herdrWindow } from "../herdr/window.ts";
import { summarizeSuggestions } from "../integrations/claude_hooks.ts";
import { isPairedKey, listPeers, markSeen, type PeerRecord } from "../pairing/storage.ts";
import { findExecutable } from "../workspace/directories.ts";
import { previewProxies } from "../workspace/preview_proxy.ts";
import { AgentProcess } from "./agent_process.ts";
import { HeadlessAcpSession } from "./headless_session.ts";
import {
  loadHeadlessSessions,
  type PersistedHeadlessSession,
  saveHeadlessSessions,
} from "./headless_store.ts";
import { type Json, RpcError } from "./jsonrpc.ts";
import type { PhoneLink } from "./phone_link.ts";
import type { InitializeResponse } from "./schema.ts";

interface AgentInfo {
  id: string;
  name: string;
  command: string[];
  available: boolean;
}

/** A phone connection as the hub sees it. */
export interface HubPhone extends PhoneLink {
  /** True once the phone sent `initialize`; only then does it get pushes. */
  readonly ready: boolean;
  close(code: number, reason: string): void;
}

const CLOSE_UNPAIRED = 4003;

/** How many of the agents' own conversations the phone is shown, at most. */
const COMPUTER_SESSIONS = 200;

function withTimeout<T>(work: Promise<T>, ms: number): Promise<T> {
  let timer: NodeJS.Timeout | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error("did not answer in time")), ms);
  });
  return Promise.race([work, late]).finally(() => clearTimeout(timer));
}

const errorMessage = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

/**
 * Every conversation on this computer (an agent in herdr, each in its own
 * pane) and every connected phone.
 */
export class SessionHub {
  /** Agents running in herdr panes, each a conversation of its own. */
  private readonly panes = new Map<string, PaneSession>();
  /** Native headless ACP conversations running directly over stdio JSON-RPC. */
  private readonly headless = new Map<string, HeadlessAcpSession>();
  private paneTimer: NodeJS.Timeout | undefined;
  /**
   * Panes whose conversation was closed here, until gone (or 30 s): its
   * agent exited and its shell titled it by its folder, and it must not
   * come back as a new conversation while it closes.
   */
  private readonly closing = new Map<string, number>();
  private readonly phones = new Set<HubPhone>();
  /** Questions agents' hooks wait on, by id: how each is settled. */
  private readonly asks = new Map<string, (answer: Json | null) => void>();
  /** Per-session FIFO queue of active hook questions so concurrent hooks don't overwrite each other. */
  private readonly questionQueues = new Map<
    string,
    Array<{
      id: string;
      question: NonNullable<Parameters<PaneSession["setQuestion"]>[0]>;
    }>
  >();
  private noPhoneAskTimer: NodeJS.Timeout | undefined;
  private peers: PeerRecord[] = [];
  private desktopWorkspaces: string[] = [];

  /** Follows herdr's panes (the host does; tests don't). */
  private readonly followPanes: boolean;
  /** What each mirror tab last told herdr, so it is told only changes. */
  private readonly mirrorStates = new Map<string, string>();
  /** Terminals whose TUI mirror was manually closed by the user this session. */
  private readonly dismissedMirrors = new Set<string>();
  /** Live herdr-core `events.subscribe` channel for sub-second terminal sync. */
  private coreEventsChannel: number | null = null;
  private coreEventsRetry: NodeJS.Timeout | undefined;
  private stopped = false;
  /** Single-flight lock preventing concurrent `watchPanes` re-entrancy. */
  private watchingPanes = false;
  private paneRefreshQueued = false;

  constructor(options: { panes?: boolean } = {}) {
    this.followPanes = options.panes ?? false;
    // A pane's agent offers the models it gives Baya over ACP.
    if (this.followPanes) {
      useModelFetcher((id) =>
        this.definition(id)
          ? this.agentOptions(id)
          : Promise.resolve({ options: [], commands: [] }),
      );
    }
  }

  async start(): Promise<void> {
    this.peers = await listPeers();
    this.restoreHeadless();
    if (this.followPanes) {
      void this.watchPanes(true);
      void this.watchCoreEvents();
    }
  }

  private restoreHeadless(): void {
    for (const saved of loadHeadlessSessions()) {
      if (this.headless.has(saved.id)) continue;
      const definition = this.definition(saved.agent);
      if (!definition) continue;
      const session = new HeadlessAcpSession(definition, saved.cwd, {
        id: saved.id,
        ...(saved.title ? { title: saved.title } : {}),
        agentSessionId: saved.agentSessionId,
        createdAt: saved.createdAt,
        updatedAt: saved.updatedAt,
        onChange: (changed) => this.headlessChanged(changed),
        onApproval: (s, params) => this.askForSession(s, params),
      });
      this.headless.set(session.id, session);
    }
  }

  private persistHeadless(): void {
    const records: PersistedHeadlessSession[] = [...this.headless.values()].map((s) => ({
      id: s.id,
      cwd: s.cwd,
      agent: s.agent,
      title: s.record.titleSource === "user" ? s.record.title : null,
      agentSessionId: s.agentSessionId,
      createdAt: s.record.createdAt,
      updatedAt: s.record.updatedAt,
    }));
    try {
      saveHeadlessSessions(records);
    } catch {
      // Non-fatal: e.g. read-only test sandbox.
    }
  }

  /** Subscribes to herdr-core terminal events so Herdr App launches sync immediately. */
  private async watchCoreEvents(): Promise<void> {
    if (this.stopped || this.coreEventsChannel !== null) return;
    let partial = "";
    try {
      const opened = await herdr.open(
        "events.subscribe",
        {},
        {
          data: (bytes) => {
            partial += bytes.toString("utf8");
            const lines = partial.split("\n");
            partial = lines.pop() ?? "";
            if (lines.some((l) => l.includes('"method":"event"') || l.includes('"missed"'))) {
              this.refreshPanesSoon(150);
            }
          },
          close: () => {
            this.coreEventsChannel = null;
            if (this.stopped) return;
            clearTimeout(this.coreEventsRetry);
            this.coreEventsRetry = setTimeout(() => void this.watchCoreEvents(), 3_000);
            this.coreEventsRetry.unref();
          },
        },
      );
      this.coreEventsChannel = opened["channel"] as number;
    } catch {
      if (this.stopped) return;
      clearTimeout(this.coreEventsRetry);
      this.coreEventsRetry = setTimeout(() => void this.watchCoreEvents(), 5_000);
      this.coreEventsRetry.unref();
    }
  }

  // ── herdr panes ─────────────────────────────────────────────────────────

  /**
   * Follows the agents in herdr's panes: each is a conversation, appearing,
   * changing and going away with its pane. herdr is asked every 2 s (every
   * 10 s while it isn't running).
   */
  private async watchPanes(first = false): Promise<void> {
    if (this.stopped) return;
    if (this.watchingPanes) {
      this.paneRefreshQueued = true;
      return;
    }
    this.watchingPanes = true;
    let running = true;
    try {
      if (first) await herdrApp.prepare().catch(() => {});
      // Agents run in two places: the herdr-app window (over herdr-core) and
      // herdr's server (its TUI). A tab that only mirrors a window agent in
      // the TUI is not a conversation of its own.
      const [window, server] = await Promise.all([
        herdrWindow.list().catch(() => null),
        herdrApp.list().catch(() => null),
      ]);
      if (this.stopped) return;
      if (window || server) {
        const names = [...(window?.workspaces ?? []), ...(server?.workspaces ?? [])];
        const workspaces = [...new Set(names.map((name) => name.trim()).filter(Boolean))].sort();
        if (JSON.stringify(workspaces) !== JSON.stringify(this.desktopWorkspaces)) {
          this.desktopWorkspaces = workspaces;
          this.push("_baya/workspaces_changed", { workspaces });
        }
      }
      const inWindow = window?.agents;
      if (!inWindow && !server) throw new Error("no herdr");
      if (inWindow && server && first) {
        await this.repairMirrors(inWindow, server.ids, server.titles);
      }
      if (inWindow && server) await this.syncMirrors(inWindow, server.ids);
      const agents: [PaneAgent, PaneHost][] = [
        ...(inWindow ?? []).map((pane): [PaneAgent, PaneHost] => [pane, herdrWindow]),
        ...(server?.agents ?? [])
          .filter((pane) => !isMirror(pane.paneId))
          .map((pane): [PaneAgent, PaneHost] => [pane, herdrApp]),
      ];
      const live = new Set<string>();
      for (const [pane, host] of agents) {
        // A conversation the phone knew by another id keeps it.
        const alias = sessionForPane(pane.paneId);
        const id = alias ?? paneSessionId(pane.paneId);
        live.add(id);
        if ((this.closing.get(pane.paneId) ?? 0) > Date.now()) continue;
        const known = this.panes.get(id);
        if (known) {
          known.update(pane);
        } else {
          // A pane discovered with no explicit session id must never latch onto
          // historical records written before this terminal was created.
          const since = pane.session ? 0 : (pane.createdAt ?? 0);
          const session = new PaneSession(
            pane,
            host,
            (changed) => this.paneChanged(changed),
            since,
            {
              ...(alias ? { id: alias } : {}),
              claimedRecords: () => this.claimedRecords(),
              onApproval: (s, params) => this.askForSession(s, params),
            },
          );
          this.panes.set(id, session);
          this.paneChanged(session);
        }
      }
      const panes = new Set(agents.map(([pane]) => pane.paneId));
      for (const paneId of this.closing.keys()) if (!panes.has(paneId)) this.closing.delete(paneId);
      // A source that could not be read this round is not an empty source: a
      // 20 s herdr timeout must not close every conversation that lives in it
      // (and erase their stable pane aliases on the way out).
      const windowKnown = window !== null;
      const serverKnown = server !== null;
      for (const [id, session] of this.panes) {
        if (live.has(id)) continue;
        const sourceKnown = session.origin === herdrWindow ? windowKnown : serverKnown;
        if (!sourceKnown) continue;
        this.panes.delete(id);
        this.clearAsksFor(id);
        session.destroy();
        setSessionForPane(session.paneId, null);
        this.push("_baya/session_removed", { sessionId: id });
      }
    } catch {
      running = false;
    } finally {
      this.watchingPanes = false;
    }
    if (this.stopped) return;
    const delayMs = this.paneRefreshQueued ? 250 : running ? 2_000 : 10_000;
    this.paneRefreshQueued = false;
    clearTimeout(this.paneTimer);
    this.paneTimer = setTimeout(() => void this.watchPanes(), delayMs);
    this.paneTimer.unref();
  }

  /** Expedites the next pane poll (e.g. right after answering a blocked TUI). */
  refreshPanesSoon(delayMs = 250): void {
    if (!this.followPanes || this.stopped) return;
    if (this.watchingPanes) {
      this.paneRefreshQueued = true;
      return;
    }
    clearTimeout(this.paneTimer);
    this.paneTimer = setTimeout(() => void this.watchPanes(), delayMs);
    this.paneTimer.unref();
  }

  /** Record files currently owned by live pane sessions (prevents cross-session hijacking). */
  private claimedRecords(): Set<string> {
    const owned = new Set<string>();
    for (const session of this.panes.values()) {
      if (session.recordFile) owned.add(session.recordFile);
    }
    return owned;
  }

  /**
   * A new conversation as alma runs one: a tab in [cwd]'s herdr workspace
   * with [agent]'s own TUI started in it, visible on the computer, or
   * [resume] (one of the agent's own) reopened there. Null when herdr isn't
   * running or can't start that agent.
   */
  async startInPane(
    cwd: string,
    agent?: string,
    space?: string,
    resume?: string,
    title?: string,
  ): Promise<PaneSession | null> {
    const id = agent ?? defaultAgentId();
    const kind = id ? HERDR_KINDS[id] : undefined;
    if (!this.followPanes || !kind || !id) return null;
    // One of the agent's own conversations, reopened in its TUI.
    const args = resume ? resumeArgs(id, resume, locateRecord(id, resume, cwd) !== null) : [];
    if (!args) return null;
    // Snapshot pre-existing records in this folder BEFORE starting a brand-new
    // session so it can never accidentally latch onto an older active session's DB.
    const excludedRecords = resume
      ? undefined
      : new Set(recordsIn(id, cwd).map((entry) => entry.path));
    const since = resume ? 0 : Date.now();
    const started = await this.startAgent(kind, cwd, args, undefined, space);
    if (!started) return null;
    const { pane, host } = started;
    const session = new PaneSession(pane, host, (changed) => this.paneChanged(changed), since, {
      ...(resume ? { record: resume } : {}),
      ...(title ? { title } : {}),
      ...(excludedRecords ? { excludedRecords } : {}),
      claimedRecords: () => this.claimedRecords(),
      onApproval: (s, params) => this.askForSession(s, params),
    });
    const existing = this.panes.get(session.id);
    if (existing && existing !== session) existing.destroy();
    this.panes.set(session.id, session);
    this.paneChanged(session);
    return session;
  }

  /**
   * Starts a native headless ACP conversation directly via `AgentProcess`
   * (zero desktop Herdr TUI dependency; native streaming & structured approvals).
   */
  async startHeadless(
    cwd: string,
    agent?: string,
    resume?: string,
    title?: string,
  ): Promise<HeadlessAcpSession> {
    const id = agent ?? defaultAgentId();
    const definition = id ? this.definition(id) : null;
    if (!definition) {
      throw RpcError.invalidParams(`No ACP agent named "${String(id)}" is configured.`);
    }
    const session = new HeadlessAcpSession(definition, cwd, {
      ...(title ? { title } : {}),
      onChange: (changed) => this.headlessChanged(changed),
      onApproval: (s, params) => this.askForSession(s, params),
    });
    try {
      await session.start(resume);
    } catch (error) {
      session.destroy();
      throw error;
    }
    this.headless.set(session.id, session);
    this.headlessChanged(session);
    return session;
  }

  private headlessChanged(session: HeadlessAcpSession): void {
    if (this.headless.get(session.id) !== session) return;
    this.persistHeadless();
    this.push("_baya/session_changed", { session: session.info() });
  }

  /**
   * Starts [kind] in [cwd]: in herdr-core, shown in the herdr-app window,
   * with a tab in herdr's TUI showing the same terminal; in herdr's server
   * alone where herdr-core isn't here. Null when neither is.
   */
  private async startAgent(
    kind: string,
    cwd: string,
    args: string[] = [],
    alias?: string,
    space?: string,
    size?: { cols: number; rows: number } | null,
  ): Promise<{ pane: PaneAgent; host: PaneHost } | null> {
    if (await herdrWindow.available()) {
      const terminal = await herdrWindow.start(kind, cwd, args, space, size);
      if (alias) setSessionForPane(terminal, alias);
      if (await herdrApp.available()) {
        const mirror = await herdrApp.openMirror(cwd, terminal, kind, space).catch(() => null);
        if (mirror) setMirror(terminal, mirror);
      }
      const pane = (await herdrWindow.agents()).find((p) => p.paneId === terminal);
      return pane ? { pane, host: herdrWindow } : null;
    }
    if (!(await herdrApp.available())) return null;
    const paneId = await herdrApp.start(kind, cwd, args);
    if (alias) setSessionForPane(paneId, alias);
    const pane = (await herdrApp.agents()).find((p) => p.paneId === paneId);
    return pane ? { pane, host: herdrApp } : null;
  }

  /**
   * At start: removes orphaned legacy zombie mirror tabs (left over from
   * earlier restarts where `pane-mirrors.json` was lost), preserves already-live
   * tracked mirrors instead of duplicating them, and opens mirrors for any live
   * herdr-core agent pane (both Baya-started and Herdr-App-started) that lacks one.
   * Mutates `serverPanes` in place so `syncMirrors` never discards new mirrors.
   */
  private async repairMirrors(
    inWindow: PaneAgent[],
    serverPanes: Set<string>,
    serverTitles: Map<string, string>,
  ): Promise<void> {
    const trackedPanes = new Set(mirrorList().map(([, paneId]) => paneId));
    // Clean up legacy zombie mirror tabs (`sh -c 'while :; do h ...'`) that are
    // no longer tracked in `pane-mirrors.json`.
    for (const [paneId, title] of serverTitles) {
      if (trackedPanes.has(paneId)) continue;
      if (title.startsWith("sh -c 'while :; do h")) {
        await herdrApp.closePane(paneId).catch(() => {});
        serverPanes.delete(paneId);
      }
    }

    for (const pane of inWindow) {
      const existing = mirrorFor(pane.paneId);
      if (existing && serverPanes.has(existing)) {
        // Already mirrored and live in Herdr TUI: keep it without duplicating.
        continue;
      }
      if (existing) {
        setMirror(pane.paneId, null);
        this.mirrorStates.delete(existing);
      }
      const label = pane.title.trim() || pane.agent;
      const opened = await herdrApp
        .openMirror(pane.cwd, pane.paneId, label, pane.workspace)
        .catch(() => null);
      if (opened) {
        setMirror(pane.paneId, opened);
        serverPanes.add(opened);
      }
    }
  }

  private async syncMirrors(inWindow: PaneAgent[], serverPanes: Set<string>): Promise<void> {
    // Prune closed/ended mirrors first.
    for (const [terminal, mirror] of mirrorList()) {
      const agent = inWindow.find((p) => p.paneId === terminal);
      if (!serverPanes.has(mirror) || !agent) {
        if (!agent && serverPanes.has(mirror)) {
          await herdrApp.closePane(mirror).catch(() => {});
          serverPanes.delete(mirror);
        } else if (agent && !serverPanes.has(mirror)) {
          // User closed this mirror tab by hand in Herdr TUI: don't force reopen.
          this.dismissedMirrors.add(terminal);
        }
        setMirror(terminal, null);
        this.mirrorStates.delete(mirror);
        continue;
      }
      const state = agent.status === "done" ? "idle" : agent.status;
      if (this.mirrorStates.get(mirror) === state) continue;
      const reported = await herdrApp
        .reportAgent(mirror, agent.agent, state, agent.session?.value)
        .then(() => true)
        .catch(() => false);
      if (reported) this.mirrorStates.set(mirror, state);
    }

    // Mirror newly launched Herdr-App / Baya agents into Herdr TUI automatically.
    for (const agent of inWindow) {
      if (mirrorFor(agent.paneId) || this.dismissedMirrors.has(agent.paneId)) continue;
      const label = agent.title.trim() || agent.agent;
      const opened = await herdrApp
        .openMirror(agent.cwd, agent.paneId, label, agent.workspace)
        .catch(() => null);
      if (opened) {
        setMirror(agent.paneId, opened);
        serverPanes.add(opened);
        const state = agent.status === "done" ? "idle" : agent.status;
        const reported = await herdrApp
          .reportAgent(opened, agent.agent, state, agent.session?.value)
          .then(() => true)
          .catch(() => false);
        if (reported) this.mirrorStates.set(opened, state);
      }
    }
  }

  private paneChanged(session: PaneSession): void {
    if (this.panes.get(session.id) !== session) return;
    this.push("_baya/session_changed", { session: session.info() });
  }

  // ── agents ──────────────────────────────────────────────────────────────

  definition(id: string): AgentDefinition | null {
    return loadConfig().agents.find((agent) => agent.id === id) ?? null;
  }

  async agents(): Promise<AgentInfo[]> {
    return Promise.all(
      loadConfig().agents.map(async (agent) => ({
        ...agent,
        available: (await findExecutable(agent.command[0]!)) !== null,
      })),
    );
  }

  // ── sessions ────────────────────────────────────────────────────────────

  list(cwd?: string): Conversation[] {
    return [...this.panes.values(), ...this.headless.values()]
      .filter((session) => !cwd || session.record.cwd === cwd)
      .toSorted((a, b) => b.record.updatedAt - a.record.updatedAt);
  }

  get workspaces(): readonly string[] {
    return this.desktopWorkspaces;
  }

  get(id: string): Conversation | undefined {
    return this.panes.get(id) ?? this.headless.get(id);
  }

  /**
   * Closes a conversation: its agent ends and its tab or window pane
   * closes on the computer; the agent's own history stays.
   */
  async close(id: string): Promise<boolean> {
    const acp = this.headless.get(id);
    if (acp) {
      this.clearAsksFor(id);
      await acp.close();
      this.headless.delete(id);
      this.persistHeadless();
      this.push("_baya/session_removed", { sessionId: id });
      return true;
    }
    const pane = this.panes.get(id);
    if (!pane) return false;
    this.closing.set(pane.paneId, Date.now() + 30_000);
    this.clearAsksFor(id);
    await pane.close();
    this.panes.delete(id);
    // Its tab in herdr's TUI goes with it.
    const mirror = mirrorFor(pane.paneId);
    if (mirror) {
      await herdrApp.closePane(mirror).catch(() => {});
      setMirror(pane.paneId, null);
    }
    this.push("_baya/session_removed", { sessionId: id });
    return true;
  }

  /**
   * Moves a conversation from a pane of herdr's TUI into herdr-core, where
   * the phone streams it live at the computer's size, as everywhere else:
   * its agent ends there and resumes the same conversation here, with a
   * tab in the TUI showing it. Its id stays.
   */
  async moveToWindow(id: string): Promise<PaneSession> {
    const session = this.panes.get(id);
    if (!session) throw RpcError.invalidParams("No such session.");
    if (session.inWindow) return session;
    if (!(await herdrWindow.available())) {
      throw new RpcError(-32000, "herdr-core isn't running on this computer.");
    }
    if (session.working || session.blocked) {
      throw RpcError.invalidParams("Move it once its turn is over.");
    }
    const family = agentFamily(session.record.agent);
    const agent = family === "dsh" ? "deepseek" : family;
    const kind = agent ? HERDR_KINDS[agent] : undefined;
    const conversation = session.agentSessionId;
    const args = agent && conversation ? resumeArgs(agent, conversation, true) : null;
    // Its record there to resume from, before its agent is ended.
    if (
      !kind ||
      !args ||
      !conversation ||
      !locateRecord(agent!, conversation, session.record.cwd)
    ) {
      throw RpcError.invalidParams("This conversation can't be reopened elsewhere.");
    }
    // At the size it had there, as the TUI's tab shows it.
    const size = await session.size();
    // One writer at a time: the TUI's agent ends before the new one starts.
    this.closing.set(session.paneId, Date.now() + 30_000);
    await session.close();
    this.panes.delete(id);
    const started = await this.startAgent(
      kind,
      session.record.cwd,
      args,
      id,
      session.workspace,
      size,
    );
    if (!started) {
      // Not lost: back in the TUI, under the same id.
      const back = await herdrApp.start(kind, session.record.cwd, args).catch(() => null);
      if (back) setSessionForPane(back, id);
      throw new RpcError(-32000, "Couldn't start it in herdr-core; it is back in herdr's TUI.");
    }
    const moved = new PaneSession(
      started.pane,
      started.host,
      (changed) => this.paneChanged(changed),
      0,
      {
        id,
        record: conversation,
        claimedRecords: () => this.claimedRecords(),
        onApproval: (s, params) => this.askForSession(s, params),
      },
    );
    const existing = this.panes.get(id);
    if (existing && existing !== moved) existing.destroy();
    this.panes.set(id, moved);
    this.paneChanged(moved);
    return moved;
  }

  stop(): void {
    this.stopped = true;
    clearTimeout(this.paneTimer);
    clearTimeout(this.coreEventsRetry);
    if (this.coreEventsChannel !== null) {
      herdr.closeChannel(this.coreEventsChannel);
      this.coreEventsChannel = null;
    }
    clearTimeout(this.noPhoneAskTimer);
    this.noPhoneAskTimer = undefined;
    for (const settle of [...this.asks.values()]) settle(null);
    for (const session of this.panes.values()) session.stop();
    for (const session of this.headless.values()) session.destroy();
    this.headless.clear();
  }

  // ── an agent outside any session: sign-in and its own sessions ──────────

  /**
   * Runs [work] against a short-lived process of agent [id], for what
   * belongs to the agent rather than one Baya session.
   */
  async withAgent<T>(
    id: unknown,
    cwd: string | undefined,
    work: (agent: AgentProcess, info: InitializeResponse) => Promise<T>,
    onNotification: (method: string, params: Json) => void = () => {},
    signal?: AbortSignal,
  ): Promise<T> {
    const definition = typeof id === "string" ? this.definition(id) : null;
    if (!definition) throw RpcError.invalidParams(`No agent named "${String(id)}" is set up.`);
    const agent = new AgentProcess(definition);
    const abort = () => agent.stop();
    signal?.addEventListener("abort", abort, { once: true });
    try {
      const info = await agent.start(cwd ?? homedir(), {
        onRequest: (method) => Promise.reject(RpcError.methodNotFound(method)),
        onNotification,
        onExit: () => {},
      });
      return await work(agent, info);
    } finally {
      signal?.removeEventListener("abort", abort);
      agent.stop();
    }
  }

  /** Agent [id]'s settings (`configOptions`), from a session of it started for the asking. */
  agentOptions(id: string): Promise<AgentSettings> {
    let commands: Json[] = [];
    let told: (() => void) | null = null;
    const heard = new Promise<void>((resolve) => {
      told = resolve;
    });
    return this.withAgent(
      id,
      undefined,
      async (agent) => {
        const result = (await agent.request("session/new", {
          cwd: homedir(),
          mcpServers: [],
        })) as Json;
        // Its commands follow the session's answer, as a notification.
        await Promise.race([heard, new Promise((resolve) => setTimeout(resolve, 3000))]);
        return {
          options: Array.isArray(result["configOptions"])
            ? (result["configOptions"] as Json[])
            : [],
          commands,
        };
      },
      (method, params) => {
        const update = params["update"] as Json | undefined;
        if (
          method === "session/update" &&
          update?.["sessionUpdate"] === "available_commands_update"
        ) {
          commands = Array.isArray(update["availableCommands"])
            ? (update["availableCommands"] as Json[])
            : [];
          told?.();
        }
      },
    );
  }

  /** The agent's own conversations in [cwd] not open in a pane already. */
  agentSessions(id: unknown, cwd: string): Promise<Json> {
    return this.withAgent(id, cwd, async (agent, info) => {
      if (!info.agentCapabilities?.sessionCapabilities?.list) return { sessions: [] };
      const adopted = new Set(
        [...this.panes.values(), ...this.headless.values()].map(
          (session) => session.agentSessionId,
        ),
      );
      const listed = await agent.request<{ sessions?: Json[] }>("session/list", { cwd });
      return {
        sessions: (listed.sessions ?? []).filter(
          (session) =>
            typeof session["sessionId"] === "string" && !adopted.has(session["sessionId"]),
        ),
      };
    });
  }

  /**
   * Every agent's own conversations on this computer, in any folder, not
   * open in a pane already: started in a terminal, an editor or anywhere else.
   * Newest first; an agent that cannot list, or fails to, is named in
   * `failed` and the others still answer.
   */
  async computerSessions(): Promise<Json> {
    const adopted = new Set(
      [...this.panes.values(), ...this.headless.values()].map(
        (session) => `${session.record.agent}\n${session.agentSessionId}`,
      ),
    );
    const agents = (await this.agents()).filter((agent) => agent.available);
    const failed: Json[] = [];
    const lists = await Promise.all(
      agents.map(async (agent) => {
        const controller = new AbortController();
        try {
          return await withTimeout(
            this.withAgent(
              agent.id,
              undefined,
              async (process, info) => {
                if (!info.agentCapabilities?.sessionCapabilities?.list) return [];
                const sessions: Json[] = [];
                let cursor: unknown;
                // A few pages are plenty to find a recent conversation.
                for (let page = 0; page < 5 && sessions.length < COMPUTER_SESSIONS; page++) {
                  const listed = await process.request<{ sessions?: Json[]; nextCursor?: unknown }>(
                    "session/list",
                    cursor === undefined ? {} : { cursor },
                  );
                  sessions.push(...(listed.sessions ?? []));
                  cursor = listed.nextCursor;
                  if (typeof cursor !== "string" || !cursor) break;
                }
                return sessions.flatMap((session) => {
                  const id = session["sessionId"];
                  const cwd = session["cwd"];
                  if (typeof id !== "string" || typeof cwd !== "string") return [];
                  if (adopted.has(`${agent.id}\n${id}`)) return [];
                  return [
                    {
                      sessionId: id,
                      cwd,
                      title: typeof session["title"] === "string" ? session["title"] : "",
                      updatedAt:
                        typeof session["updatedAt"] === "string" ? session["updatedAt"] : null,
                      agent: agent.id,
                      agentName: agent.name,
                    },
                  ];
                });
              },
              undefined,
              controller.signal,
            ),
            60_000,
          );
        } catch (error) {
          controller.abort();
          failed.push({ agent: agent.id, agentName: agent.name, error: errorMessage(error) });
          return [];
        }
      }),
    );
    const sessions = lists
      .flat()
      .toSorted((a, b) => String(b.updatedAt ?? "").localeCompare(String(a.updatedAt ?? "")))
      .slice(0, COMPUTER_SESSIONS);
    return { sessions, failed };
  }

  // ── phones ──────────────────────────────────────────────────────────────

  connect(phone: HubPhone): void {
    this.phones.add(phone);
    clearTimeout(this.noPhoneAskTimer);
    this.noPhoneAskTimer = undefined;
  }

  disconnect(phone: HubPhone): void {
    this.phones.delete(phone);
    for (const session of this.panes.values()) session.detach(phone);
    for (const session of this.headless.values()) session.detach(phone);
    this.seen(phone.key);
    if (this.connectedPhones === 0 && this.asks.size > 0 && !this.noPhoneAskTimer) {
      // Give a phone a short window to reconnect (e.g. Wi-Fi -> 5G switch) before
      // handing pending approvals back to the computer's TUI.
      this.noPhoneAskTimer = setTimeout(() => {
        this.noPhoneAskTimer = undefined;
        if (this.connectedPhones > 0) return;
        for (const settle of [...this.asks.values()]) settle(null);
      }, 10_000);
      this.noPhoneAskTimer.unref();
    }
  }

  /** A paired phone said hello (with the name it goes by) or left. */
  seen(key: string, name?: string): void {
    if (!this.isPaired(key)) return;
    markSeen(key, name).catch(() => {});
  }

  /**
   * Keys of the paired phones connected now. A phone counts once, even while
   * a reconnect briefly overlaps the socket it replaces.
   */
  connectedKeys(): Set<string> {
    const keys = new Set<string>();
    for (const phone of this.phones) {
      if (this.isPaired(phone.key)) keys.add(phone.key);
    }
    return keys;
  }

  private clearAsksFor(sessionId: string): void {
    const queue = this.questionQueues.get(sessionId);
    if (!queue) return;
    for (const item of [...queue]) this.asks.get(item.id)?.(null);
  }

  private findHookSession(params: Json, agentHint?: string): PaneSession | undefined {
    const all = [...this.panes.values()];
    const conversation = typeof params["session_id"] === "string" ? params["session_id"] : "";
    if (conversation) {
      const exact = all.find((s) => s.agentSessionId === conversation || s.id === conversation);
      if (exact) return exact;
    }
    const transcript =
      typeof params["transcript_path"] === "string" ? params["transcript_path"] : "";
    if (transcript) {
      const byRecord = all.find((s) => s.recordFile === transcript);
      if (byRecord) return byRecord;
    }
    const cwd = typeof params["cwd"] === "string" ? params["cwd"] : "";
    if (cwd) {
      const norm = cwd.replace(/[\\/]+$/u, "").toLowerCase();
      const targetFamily = agentHint ? agentFamily(agentHint) : "claude";
      const familyMatches = all.filter(
        (s) =>
          (!targetFamily || agentFamily(s.agent) === targetFamily) &&
          s.cwd.replace(/[\\/]+$/u, "").toLowerCase() === norm,
      );
      if (familyMatches.length === 1) return familyMatches[0];
      const cwdMatches = all.filter((s) => s.cwd.replace(/[\\/]+$/u, "").toLowerCase() === norm);
      if (cwdMatches.length === 1) return cwdMatches[0];
    }
    return undefined;
  }

  /** Receives a structured live hook event from any agent (dsh/agy/pi/claude/codex). */
  receiveHookEvent(agent: string, payload: Json): boolean {
    const session = this.findHookSession(payload, agent);
    if (!session) return false;
    session.handleStructuredHookEvent(payload);
    return true;
  }

  private publishQueueHead(session: Conversation): void {
    const queue = this.questionQueues.get(session.id);
    if (!queue || queue.length === 0) {
      this.questionQueues.delete(session.id);
      session.setQuestion(null);
      return;
    }
    const head = queue[0]!;
    session.setQuestion({ ...head.question, pendingCount: queue.length });
  }

  /**
   * An agent's question (its hook's: a permission, AskUserQuestion), shown
   * on phones in its session's chat. The answer, or null when no phone is
   * here to ask, none answered in time (its TUI then asks), or the hook
   * went away.
   */
  ask(params: Json, gone?: AbortSignal, agentHint?: string): Promise<Json | null> {
    const session = this.findHookSession(params, agentHint);
    if (!session) return Promise.resolve(null);
    return this.askForSession(session, params, gone);
  }

  /** Presents a structured approval or question for a known [session] on connected phones. */
  askForSession(session: Conversation, params: Json, gone?: AbortSignal): Promise<Json | null> {
    if (this.connectedPhones === 0) return Promise.resolve(null);
    const id = randomUUID();
    const suggestions = params["permission_suggestions"];
    const alwaysSummary = summarizeSuggestions(suggestions);
    const question: NonNullable<Parameters<PaneSession["setQuestion"]>[0]> = {
      id,
      event: String(params["event"] ?? ""),
      tool: String(params["tool_name"] ?? ""),
      input: (params["tool_input"] ?? {}) as Json,
      // It can be allowed for good, as its TUI offers.
      always: Array.isArray(suggestions) ? suggestions.length > 0 : false,
      ...(alwaysSummary ? { alwaysSummary } : {}),
      expiresAt: Date.now() + ASK_WAIT_MS,
    };
    return new Promise((resolve) => {
      let settled = false;
      const settle = (answer: Json | null) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        gone?.removeEventListener("abort", withdraw);
        this.asks.delete(id);
        const queue = this.questionQueues.get(session.id);
        if (queue) {
          const idx = queue.findIndex((item) => item.id === id);
          if (idx >= 0) queue.splice(idx, 1);
        }
        this.publishQueueHead(session);
        resolve(answer);
      };
      const withdraw = () => settle(null);
      const timer = setTimeout(withdraw, ASK_WAIT_MS);
      timer.unref?.();
      gone?.addEventListener("abort", withdraw, { once: true });
      this.asks.set(id, settle);
      let queue = this.questionQueues.get(session.id);
      if (!queue) {
        queue = [];
        this.questionQueues.set(session.id, queue);
      }
      queue.push({ id, question });
      this.publishQueueHead(session);
    });
  }

  /** A phone's answer to question [id]. */
  answer(id: string, answer: Json): void {
    const settle = this.asks.get(id);
    if (!settle) throw RpcError.invalidParams("That question was already answered.");
    settle(answer);
  }

  get connectedPhones(): number {
    return this.connectedKeys().size;
  }

  isPaired(key: string): boolean {
    return isPairedKey(key, this.peers);
  }

  /** Re-reads pairings after one was added or revoked; revoked phones are cut off. */
  async refreshPeers(): Promise<void> {
    this.peers = await listPeers();
    previewProxies.revokeUnpaired((device) => this.isPaired(device));
    for (const phone of [...this.phones]) {
      if (phone.ready && !this.isPaired(phone.key)) {
        this.disconnect(phone);
        phone.close(CLOSE_UNPAIRED, "unpaired");
      }
    }
  }

  private push(method: string, params: Record<string, unknown>): void {
    for (const phone of this.phones) {
      if (phone.ready && this.isPaired(phone.key)) phone.notify(method, params);
    }
  }
}

/** How long a hook's question waits for a phone before its TUI asks. */
const ASK_WAIT_MS = 120_000;

/** Baya's agent ids → the kinds herdr starts and recognizes. */
const HERDR_KINDS: Record<string, string> = {
  claude: "claude",
  codex: "codex",
  pi: "pi",
  agy: "agy",
  // DeepSeek runs as its TUI, dsh-tui, in herdr like the others.
  deepseek: "dsh-tui",
};

/** A conversation the phone can open: a herdr pane or a native headless ACP process. */
export type Conversation = PaneSession | HeadlessAcpSession;
