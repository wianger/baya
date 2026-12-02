import { randomUUID } from "node:crypto";
import type { PaneSession } from "../herdr/pane_session.ts";
import { agentFamily } from "../herdr/records.ts";
import { summarizeSuggestions } from "../integrations/claude_hooks.ts";
import type { HeadlessAcpSession } from "./headless_session.ts";
import { type Json, RpcError } from "./jsonrpc.ts";

/** How long a hook's question waits for a phone before its TUI asks. */
const ASK_WAIT_MS = 120_000;

export type AskTargetSession = PaneSession | HeadlessAcpSession;

type ActiveQuestion = NonNullable<Parameters<PaneSession["setQuestion"]>[0]>;

/**
 * Routes structured agent hook events and approval questions (`PermissionRequest`,
 * `AskUserQuestion`) between local agents (`claude`, `dsh`, `agy`, `pi`, `codex`)
 * and connected phones with per-session FIFO queueing and reconnect grace timers.
 */
export class HubAskRouter {
  /** Questions agents' hooks wait on, by id: how each is settled. */
  private readonly asks = new Map<string, (answer: Json | null) => void>();
  /** Per-session FIFO queue of active hook questions so concurrent hooks don't overwrite each other. */
  private readonly questionQueues = new Map<
    string,
    Array<{ id: string; question: ActiveQuestion }>
  >();
  private noPhoneAskTimer: NodeJS.Timeout | undefined;
  private readonly listPanes: () => PaneSession[];
  private readonly connectedPhones: () => number;

  constructor(options: {
    listPanes: () => PaneSession[];
    connectedPhones: () => number;
  }) {
    this.listPanes = options.listPanes;
    this.connectedPhones = options.connectedPhones;
  }

  onPhoneConnected(): void {
    clearTimeout(this.noPhoneAskTimer);
    this.noPhoneAskTimer = undefined;
  }

  onPhoneDisconnected(): void {
    if (this.connectedPhones() === 0 && this.asks.size > 0 && !this.noPhoneAskTimer) {
      // Give a phone a short window to reconnect (e.g. Wi-Fi -> 5G switch) before
      // handing pending approvals back to the computer's TUI.
      this.noPhoneAskTimer = setTimeout(() => {
        this.noPhoneAskTimer = undefined;
        if (this.connectedPhones() > 0) return;
        for (const settle of [...this.asks.values()]) settle(null);
      }, 10_000);
      this.noPhoneAskTimer.unref();
    }
  }

  clearAll(): void {
    clearTimeout(this.noPhoneAskTimer);
    this.noPhoneAskTimer = undefined;
    for (const settle of [...this.asks.values()]) settle(null);
  }

  clearForSession(sessionId: string): void {
    const queue = this.questionQueues.get(sessionId);
    if (!queue) return;
    for (const item of [...queue]) this.asks.get(item.id)?.(null);
  }

  findHookSession(params: Json, agentHint?: string): PaneSession | undefined {
    const all = this.listPanes();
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

  private publishQueueHead(session: AskTargetSession): void {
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
  askForSession(session: AskTargetSession, params: Json, gone?: AbortSignal): Promise<Json | null> {
    if (this.connectedPhones() === 0) return Promise.resolve(null);
    const id = randomUUID();
    const suggestions = params["permission_suggestions"];
    const alwaysSummary = summarizeSuggestions(suggestions);
    const question: ActiveQuestion = {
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
}
