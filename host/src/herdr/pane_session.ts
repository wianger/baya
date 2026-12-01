/**
 * A conversation that lives in a herdr pane: the agent runs there in its
 * own TUI, the one and only process. The phone's chat is that agent's own
 * record, read as it grows; what the phone sends is typed into the pane.
 * So the chat and the terminal are two views of one conversation.
 */
import { createHash, randomUUID } from "node:crypto";
import { statSync, unwatchFile, watchFile } from "node:fs";
import { type Json, RpcError } from "../acp/jsonrpc.ts";
import type { PhoneLink } from "../acp/phone_link.ts";
import { BAYA_META, type PromptResponse } from "../acp/schema.ts";
import {
  type CodexApprovalDecision,
  type CodexApprovalRequest,
  type CodexAppServerClient,
  sharedCodexAppServer,
} from "../integrations/codex_app_server.ts";
import type { SessionRecord } from "../session/registry.ts";
import { folderName } from "../session/registry.ts";
import { syncLevelFor } from "./adapters.ts";
import { agyHasUserSteps, agyIsSubagent } from "./agy.ts";
import { setTitleForSession, titleForSession } from "./aliases.ts";
import type { PaneAgent, PaneHost } from "./app.ts";
import {
  offers,
  optionCommand,
  paneCommands,
  paneCommandsLater,
  paneOptions,
  paneOptionsLater,
  piContext,
  withCurrent,
} from "./models.ts";
import {
  agentLabel,
  imageFile,
  isPanelCommand,
  panelText,
  paneSessionId,
  screenUsage,
  typedPrompt,
  words,
} from "./pane_helpers.ts";
import {
  agentFamily,
  forgetRecord,
  idOf,
  lastSaid,
  locateRecord,
  type RecordUsage,
  readRecord,
  recordsIn,
  type Update,
} from "./records.ts";

export { imageFile, isPanelCommand, panelText, paneSessionId, screenUsage, typedPrompt };

export class PaneSession {
  private pane: PaneAgent;
  private readonly app: PaneHost;
  private readonly onChange: (session: PaneSession) => void;
  private readonly attached = new Set<PhoneLink>();
  private recordPath: string | null = null;
  private sent = 0;
  private customTitle: string | null = null;
  /**
   * When the agent last did something: its record's last write, or a turn
   * seen to start or end here. Not when Baya started: a restarted host
   * would make every conversation look new (unread) on phones.
   */
  private updatedAt = 0;
  /**
   * Prompts typed in that its record doesn't show yet (queued in its TUI),
   * with how many updates the record held then: only what comes after
   * can be their echo.
   */
  private queued: { id: string; text: string; after: number; images: string[] }[] = [];
  /** Every non-text update phones were sent, by content. */
  private readonly shown = new Set<string>();
  /** Cumulative text already sent per `(sessionUpdate:messageId)` so growing SQLite/JSONL rows only stream deltas. */
  private readonly sentTextById = new Map<string, string>();
  private readonly codexLiveText = new Map<string, string>();
  /** The agent's own queue as its record says (Claude Code keeps one). */
  private agentQueue: string[] = [];
  /** The queue as phones were last told it. */
  private toldQueue = "";
  /** Settings picked from a phone (model, thinking), by option id. */
  private chosen: Record<string, string> = {};
  /** How full its context is, as its record last said. */
  private usage: Update | null = null;
  /** The model its record says last replied (Pi names it as its picker does). */
  private recordModel: string | null = null;
  /** The prompt whose turn is running; its promise settles in `endTurn`. */
  private turnWaiter: ((response: PromptResponse) => void) | null = null;
  /**
   * Prompts wait their turn: two phones (or a retry) type into one pane, and
   * a pane takes one prompt at a time. Running them at once interleaves the
   * text and lets one phone's `end_turn` answer the other's request.
   */
  private readonly promptJobs: {
    run: () => void;
    cancel: (error: unknown) => void;
  }[] = [];
  private prompting = false;
  private stopped = false;
  /** The turn the phone started: when, what the record held, whether it was seen working. */
  private turn: { at: number; sent: number; sawWorking: boolean; timer: NodeJS.Timeout } | null =
    null;

  /** Started by Baya just now: no record older than this is its own. */
  private readonly since: number;

  /** The id the phone knows it by, for a conversation Baya ran before. */
  private readonly fixedId: string | undefined;
  /** The agent's own id of the conversation, known before its integration says. */
  private readonly knownRecord: string | undefined;
  /** Records that already existed when this brand-new session started (must never be latched). */
  private readonly excludedRecords: ReadonlySet<string>;
  /** Records currently claimed by other live PaneSessions in the hub. */
  private readonly claimedRecords: (() => ReadonlySet<string>) | undefined;
  /** Active Codex app-server live thread subscription (L3 real-time sync). */
  private codexThreadId: string | null = null;
  private codexTurnId: string | null = null;
  private codexUnsubscribe: (() => void) | null = null;
  private readonly codexClient: CodexAppServerClient | null;
  /**
   * Direct `turn/start` writes via `codex app-server` are opt-in because an
   * interactive Codex TUI running in Herdr owns its own thread state; keeping
   * prompt submission on the Herdr PTY prevents desktop/phone split-brain while
   * app-server still supplies low-latency deltas and structured approvals.
   */
  private readonly codexDirectWrite: boolean;
  private readonly onApproval:
    | ((session: PaneSession, params: Json) => Promise<Json | null>)
    | undefined;
  /** A retry can use these receipts only for this instance of the pane. */
  private readonly promptEpoch = randomUUID();
  /** Names this pane instance's live update stream; a restart or record switch gets a new one. */
  private _epoch = randomUUID();
  get epoch(): string {
    return this._epoch;
  }
  /** Number of the last live update published to phones. */
  private seq = 0;
  /** The last updates, so a returning phone can catch up instead of replaying. */
  private readonly replay: { seq: number; update: Update }[] = [];
  private readonly prompts = new Map<string, Promise<PromptResponse>>();

