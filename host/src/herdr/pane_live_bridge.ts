/**
 * Live streaming bridges for `PaneSession`:
 * - `CodexLiveBridge`: subscribes to Codex `app-server` for low-latency deltas,
 *   structured approvals, and direct turn interrupt/submission.
 * - `RecordLiveWatcher`: event-driven `fs.watch` on the record file/directory
 *   (including SQLite `-wal` for Agy) with 50ms debounce + fallback `watchFile`
 *   safety net, upgrading `dsh` / `agy` / `pi` / `claude` panes from 500ms
 *   polling to instant event-driven live sync.
 * - `hookPayloadToUpdate`: converts structured multi-agent HTTP hook events
 *   (`POST /hooks/:agent`) into ACP `session/update` chunks.
 */
import { type FSWatcher, unwatchFile, watch, watchFile } from "node:fs";
import { basename, dirname } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import type {
  CodexApprovalDecision,
  CodexApprovalRequest,
  CodexAppServerClient,
} from "../integrations/codex_app_server.ts";
import { extractTextKey, trimOldest } from "./pane_replay.ts";
import type { Update } from "./records.ts";

export interface CodexLiveCallbacks {
  getAgentFamily: () => string | null;
  getThreadId: () => string | null;
  getCwd: () => string;
  hasAttachedPhones: () => boolean;
  sentTextById: Map<string, string>;
  onActivity: () => void;
  onUpdate: (update: Update) => void;
  onTurnCompleted: () => void;
  onStateChanged: () => void;
  onApproval?: (params: Json) => Promise<Json | null>;
}

/** Manages a live Codex app-server subscription for a single `PaneSession`. */
export class CodexLiveBridge {
  private threadId: string | null = null;
  private turnId: string | null = null;
  private unsubscribe: (() => void) | null = null;
  private readonly liveText = new Map<string, string>();
  private readonly client: CodexAppServerClient | null;
  private readonly directWrite: boolean;
  private readonly cb: CodexLiveCallbacks;

  constructor(
    client: CodexAppServerClient | null,
    directWrite: boolean,
    callbacks: CodexLiveCallbacks,
  ) {
    this.client = client;
    this.directWrite = directWrite;
    this.cb = callbacks;
  }

  get attached(): boolean {
    return this.threadId !== null;
  }

  clearLiveText(): void {
    this.liveText.clear();
  }

  async attach(): Promise<void> {
    if (this.cb.getAgentFamily() !== "codex" || !this.client) return;
    const threadId = this.cb.getThreadId();
    if (!threadId || this.threadId === threadId) return;
    const ok = await this.client.resumeThread(threadId, this.cb.getCwd());
    if (!ok || !this.cb.hasAttachedPhones()) return;
    this.threadId = threadId;
    this.unsubscribe?.();
    this.unsubscribe = this.client.subscribe(threadId, (event) => {
      if (event.turnStarted) {
        this.turnId = event.turnStarted;
        this.cb.onActivity();
      }
      if (event.update) {
        this.cb.onActivity();
        const update = this.mergeLiveText(event.update);
        if (update) this.cb.onUpdate(update);
      }
      if (event.approvalRequest) {
        void this.handleApproval(event.approvalRequest);
      }
      if (event.turnCompleted) {
        this.turnId = null;
        this.cb.onTurnCompleted();
      }
    });
    this.cb.onStateChanged();
  }

  async trySendTurn(text: string, localImages: string[]): Promise<boolean> {
    if (!this.directWrite || !this.threadId || !this.client) return false;
    try {
      const { turnId } = await this.client.sendTurn(this.threadId, text, localImages);
      if (turnId) this.turnId = turnId;
      return true;
    } catch {
      this.detach();
      return false;
    }
  }

  interrupt(): void {
    if (this.threadId && this.turnId && this.client) {
      void this.client.interrupt(this.threadId, this.turnId);
    }
  }

  detach(): void {
    this.unsubscribe?.();
    this.unsubscribe = null;
    if (this.threadId && this.client) {
      void this.client.unsubscribe(this.threadId);
    }
    this.threadId = null;
    this.turnId = null;
  }