  constructor(
    pane: PaneAgent,
    app: PaneHost,
    onChange: (session: PaneSession) => void,
    since = 0,
    known: {
      id?: string;
      record?: string;
      title?: string;
      excludedRecords?: ReadonlySet<string>;
      claimedRecords?: () => ReadonlySet<string>;
      codex?: CodexAppServerClient | null;
      codexDirectWrite?: boolean;
      onApproval?: (session: PaneSession, params: Json) => Promise<Json | null>;
    } = {},
  ) {
    this.since = since;
    this.fixedId = known.id;
    this.knownRecord = known.record;
    this.excludedRecords = known.excludedRecords ?? new Set<string>();
    this.claimedRecords = known.claimedRecords;
    this.codexClient = known.codex === undefined ? sharedCodexAppServer() : known.codex;
    this.codexDirectWrite =
      known.codexDirectWrite ?? process.env["BAYA_CODEX_APP_SERVER_WRITE"] === "1";
    this.onApproval = known.onApproval;
    this.pane = pane;
    this.app = app;
    this.onChange = onChange;
    const initialTitle = known.title?.trim();
    if (initialTitle) {
      setTitleForSession(this.id, initialTitle);
      // Only push a newly user-chosen creation title to Herdr; never overwrite
      // desktop tab renames from an older cached alias on host restart.
      void this.app.rename?.(this.pane.paneId, initialTitle, this.pane.tabId).catch(() => {});
    }
    this.customTitle = initialTitle || (titleForSession(this.id) ?? null);
    this.locate();
  }

  /** Sync fidelity tier exposed to mobile UI (`live` | `mirror` | `terminal`). */
  get syncLevel(): "live" | "mirror" | "terminal" {
    return syncLevelFor(this.pane.agent, this.codexThreadId !== null, this.recordPath !== null);
  }

  get id(): string {
    return this.fixedId ?? paneSessionId(this.pane.paneId);
  }

  get paneId(): string {
    return this.pane.paneId;
  }

  get cwd(): string {
    return this.pane.cwd;
  }

  get agent(): string {
    return this.pane.agent;
  }

  get recordFile(): string | null {
    return this.recordPath;
  }

  get hasQuestion(): boolean {
    return this.question !== null;
  }

  /** Which herdr surface this pane came from (window vs server). */
  get origin(): PaneHost {
    return this.app;
  }

  /** Context usage & active model snapshot for `_baya/observability`. */
  tokenMetrics(): { contextUsed: number; contextWindow: number; model: string | null } {
    if (!this.usage && this.recordPath) {
      // Populate lazily when observability is queried before a phone attaches.
      this.load();
    }
    const used = Number(this.usage?.["used"] ?? 0);
    const size = Number(this.usage?.["size"] ?? 0);
    return {
      contextUsed: Number.isFinite(used) && used > 0 ? used : 0,
      contextWindow: Number.isFinite(size) && size > 0 ? size : 0,
      model: this.recordModel ?? this.chosen["model"] ?? null,
    };
  }

  /** What its agent asks through its hook, shown on phones; null when nothing. */
  private question: Json | null = null;

  setQuestion(question: Json | null): void {
    this.question = question;
    this.onChange(this);
  }

  /** Its agent's size on the computer, for a shell opened beside it. */
  size(): Promise<{ cols: number; rows: number } | null> {
    return this.app.size(this.pane.paneId).catch(() => null);
  }

  /** In herdr-core (the herdr-app window's terminals), not herdr's TUI. */
  get inWindow(): boolean {
    return this.app.inWindow === true;
  }

  /** The herdr workspace it sits in, by name. */
  get workspace(): string {
    return this.pane.workspace;
  }

  get working(): boolean {
    return this.pane.status === "working";
  }

  /** It waits for an answer in its TUI: an approval or a question. */
  get blocked(): boolean {
    return this.pane.status === "blocked";
  }

  get title(): string {
    // Session naming is strictly user-chosen (on New Session or Rename) or the
    // herdr pane/folder name — never overwritten by the agent's record text.
    return this.customTitle || this.pane.title || folderName(this.pane.cwd);
  }

  /** What the rest of the host reads of a session. */
  get record(): SessionRecord {
    return {
      id: this.id,
      cwd: this.pane.cwd,
      agent: this.pane.agent,
      title: this.title,
      titleSource: this.customTitle ? "user" : "agent",
      agentSessionId: this.agentSessionId,
      createdAt: this.updatedAt || this.since,
      updatedAt: this.updatedAt || this.since,
    };
  }

  get agentSessionId(): string | null {
    const session = this.pane.session;
    if (session?.kind === "id") return session.value;
    const path = this.recordPath ?? session?.value;
    // As each agent names its record: dsh's is a folder of its own.
    return path ? idOf(this.pane.agent, path) || null : null;
  }

  info(): Json {
    return {
      sessionId: this.id,
      cwd: this.pane.cwd,
      title: this.title,
      // Nothing known yet (no record, no turn seen): not "just now".
      updatedAt: this.updatedAt ? new Date(this.updatedAt).toISOString() : null,
      _meta: {
        [BAYA_META]: {
          agent: this.pane.agent,
          agentName: agentLabel(this.pane.agent),
          working: this.working,
          running: true,
          syncLevel: this.syncLevel,
          herdr: {
            pane: this.pane.paneId,
            status: this.pane.status,
            workspace: this.pane.workspace,
            ...(this.pane.blockedKind ? { kind: this.pane.blockedKind } : {}),
            ...(this.pane.blockedMessage ? { message: this.pane.blockedMessage } : {}),
          },
          ...(this.question ? { question: this.question } : {}),
        },
      },
    };
  }

  /** herdr reported the pane again: its status, title, session. */
  update(pane: PaneAgent): void {
    const before = JSON.stringify([
      this.pane.status,
      this.pane.title,
      this.pane.session,
      this.pane.workspace,
      this.pane.blockedKind,
      this.pane.blockedMessage,
    ]);
    const wasWorking = this.working || this.pane.status === "blocked";
    const statusChanged = pane.status !== this.pane.status;
    this.pane = pane;
    if (this.turn && (this.working || this.blocked)) this.turn.sawWorking = true;
    if (
      JSON.stringify([
        pane.status,
        pane.title,
        pane.session,
        pane.workspace,
        pane.blockedKind,
        pane.blockedMessage,
      ]) === before
    ) {
      return;
    }
    // A turn started or ended: something happened. A new title isn't, nor
    // herdr's done becoming idle as the pane is looked at on the computer.
    if (statusChanged && wasWorking !== (this.working || this.blocked)) {
      this.updatedAt = Date.now();
    }
    if (!this.recordPath || pane.session) {
      const before = this.recordPath;
      this.locate();
      // Its record appeared (a new conversation's first turn): follow it.
      if (this.recordPath !== before && this.attached.size > 0) {
        this.watch();
        this.read();
      }
    }
    // A turn the phone started has ended: its prompt is answered.
    if (wasWorking && (pane.status === "idle" || pane.status === "done")) this.endTurn();
    this.onChange(this);
  }

  // ── phone-facing ACP ────────────────────────────────────────────────────

  async attach(phone: PhoneLink, replay: boolean, resume?: unknown): Promise<Json> {
    this.locate();
    // Flush any unread updates to already-attached phones before adding this
    // phone so populating `this.shown` for a replay never hides new messages
    // from existing watchers.
    if (replay) this.attached.delete(phone);
    if (this.attached.size > 0) this.read();
    const caughtUp = replay ? this.resumePoint(resume) : null;
    this.attached.add(phone);
    let historyCursor: { earliestIndex: number; totalUpdates: number; hasMore: boolean } | null =
      null;
    if (replay && caughtUp) {
      // The phone says where it is: send only what it missed. Its cursor is
      // ahead of the replay window, or its epoch predates this pane, so a
      // full replay is used instead.
      for (const item of this.replay) {
        if (item.seq > caughtUp.seq) this.sendSeq(phone, item.seq, item.update);
      }
      this.read();
    } else if (replay) {
      const { updates } = this.load();
      const pageSize = 800;
      const start = updates.length > pageSize ? updates.length - pageSize : 0;
      const slice = start > 0 ? updates.slice(start) : updates;
      for (const update of slice) this.send(phone, update);
      this.sent = updates.length;
      const seenCounts = new Map<string, number>();
      const cacheFloor = Math.max(SHOWN_LIMIT, updates.length + 512);
      for (const update of updates) this.markSent(update, seenCounts, cacheFloor);
      if (start > 0) {
        historyCursor = {
          earliestIndex: start,
          totalUpdates: updates.length,
          hasMore: true,
        };
      }
    }
    if (!replay) this.load();
    if (this.usage) this.send(phone, this.usage);
    void this.readScreenUsage();
    // On catch-up the published queue already went to this phone.
    if (!caughtUp) this.send(phone, this.queueUpdate());
    this.watch();
    void this.attachCodexLive();
    // The agent's own slash commands, for the phone's `/` list.
    const commands = paneCommands(this.pane.agent);
    const sendCommands = (list: Json[]) =>
      this.send(phone, {
        sessionUpdate: "available_commands_update",
        availableCommands: list,
      } as Update);
    if (commands) sendCommands(commands);
    else
      void paneCommandsLater(this.pane.agent).then((later) => {
        if (later.length && this.attached.has(phone)) sendCommands(later);
      });
    const options = paneOptions(this.pane.agent);
    // Still being asked of the agent: sent once it answers.
    if (options === null) {
      void paneOptionsLater(this.pane.agent).then((later) => {
        if (!later.length || !this.attached.has(phone)) return;
        this.send(phone, {
          sessionUpdate: "config_option_update",
          configOptions: this.current(later),
        } as Update);
      });
    }
    return {
      ...(options?.length ? { configOptions: this.current(options) } : {}),
      _meta: {
        [BAYA_META]: {
          agent: this.pane.agent,
          agentName: agentLabel(this.pane.agent),
          title: this.title,
          working: this.working,
          syncLevel: this.syncLevel,
          herdr: {
            pane: this.pane.paneId,
            status: this.pane.status,
            workspace: this.pane.workspace,
            ...(this.pane.blockedKind ? { kind: this.pane.blockedKind } : {}),
            ...(this.pane.blockedMessage ? { message: this.pane.blockedMessage } : {}),
          },
          ...(this.question ? { question: this.question } : {}),
          ...(historyCursor ? { historyCursor } : {}),
          cursor: { epoch: this.epoch, seq: this.seq },
          ...(caughtUp ? { resumed: true } : {}),
          promptEpoch: this.promptEpoch,
          // Photos go in as files the agent opens.
          promptCapabilities: { image: true },
          canFork: false,
        },
      },
    };
  }