  private async handleApproval(req: CodexApprovalRequest): Promise<void> {
    if (!this.client) return;
    if (!this.cb.onApproval) {
      this.client.respondApproval(req.requestId, "cancel");
      return;
    }
    const answer = await this.cb
      .onApproval({
        event: "PermissionRequest",
        tool_name: req.tool,
        tool_input: req.input,
        permission_suggestions: [{ type: "session", label: "Allow for this Codex session" }],
      })
      .catch(() => null);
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
    this.client?.respondApproval(req.requestId, decision);
  }

  mergeLiveText(update: Update): Update | null {
    const key = extractTextKey(update, new Map());
    if (!key) return update;
    const live = (this.liveText.get(key.key) ?? "") + key.text;
    this.liveText.set(key.key, live);
    trimOldest(this.liveText, 256);
    const sent = this.cb.sentTextById.get(key.key) ?? "";
    if (!live.startsWith(sent) || live === sent) return null;
    this.cb.sentTextById.set(key.key, live);
    return { ...update, content: { ...key.content, text: live.slice(sent.length) } };
  }
}

/**
 * Event-driven file watcher for agent transcript files (JSONL, zstd, SQLite WAL).
 * Uses kernel notifications (`fs.watch`) debounced at 50ms for instant streaming,
 * backed by a lightweight 2s stat safety net so NFS/WSL mounts never miss writes.
 */
export class RecordLiveWatcher {
  private watchedPath: string | null = null;
  private dirWatcher: FSWatcher | null = null;
  private debounceTimer: NodeJS.Timeout | null = null;
  private _eventDriven = false;

  get eventDriven(): boolean {
    return this._eventDriven;
  }

  start(path: string, onChange: () => void): void {
    this.stop();
    this.watchedPath = path;
    const targetName = basename(path);
    const walName = `${targetName}-wal`;
    const trigger = () => {
      if (this.debounceTimer) return;
      this.debounceTimer = setTimeout(() => {
        this.debounceTimer = null;
        onChange();
      }, 50);
      this.debounceTimer.unref();
    };
    try {
      this.dirWatcher = watch(dirname(path), (_event, filename) => {
        if (!filename || filename === targetName || filename === walName) {
          trigger();
        }
      });
      this.dirWatcher.on("error", () => {
        this._eventDriven = false;
      });
      this._eventDriven = true;
    } catch {
      this._eventDriven = false;
    }
    for (const file of [path, `${path}-wal`]) {
      unwatchFile(file);
      watchFile(file, { interval: this._eventDriven ? 2_000 : 500 }, () => onChange());
    }
  }

  stop(): void {
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer);
      this.debounceTimer = null;
    }
    if (this.dirWatcher) {
      try {
        this.dirWatcher.close();
      } catch {
        // Ignore close errors.
      }
      this.dirWatcher = null;
    }
    if (this.watchedPath) {
      unwatchFile(this.watchedPath);
      unwatchFile(`${this.watchedPath}-wal`);
      this.watchedPath = null;
    }
    this._eventDriven = false;
  }
}

/** Converts a structured HTTP hook event payload into an ACP `Update` (if applicable). */
export function hookEventToUpdate(payload: Json): Update | null {
  const event = typeof payload["event"] === "string" ? payload["event"] : "";
  if (event === "delta" && typeof payload["text"] === "string" && payload["text"].length > 0) {
    const channel =
      payload["channel"] === "thought" ? "agent_thought_chunk" : "agent_message_chunk";
    return {
      sessionUpdate: channel,
      content: { type: "text", text: payload["text"] },
      ...(typeof payload["message_id"] === "string" ? { messageId: payload["message_id"] } : {}),
    } as Update;
  }
  if (event === "tool_call" && typeof payload["tool_call_id"] === "string") {
    return {
      sessionUpdate:
        payload["status"] && payload["status"] !== "in_progress" ? "tool_call_update" : "tool_call",
      toolCallId: payload["tool_call_id"],
      title: typeof payload["title"] === "string" ? payload["title"] : "Tool",
      status: typeof payload["status"] === "string" ? payload["status"] : "in_progress",
      ...(payload["raw_input"] !== undefined ? { rawInput: payload["raw_input"] } : {}),
      ...(payload["raw_output"] !== undefined ? { rawOutput: payload["raw_output"] } : {}),
    } as Update;
  }
  return null;
}