  /** Returns an older page of updates prior to [beforeIndex] for massive chats. */
  historyPage(
    beforeIndex: number,
    limit = 1200,
  ): { updates: Update[]; earliestIndex: number; totalUpdates: number; hasMore: boolean } {
    const { updates } = this.load();
    const clampedEnd = Math.max(0, Math.min(Math.floor(beforeIndex), updates.length));
    const clampedLimit = Math.max(1, Math.min(Math.floor(limit), 4000));
    const start = Math.max(0, clampedEnd - clampedLimit);
    return {
      updates: updates.slice(start, clampedEnd),
      earliestIndex: start,
      totalUpdates: updates.length,
      hasMore: start > 0,
    };
  }

  detach(phone: PhoneLink): void {
    this.attached.delete(phone);
    if (this.attached.size === 0) {
      this.unwatch();
      this.detachCodexLive();
    }
  }

  isAttached(phone: PhoneLink): boolean {
    return this.attached.has(phone);
  }

  /** Typed into the agent in its pane; answered when its turn ends. */
  async prompt(phone: PhoneLink, params: Json): Promise<PromptResponse> {
    if (this.stopped) throw RpcError.invalidParams("This session has closed.");
    const meta = (params["_meta"] as Json | undefined)?.[BAYA_META] as Json | undefined;
    const expectedEpoch = meta?.["promptEpoch"];
    if (expectedEpoch !== undefined && expectedEpoch !== this.promptEpoch) {
      throw new RpcError(-32003, "The previous message delivery cannot be confirmed.", {
        reason: "prompt_epoch_changed",
      });
    }
    const messageId = typeof meta?.["messageId"] === "string" ? meta["messageId"] : null;
    if (messageId && messageId.length > 128) throw RpcError.invalidParams("Invalid messageId.");
    const receiptKey = messageId ? `${phone.key}:${messageId}` : null;
    if (receiptKey) {
      const existing = this.prompts.get(receiptKey);
      if (existing) return existing;
    }
    if (this.blocked || this.question !== null) {
      throw RpcError.invalidParams(
        this.question !== null
          ? "Answer the pending approval card before sending a message."
          : "The agent is waiting for an answer in its terminal. Open the terminal to answer it.",
      );
    }
    const blocks = Array.isArray(params["prompt"]) ? (params["prompt"] as Json[]) : [];
    const localImages: string[] = [];
    const text = blocks
      .map((block) => {
        if (block["type"] === "text" && typeof block["text"] === "string") return block["text"];
        if (block["type"] === "resource_link" && typeof block["uri"] === "string") {
          return `@${block["uri"].replace(/^file:\/\//u, "")}`;
        }
        if (block["type"] === "image" && typeof block["data"] === "string") {
          const path = imageFile(block["data"], String(block["mimeType"] ?? "image/png"));
          localImages.push(path);
          return path;
        }
        return "";
      })
      .filter(Boolean)
      .join("\n");
    if (!text.trim()) throw RpcError.invalidParams("The prompt is empty.");
    this.attached.add(phone);
    // A panel its TUI shows (Claude Code's /usage, /status): never in its
    // record, so read off the screen, sent as its reply, then closed, or it
    // would hold what is typed next.
    const panel = isPanelCommand(this.pane.agent, text);
    if (messageId && !panel) {
      this.read();
      const images = blocks.flatMap((block) =>
        block["type"] === "image" && typeof block["data"] === "string" ? [block["data"]] : [],
      );
      this.queued.push({ id: messageId, text, after: this.sent, images });
      this.tellQueue();
    }
    const sent = this.enqueuePrompt(() =>
      panel ? this.panel(text) : this.submitPrompt(text, blocks, localImages),
    );
    if (receiptKey) {
      this.prompts.set(receiptKey, sent);
      // A failed delivery must be retryable with the same messageId; only a
      // confirmed one is kept (and the map stays bounded). Also drop any
      // speculative queue entry if submitting to the pane failed.
      void sent.catch(() => {
        if (this.prompts.get(receiptKey) === sent) this.prompts.delete(receiptKey);
        if (messageId) {
          const beforeLen = this.queued.length;
          this.queued = this.queued.filter((q) => q.id !== messageId);
          if (this.queued.length !== beforeLen) this.tellQueue();
        }
      });
      if (this.prompts.size > RECEIPT_LIMIT) {
        const oldest = this.prompts.keys().next().value;
        if (oldest !== undefined) this.prompts.delete(oldest);
      }
    }
    return sent;
  }

  /** Runs one prompt after the previous turn finished. */
  private enqueuePrompt<T>(job: () => Promise<T>): Promise<T> {
    const { promise, resolve, reject } = Promise.withResolvers<T>();
    const run = () => {
      let pending: Promise<T>;
      try {
        pending = job();
      } catch (error) {
        reject(error);
        this.prompting = false;
        this.pumpPrompts();
        return;
      }
      void pending.then(resolve, reject).finally(() => {
        this.prompting = false;
        this.pumpPrompts();
      });
    };
    this.promptJobs.push({ run, cancel: reject });
    this.pumpPrompts();
    return promise;
  }

  private pumpPrompts(): void {
    if (this.prompting || this.stopped) return;
    const next = this.promptJobs.shift();
    if (!next) return;
    this.prompting = true;
    next.run();
  }

  private async submitPrompt(
    text: string,
    blocks: Json[],
    localImages: string[],
  ): Promise<PromptResponse> {
    // L3 Codex live sync: only submit directly to Codex app-server when
    // explicitly opted in (prevents split-brain with a live Herdr Codex TUI).
    if (this.codexDirectWrite && this.codexThreadId && this.codexClient) {
      try {
        const { turnId } = await this.codexClient.sendTurn(this.codexThreadId, text, localImages);
        if (turnId) this.codexTurnId = turnId;
        const wait = this.waitForTurn();
        this.watch();
        this.startTurn();
        return wait;
      } catch {
        this.detachCodexLive();
      }
    }
    await this.app.prompt(this.pane.paneId, typedPrompt(text));
    // A photo or file named in it is read in by the TUI (a path becomes
    // `[Image #3]`), and an Enter that comes meanwhile is lost. Until its
    // turn starts, Enter again a few times: reading a photo takes a while,
    // and on an empty prompt (the first one went) Enter does nothing.
    if (blocks.some((b) => b["type"] === "image" || b["type"] === "resource_link")) {
      const paneId = this.pane.paneId;
      for (const after of [1200, 2500, 4000]) {
        setTimeout(() => {
          if (this.working || this.blocked || this.pane.paneId !== paneId) return;
          void this.app.sendKeys(paneId, ["enter"]).catch(() => {});
        }, after).unref();
      }
    }
    const wait = this.waitForTurn();
    this.watch();
    this.startTurn();
    return wait;
  }

  private async panel(command: string): Promise<PromptResponse> {
    const paneId = this.pane.paneId;
    await this.app.prompt(paneId, command);
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const screen = await this.app.screen(paneId).catch(() => null);
    await this.app.sendKeys(paneId, ["esc"]).catch(() => {});
    const shown = screen ? panelText(screen.text) : "";
    const update = {
      sessionUpdate: "agent_message_chunk",
      messageId: `panel-${randomUUID()}`,
      content: { type: "text", text: shown ? `\`\`\`\n${shown}\n\`\`\`` : command },
    } as Update;
    this.publish(update);
    return { stopReason: "end_turn" };
  }

  /**
   * Follows the turn just typed in. herdr's status is read every couple of
   * seconds, so a quick turn may never be seen working: it is also over
   * once the agent is not working and its record has its reply, or, seen
   * neither way, half a minute on.
   */
  private startTurn(): void {
    if (this.turn) return;
    const turn = {
      at: Date.now(),
      sent: this.sent,
      sawWorking: this.working,
      timer: setInterval(() => {
        if (this.working || this.blocked) {
          turn.sawWorking = true;
          return;
        }
        this.read();
        const answered = this.sent >= turn.sent + 2 && Date.now() - turn.at > 3000;
        if (turn.sawWorking || answered || Date.now() - turn.at > 30_000) this.endTurn();
      }, 1500),
    };
    turn.timer.unref?.();
    this.turn = turn;
  }

  private endTurn(): void {
    if (this.turn) clearInterval(this.turn.timer);
    this.turn = null;
    this.read();
    const waiter = this.turnWaiter;
    this.turnWaiter = null;
    waiter?.({ stopReason: "end_turn" });
  }

  /** The promise a prompt returns; `endTurn` settles exactly this one. */
  private waitForTurn(): Promise<PromptResponse> {
    return new Promise((resolve) => {
      this.turnWaiter = resolve;
    });
  }

  /** What its pane shows now. */
  screen(): Promise<{ text: string; rows: number }> {
    return this.app.screen(this.pane.paneId);
  }

  /** herdr-core's terminal it runs in, to stream to the phone; null for herdr's own panes. */
  terminal(): Promise<Record<string, unknown> | null> {
    return this.app.terminal(this.pane.paneId);
  }

  /** Types [text] (no Enter), then presses [keys], into its pane. */
  async input(text: string | undefined, keys: string[]): Promise<void> {
    if (text) await this.app.sendText(this.pane.paneId, text);
    if (keys.length) await this.app.sendKeys(this.pane.paneId, keys);
  }

  /** Ends its agent and closes its pane on the computer. */
  close(): Promise<void> {
    this.stop();
    return this.app.close(this.pane.paneId);
  }

  /** Esc, as its TUI stops a turn, plus direct Codex app-server interrupt when live. */
  cancel(): void {
    if (this.codexThreadId && this.codexTurnId && this.codexClient) {
      void this.codexClient.interrupt(this.codexThreadId, this.codexTurnId);
    }
    void this.app.sendKeys(this.pane.paneId, ["esc"]).catch(() => {});
  }

  /** Its options with what was picked here, or its record says, as current. */
  private current(options: Json[]): Json[] {
    return withCurrent(options, {
      ...(this.recordModel ? { model: this.recordModel } : {}),
      ...this.chosen,
    });
  }

  /**
   * A model or thinking level picked on the phone: typed into its TUI as
   * the agent's own command (`/model`, `/effort`, `/thinking`).
   */
  async setConfigOption(_phone: PhoneLink, params: Json): Promise<Json> {
    const id = params["configId"];
    const value = params["value"];
    const options = await paneOptionsLater(this.pane.agent);
    const option = options.find((o) => o["id"] === id);
    const command =
      option && typeof value === "string" && value && offers(option, value)
        ? optionCommand(this.pane.agent, option, value)
        : null;
    if (!option || typeof value !== "string" || !command) {
      throw RpcError.invalidParams("This agent runs in herdr: change that in its terminal.");
    }
    if (this.working || this.pane.status === "blocked") {
      throw RpcError.invalidParams("Change it once its turn is over.");
    }
    await this.app.prompt(this.pane.paneId, command);
    this.chosen[String(id)] = value;
    const configOptions = this.current(options);
    this.publish({ sessionUpdate: "config_option_update", configOptions } as Update);
    return { configOptions };
  }

  setMode(phone: PhoneLink, params: Json): Promise<Json> {
    return this.setConfigOption(phone, params);
  }

  rename(title: string): void {
    const clean = title.trim();
    this.customTitle = clean || null;
    setTitleForSession(this.id, this.customTitle);
    const update: Update = { sessionUpdate: "session_info_update", title: this.title };
    this.publish(update);
    void this.app.rename?.(this.pane.paneId, clean, this.pane.tabId).catch(() => {});
    this.onChange(this);
  }

  stop(): void {
    this.stopped = true;
    if (this.turn) clearInterval(this.turn.timer);
    this.turn = null;
    const waiter = this.turnWaiter;
    this.turnWaiter = null;
    waiter?.({ stopReason: "end_turn" });
    for (const job of this.promptJobs.splice(0)) {
      job.cancel(new RpcError(-32000, "The session closed before this message was sent."));
    }
    this.unwatch();
    this.detachCodexLive();
  }

  private async attachCodexLive(): Promise<void> {
    if (agentFamily(this.pane.agent) !== "codex" || !this.codexClient) return;
    const threadId = this.agentSessionId;
    if (!threadId || this.codexThreadId === threadId) return;
    const ok = await this.codexClient.resumeThread(threadId, this.pane.cwd);
    if (!ok || this.attached.size === 0) return;
    this.codexThreadId = threadId;
    this.codexUnsubscribe?.();
    this.codexUnsubscribe = this.codexClient.subscribe(threadId, (event) => {
      if (event.turnStarted) {
        this.codexTurnId = event.turnStarted;
        this.updatedAt = Date.now();
      }
      if (event.update) {
        this.updatedAt = Date.now();
        const update = this.mergeCodexLiveText(event.update);
        if (update) this.publish(update);
      }
      if (event.approvalRequest) {
        void this.handleCodexApproval(event.approvalRequest);
      }
      if (event.turnCompleted) {
        this.codexTurnId = null;
        this.endTurn();
      }
    });
    this.onChange(this);
  }

  private async handleCodexApproval(req: CodexApprovalRequest): Promise<void> {
    if (!this.codexClient) return;
    if (!this.onApproval) {
      this.codexClient.respondApproval(req.requestId, "cancel");
      return;
    }
    const answer = await this.onApproval(this, {
      event: "PermissionRequest",
      tool_name: req.tool,
      tool_input: req.input,
      permission_suggestions: [{ type: "session", label: "Allow for this Codex session" }],
    }).catch(() => null);
    let decision: CodexApprovalDecision = "cancel";
    if (answer) {
      if (answer["allow"] === true) {
        decision = answer["always"] === true ? "acceptForSession" : "accept";
      } else if (answer["defer"] === true) {
        decision = "cancel";
      } else if (answer["allow"] === false) {
        decision = "decline";
      }
    }
    this.codexClient?.respondApproval(req.requestId, decision);
  }

  private mergeCodexLiveText(update: Update): Update | null {
    const key = this.textKey(update, new Map());
    if (!key) return update;
    const live = (this.codexLiveText.get(key.key) ?? "") + key.text;
    this.codexLiveText.set(key.key, live);
    trimOldest(this.codexLiveText, 256);
    const sent = this.sentTextById.get(key.key) ?? "";
    if (!live.startsWith(sent) || live === sent) return null;
    this.sentTextById.set(key.key, live);
    return { ...update, content: { ...key.content, text: live.slice(sent.length) } };
  }

  private detachCodexLive(): void {
    this.codexUnsubscribe?.();
    this.codexUnsubscribe = null;
    if (this.codexThreadId && this.codexClient) {
      void this.codexClient.unsubscribe(this.codexThreadId);
    }
    this.codexThreadId = null;
    this.codexTurnId = null;
  }

  destroy(): void {
    this.stop();
    if (this.recordPath) forgetRecord(this.recordPath);
    this.shown.clear();
  }

  // ── the record ──────────────────────────────────────────────────────────

  /** Finds the agent's record: where its integration said, else an unclaimed fresh record in its folder. */
  private locate(): void {
    const claimed = this.claimedRecords?.() ?? new Set<string>();
    const isClaimedByOther = (candidate: string) =>
      candidate !== this.recordPath && claimed.has(candidate);
    const isAvailable = (candidate: string, at: number) =>
      at >= this.since && !this.excludedRecords.has(candidate) && !isClaimedByOther(candidate);

    const session = this.pane.session;
    let path: string | null = null;
    if (session?.kind === "path") path = session.value;
    else if (session?.kind === "id")
      path = locateRecord(this.pane.agent, session.value, this.pane.cwd);
    else if (this.knownRecord)
      path = locateRecord(this.pane.agent, this.knownRecord, this.pane.cwd);
    else if (this.pane.turn === 0 && this.pane.status !== "working") {
      // A brand-new untouched terminal (turn 0, not yet prompted) owns no
      // conversation record yet — never hijack an earlier session in this cwd.
      path = null;
    } else if (agentFamily(this.pane.agent)) {
      // A pane Baya just started must never latch onto an older record or a
      // record already owned by another live session in the same folder.
      const candidate = recordsIn(this.pane.agent, this.pane.cwd).find((r) =>
        isAvailable(r.path, r.at),
      );
      path = candidate?.path ?? null;
    }
    // If an agy pane resolved specifically to a subagent DB (has steps yet zero
    // user steps — distinct from a brand-new empty DB!), re-bind only to an
    // unclaimed, non-excluded user conversation.
    if (path && agentFamily(this.pane.agent) === "agy" && agyIsSubagent(path)) {
      const mainRecord = recordsIn(this.pane.agent, this.pane.cwd).find(
        (r) => isAvailable(r.path, r.at) && agyHasUserSteps(r.path),
      );
      if (mainRecord) {
        path = mainRecord.path;
      }
    }
    if (path && path !== this.recordPath) {
      const switched = this.recordPath !== null;
      this.unwatch();
      this.recordPath = path;
      this.lastRecordStamp = null;
      this.sent = 0;
      this.shown.clear();
      this.sentTextById.clear();
      this.codexLiveText.clear();
      if (switched) {
        // Switching to a different backing record invalidates prior live cursors
        // so returning phones perform a clean full replay instead of appending.
        this._epoch = randomUUID();
        this.seq = 0;
        this.replay.length = 0;
      }
    }
    this.recordWritten();
  }

  /** The record's last message is the agent's last doing. */
  private recordWritten(): void {
    if (!this.recordPath) return;
    try {
      const at = lastSaid(this.pane.agent, this.recordPath);
      if (at !== null) this.updatedAt = Math.max(this.updatedAt, at);
    } catch {
      // Gone between finding and reading it: nothing new to tell.
    }
  }

  private load(): { updates: Update[]; title: string | null } {
    if (!this.recordPath) return { updates: [], title: null };
    const result = readRecord(this.pane.agent, this.recordPath);
    this.usage = this.usageUpdate(result.usage ?? null) ?? this.usage;
    if (result.queue) this.agentQueue = result.queue;
    // Taken by the agent: its words appear in a subsequent user turn (exact,
    // merged with other queued messages, or stripped of local Baya image paths).
    const stripPaths = (raw: string) =>
      raw
        .split(/\r?\n/u)
        .filter(
          (line) =>
            !/^\s*@?(?:[A-Za-z]:)?[^\s]*?(?:\.baya[\\/](?:tmp[\\/]images|uploads)[\\/][^\s]+\.(?:png|jpe?g|webp|gif|heic))\s*$/iu.test(
              line,
            ),
        )
        .join("\n");
    const said = (u: Update) => {
      const content = u["content"] as Json | undefined;
      return u["sessionUpdate"] === "user_message_chunk" && typeof content?.["text"] === "string"
        ? content["text"]
        : null;
    };
    this.queued = this.queued.filter((q) => {
      const target = words(q.text);
      const targetStripped = words(stripPaths(q.text));
      if (!target && !targetStripped) return false;
      const from = Math.max(0, Math.min(q.after, result.updates.length) - 2);
      const tail = result.updates.slice(from);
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
        const raw = said(u);
        if (raw === null) return false;
        const text = words(raw);
        const stripped = words(stripPaths(raw));
        return (
          (targetStripped === "" && typedLines.includes(raw.trim().replace(/^@/u, ""))) ||
          (target !== "" && (text === target || text.includes(target))) ||
          (targetStripped !== "" &&
            (stripped === targetStripped || stripped.includes(targetStripped)))
        );
      });
    });
    if (result.usage?.model) this.recordModel = result.usage.model;
    return result;
  }

  /** The phone's context ring: `usage_update` from the record's last reply. */
  private screenUsageAt = 0;

  /**
   * DeepSeek's record keeps no token counts; its TUI's status line does:
   * `ctx 33% (349k/1.0m)`. Read at most every 5 s.
   */
  private async readScreenUsage(): Promise<void> {
    if (agentFamily(this.pane.agent) !== "dsh") return;
    if (Date.now() - this.screenUsageAt < 5000) return;
    this.screenUsageAt = Date.now();
    const screen = await this.app.screen(this.pane.paneId).catch(() => null);
    const found = screen ? screenUsage(screen.text) : null;
    if (!found) return;
    const update = { sessionUpdate: "usage_update", ...found } as Update;
    if (JSON.stringify(update) === JSON.stringify(this.usage)) return;
    this.usage = update;
    this.publish(update);
  }

  private usageUpdate(usage: RecordUsage | null): Update | null {
    if (!usage || usage.used <= 0) return null;
    const size = usage.size || piContext(usage.model);
    if (!size) return null;
    return { sessionUpdate: "usage_update", used: usage.used, size } as Update;
  }

  /**
   * What waits to be taken, as phones show it: the phone's prompts not yet
   * in the record, and the agent's own queue (typed at the computer too).
   */
  private queueUpdate(): Update {
    const mine = new Set(this.queued.map((q) => words(q.text)));
    const queued = [
      ...this.queued.map(({ id, text }) => ({ id, text })),
      ...this.agentQueue
        .filter((text) => !mine.has(words(text)))
        .map((text) => ({ id: `queue:${words(text)}`, text })),
    ];
    return { sessionUpdate: "queue_update", queued } as Update;
  }

  /** Phones are told the queue when it changed. */
  private tellQueue(): void {
    const update = this.queueUpdate();
    const told = JSON.stringify(update);
    if (told === this.toldQueue) return;
    this.toldQueue = told;
    this.publish(update);
  }

  private unwatch(): void {
    const path = this.recordPath;
    if (!path) return;
    unwatchFile(path);
    unwatchFile(`${path}-wal`);
  }

  private watch(): void {
    const path = this.recordPath;
    if (!path || this.attached.size === 0) return;
    // A database in WAL mode (agy's) writes its log first.
    for (const file of [path, `${path}-wal`]) {
      unwatchFile(file);
      watchFile(file, { interval: 500 }, () => this.read());
    }
  }

  private lastRecordStamp: string | null = null;

  private recordStamp(path: string): string {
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

  /** What the agent wrote since: sent to every phone watching. */
  private read(): void {
    void this.readScreenUsage();
    const path = this.recordPath;
    if (path) {
      const stamp = this.recordStamp(path);
      if (stamp === this.lastRecordStamp) {
        this.tellQueue();
        return;
      }
      this.lastRecordStamp = stamp;
    }
    const before = JSON.stringify(this.usage);
    const { updates } = this.load();
    if (this.usage && JSON.stringify(this.usage) !== before) {
      this.publish(this.usage);
    }
    // Diff text updates by messageId+occurrence so growing records (e.g. Agy SQLite
    // steps updated every 500ms) emit ONLY incremental deltas, while multi-block
    // JSONL messages sharing a messageId never collide across ticks.
    const fresh: Update[] = [];
    const seenCounts = new Map<string, number>();
    const cacheFloor = Math.max(SHOWN_LIMIT, updates.length + 512);
    for (const update of updates) {
      const diffed = this.diffUpdate(update, seenCounts, cacheFloor);
      if (diffed) fresh.push(diffed);
    }
    this.sent = updates.length;
    // Emit confirmed record updates BEFORE queue_update so phones match the
    // real user_message_chunk directly against pending prompts instead of
    // promoting an optimistic duplicate row first.
    if (fresh.length > 0) {
      this.recordWritten();
      for (const update of fresh) this.publish(update);
    }
    this.tellQueue();
  }

  private textKey(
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

  private markSent(update: Update, counts: Map<string, number>, cap = SHOWN_LIMIT): void {
    const t = this.textKey(update, counts);
    if (t) {
      this.sentTextById.set(t.key, t.text);
      trimOldest(this.sentTextById, Math.max(SENT_TEXT_LIMIT, cap));
      return;
    }
    this.shown.add(updateDigest(update));
    trimOldest(this.shown, Math.max(SHOWN_LIMIT, cap));
  }

  private diffUpdate(
    update: Update,
    counts: Map<string, number>,
    cap = SHOWN_LIMIT,
  ): Update | null {
    const t = this.textKey(update, counts);
    if (t) {
      const prev = this.sentTextById.get(t.key);
      if (prev === t.text) return null;
      this.sentTextById.set(t.key, t.text);
      trimOldest(this.sentTextById, Math.max(SENT_TEXT_LIMIT, cap));
      if (prev !== undefined && t.text.startsWith(prev)) {
        const delta = t.text.slice(prev.length);
        if (!delta) return null;
        return { ...update, content: { ...t.content, text: delta } };
      }
      return update;
    }
    const key = updateDigest(update);
    if (this.shown.has(key)) return null;
    this.shown.add(key);
    trimOldest(this.shown, Math.max(SHOWN_LIMIT, cap));
    return update;
  }

  /** A live update: numbered once, buffered, and sent to every phone. */
  private publish(update: Update): void {
    const seq = ++this.seq;
    this.replay.push({ seq, update });
    if (this.replay.length > REPLAY_LIMIT) {
      this.replay.splice(0, this.replay.length - REPLAY_LIMIT);
    }
    for (const phone of this.attached) this.sendSeq(phone, seq, update);
  }

  /** Sends a live update to one phone with the seq a resuming phone uses. */
  private sendSeq(phone: PhoneLink, seq: number, update: Update): void {
    phone.notify("session/update", {
      sessionId: this.id,
      update,
      _meta: { [BAYA_META]: { seq } },
    });
  }

  /**
   * Where a phone can continue from, or null when the replay buffer no longer
   * reaches back that far (or the epoch is older than this pane).
   */
  private resumePoint(value: unknown): { epoch: string; seq: number } | null {
    const point = parseResume(value);
    if (!point || point.epoch !== this.epoch || point.seq > this.seq) return null;
    const oldest = this.replay[0]?.seq ?? this.seq + 1;
    return point.seq + 1 >= oldest ? point : null;
  }

  private send(phone: PhoneLink, update: Update): void {
    phone.notify("session/update", { sessionId: this.id, update });
  }
}

/** Updates kept per session for a phone that comes back (PROTOCOL: 4,000). */
const REPLAY_LIMIT = 4_000;

/** Confirmed prompt receipts kept for retries, per session. */
const RECEIPT_LIMIT = 512;

/** Compact SHA-256 digest for non-text update deduplication (avoids retaining huge tool/image JSON). */
function updateDigest(update: Update): string {
  return createHash("sha256").update(JSON.stringify(update)).digest("base64url");
}

/** Dedupe caches kept per session; dynamically sized above active record length so scanning from 0 never thrashes. */
const SHOWN_LIMIT = 4_000;
const SENT_TEXT_LIMIT = 4_000;

/** Drops the oldest entries of a Map/Set once it grows past [limit]. */
function trimOldest(container: Map<unknown, unknown> | Set<unknown>, limit: number): void {
  while (container.size > limit) {
    const oldest = container.keys().next().value;
    if (oldest === undefined) return;
    container.delete(oldest);
  }
}

function parseResume(value: unknown): { epoch: string; seq: number } | null {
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
