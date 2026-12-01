/**
 * A native headless ACP conversation backed directly by an `AgentProcess`
 * speaking stdio JSON-RPC ACP (`session/new`, `session/prompt`, `session/update`,
 * `session/request_permission`).
 *
 * Ideal for headless Linux servers, background tasks, and ACP-native agents
 * (`dsh`, `agy`, `claude`, `codex`, custom ACP binaries) when desktop Herdr TUI
 * co-writing is not required: zero polling, sub-millisecond streaming deltas,
 * and 100% native structured approvals.
 */
import { randomUUID } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import type { AgentDefinition } from "../config.ts";
import { agentLabel } from "../herdr/pane_helpers.ts";
import type { Update } from "../herdr/records.ts";
import { folderName, type SessionRecord } from "../session/registry.ts";
import { resolveDirectory } from "../workspace/directories.ts";
import { AgentProcess } from "./agent_process.ts";
import { isObject, type Json, RpcError } from "./jsonrpc.ts";
import type { PhoneLink } from "./phone_link.ts";
import { BAYA_META, type PromptResponse } from "./schema.ts";

const REPLAY_LIMIT = 4_000;
const HISTORY_LIMIT = 8_000;

export interface HeadlessSessionOptions {
  id?: string;
  title?: string;
  agentSessionId?: string | null;
  createdAt?: number;
  updatedAt?: number;
  onChange: (session: HeadlessAcpSession) => void;
  onApproval?: (session: HeadlessAcpSession, params: Json) => Promise<Json | null>;
}

/** Extracts a concise tool name and input object from an ACP permission request. */
function permissionQuestionParams(params: Json): {
  tool: string;
  input: Json;
  allowOnceId: string | null;
  allowAlwaysId: string | null;
  rejectOnceId: string | null;
  alwaysSummary: string | null;
} {
  const toolCall = isObject(params["toolCall"]) ? params["toolCall"] : {};
  const tool =
    (typeof toolCall["title"] === "string" && toolCall["title"].trim()) ||
    (typeof toolCall["kind"] === "string" && toolCall["kind"].trim()) ||
    "Tool";
  const rawInput = toolCall["rawInput"];
  const input: Json = isObject(rawInput)
    ? rawInput
    : typeof rawInput === "string"
      ? { command: rawInput }
      : typeof toolCall["title"] === "string"
        ? { description: toolCall["title"] }
        : {};

  const options = Array.isArray(params["options"]) ? params["options"] : [];
  let allowOnceId: string | null = null;
  let allowAlwaysId: string | null = null;
  let rejectOnceId: string | null = null;
  let alwaysSummary: string | null = null;
  for (const item of options) {
    if (!isObject(item)) continue;
    const optionId = typeof item["optionId"] === "string" ? item["optionId"] : null;
    const kind = typeof item["kind"] === "string" ? item["kind"] : "";
    const name = typeof item["name"] === "string" ? item["name"] : "";
    if (!optionId) continue;
    if (kind === "allow_once" && !allowOnceId) allowOnceId = optionId;
    else if (kind === "allow_always" && !allowAlwaysId) {
      allowAlwaysId = optionId;
      alwaysSummary = name || "Always allow";
    } else if ((kind === "reject_once" || kind === "reject_always") && !rejectOnceId) {
      rejectOnceId = optionId;
    }
  }
  return { tool, input, allowOnceId, allowAlwaysId, rejectOnceId, alwaysSummary };
}

export class HeadlessAcpSession {
  readonly id: string;
  readonly cwd: string;
  readonly agent: string;
  private readonly definition: AgentDefinition;
  private readonly process: AgentProcess;
  private readonly onChange: (session: HeadlessAcpSession) => void;
  private readonly onApproval:
    | ((session: HeadlessAcpSession, params: Json) => Promise<Json | null>)
    | undefined;

  private remoteSessionId: string | null = null;
  private customTitle: string | null;
  private readonly createdAt: number;
  private updatedAt: number;
  private starting: Promise<void> | null = null;
  private _working = false;
  private question: Json | null = null;
  private configOptions: Json[] = [];
  private modes: Json | null = null;
  private commands: Json[] = [];
  private usage: Update | null = null;
  private readonly attached = new Set<PhoneLink>();
  private readonly history: Update[] = [];
  private readonly replay: { seq: number; update: Update }[] = [];
  private _epoch = randomUUID();
  private seq = 0;
  private closed = false;

  constructor(definition: AgentDefinition, cwd: string, options: HeadlessSessionOptions) {
    this.id = options.id ?? `acp:${randomUUID()}`;
    this.cwd = cwd;
    this.agent = definition.id;
    this.definition = definition;
    this.process = new AgentProcess(definition);
    this.onChange = options.onChange;
    this.onApproval = options.onApproval;
    this.customTitle = options.title?.trim() || null;
    this.remoteSessionId = options.agentSessionId ?? null;
    this.createdAt = options.createdAt ?? Date.now();
    this.updatedAt = options.updatedAt ?? this.createdAt;
  }

  get epoch(): string {
    return this._epoch;
  }

  get working(): boolean {
    return this._working;
  }

  get hasQuestion(): boolean {
    return this.question !== null;
  }

  get agentSessionId(): string | null {
    return this.remoteSessionId;
  }

  get title(): string {
    return this.customTitle || folderName(this.cwd);
  }

  get record(): SessionRecord {
    return {
      id: this.id,
      cwd: this.cwd,
      agent: this.agent,
      title: this.title,
      titleSource: this.customTitle ? "user" : "agent",
      agentSessionId: this.remoteSessionId,
      createdAt: this.createdAt,
      updatedAt: this.updatedAt,
    };
  }

  setQuestion(question: Json | null): void {
    this.question = question;
    this.onChange(this);
  }

  tokenMetrics(): { contextUsed: number; contextWindow: number; model: string | null } {
    const used = Number(this.usage?.["used"] ?? 0);
    const size = Number(this.usage?.["size"] ?? 0);
    const modelOpt = this.configOptions.find((o) => o["id"] === "model");
    const model =
      typeof modelOpt?.["currentValue"] === "string" ? (modelOpt["currentValue"] as string) : null;
    return {
      contextUsed: Number.isFinite(used) && used > 0 ? used : 0,
      contextWindow: Number.isFinite(size) && size > 0 ? size : 0,
      model,
    };
  }

  info(): Json {
    return {
      sessionId: this.id,
      cwd: this.cwd,
      title: this.title,
      updatedAt: new Date(this.updatedAt).toISOString(),
      _meta: {
        [BAYA_META]: {
          agent: this.agent,
          agentName: this.definition.name || agentLabel(this.agent),
          working: this._working,
          running: this.process.running && !this.closed,
          syncLevel: "live",
          mode: "acp",
          ...(this.question ? { question: this.question } : {}),
        },
      },
    };
  }

  /** Lazily starts or resumes the underlying ACP process if restored from disk. */
  async ensureStarted(): Promise<void> {
    if (this.closed) throw new RpcError(-32000, "This ACP session is closed.");
    if (this.process.running && this.remoteSessionId) return;
    if (this.starting) return this.starting;
    this.starting = this.start(this.remoteSessionId ?? undefined).finally(() => {
      this.starting = null;
    });
    return this.starting;
  }

  /** Starts the underlying ACP agent process and creates or loads its session. */
  async start(adoptedSessionId?: string): Promise<void> {
    await this.process.start(this.cwd, {
      onRequest: (method, params) => this.handleAgentRequest(method, params),
      onNotification: (method, params) => this.handleAgentNotification(method, params),
      onExit: () => {
        if (this._working) {
          this._working = false;
        }
        this.onChange(this);
      },
    });
    const method = adoptedSessionId ? "session/load" : "session/new";
    const reqParams: Json = adoptedSessionId
      ? { sessionId: adoptedSessionId, cwd: this.cwd, mcpServers: [] }
      : { cwd: this.cwd, mcpServers: [] };
    let result: Json;
    try {
      result = await this.process.request<Json>(method, reqParams);
    } catch (error) {
      if (!adoptedSessionId) throw error;
      // Agent couldn't reload the old session ID: start fresh seamlessly.
      result = await this.process.request<Json>("session/new", {
        cwd: this.cwd,
        mcpServers: [],
      });
    }
    this.remoteSessionId =
      (typeof result["sessionId"] === "string" ? result["sessionId"] : null) ??
      adoptedSessionId ??
      randomUUID();
    if (Array.isArray(result["configOptions"])) {
      this.configOptions = result["configOptions"] as Json[];
    }
    if (isObject(result["modes"])) {
      this.modes = result["modes"];
    }
    this.updatedAt = Date.now();
    this.onChange(this);
  }

  private async handleAgentRequest(method: string, params: Json): Promise<unknown> {
    if (method === "session/request_permission") {
      const parsed = permissionQuestionParams(params);
      if (!this.onApproval) {
        return { outcome: { outcome: "cancelled" } };
      }
      const answer = await this.onApproval(this, {
        event: "PermissionRequest",
        tool_name: parsed.tool,
        tool_input: parsed.input,
        permission_suggestions: parsed.allowAlwaysId
          ? [{ type: "acp", label: parsed.alwaysSummary ?? "Always allow" }]
          : [],
      }).catch(() => null);
      if (!answer) return { outcome: { outcome: "cancelled" } };
      const decision = typeof answer["decision"] === "string" ? answer["decision"] : null;
      const isAllow = answer["allow"] === true || decision === "allow" || decision === "always";
      const isAlways = answer["always"] === true || decision === "always";
      const isDeny = answer["allow"] === false || decision === "deny";
      if (isAllow) {
        const chosen =
          isAlways && parsed.allowAlwaysId
            ? parsed.allowAlwaysId
            : (parsed.allowOnceId ?? parsed.allowAlwaysId);
        return chosen
          ? { outcome: { outcome: "selected", optionId: chosen } }
          : { outcome: { outcome: "cancelled" } };
      }
      if (isDeny && parsed.rejectOnceId) {
        return { outcome: { outcome: "selected", optionId: parsed.rejectOnceId } };
      }
      return { outcome: { outcome: "cancelled" } };
    }

    if (method === "fs/read_text_file" && typeof params["path"] === "string") {
      const target = await resolveDirectory(params["path"]);
      return { content: readFileSync(target, "utf8") };
    }
    if (
      method === "fs/write_text_file" &&
      typeof params["path"] === "string" &&
      typeof params["content"] === "string"
    ) {
      const target = await resolveDirectory(params["path"]);
      writeFileSync(target, params["content"], "utf8");
      return {};
    }
    throw RpcError.methodNotFound(method);
  }

  private handleAgentNotification(method: string, params: Json): void {
    if (method !== "session/update") return;
    const raw = params["update"];
    if (!isObject(raw)) return;
    const update = raw as Update;
    const kind = update["sessionUpdate"];
    if (kind === "available_commands_update" && Array.isArray(update["availableCommands"])) {
      this.commands = update["availableCommands"] as Json[];
    } else if (kind === "config_option_update" && Array.isArray(update["configOptions"])) {
      this.configOptions = update["configOptions"] as Json[];
    } else if (kind === "usage_update") {
      this.usage = update;
    } else {
      this.history.push(update);
      if (this.history.length > HISTORY_LIMIT) {
        this.history.splice(0, this.history.length - HISTORY_LIMIT);
      }
    }
    this.updatedAt = Date.now();
    this.publish(update);
  }

  private publish(update: Update): void {
    const seq = ++this.seq;
    this.replay.push({ seq, update });
    if (this.replay.length > REPLAY_LIMIT) {
      this.replay.splice(0, this.replay.length - REPLAY_LIMIT);
    }
    for (const phone of this.attached) {
      this.send(phone, update, seq);
    }
  }

  private send(phone: PhoneLink, update: Update, seq?: number): void {
    phone.notify("session/update", {
      sessionId: this.id,
      update,
      ...(seq !== undefined ? { _meta: { [BAYA_META]: { epoch: this._epoch, seq } } } : {}),
    });
  }

  historyPage(
    before?: number,
    limit = 200,
  ): {
    updates: Update[];
    earliestIndex: number;
    hasMore: boolean;
    totalUpdates: number;
  } {
    const total = this.history.length;
    const end =
      typeof before === "number" && Number.isFinite(before)
        ? Math.max(0, Math.min(total, Math.floor(before)))
        : total;
    const clampedLimit = Math.max(1, Math.min(500, Math.floor(limit)));
    const start = Math.max(0, end - clampedLimit);
    return {
      updates: this.history.slice(start, end),
      earliestIndex: start,
      hasMore: start > 0,
      totalUpdates: total,
    };
  }

  async attach(phone: PhoneLink, replay = true, resume?: unknown): Promise<Json> {
    await this.ensureStarted();
    this.attached.add(phone);
    let caughtUp = false;
    if (replay && isObject(resume)) {
      const wantEpoch = resume["epoch"];
      const afterSeq = typeof resume["seq"] === "number" ? resume["seq"] : -1;
      const earliest = this.replay[0]?.seq ?? this.seq + 1;
      if (wantEpoch === this._epoch && afterSeq >= 0 && afterSeq + 1 >= earliest) {
        for (const entry of this.replay) {
          if (entry.seq > afterSeq) this.send(phone, entry.update, entry.seq);
        }
        caughtUp = true;
      }
    }
    if (replay && !caughtUp) {
      for (const update of this.history) {
        this.send(phone, update);
      }
    }
    if (this.usage) this.send(phone, this.usage);
    if (this.commands.length > 0) {
      this.send(phone, {
        sessionUpdate: "available_commands_update",
        availableCommands: this.commands,
      } as Update);
    }
    return {
      configOptions: this.configOptions,
      ...(this.modes ? { modes: this.modes } : {}),
      _meta: {
        [BAYA_META]: {
          epoch: this._epoch,
          seq: this.seq,
          caughtUp,
          resumed: caughtUp,
          cursor: { epoch: this._epoch, seq: this.seq },
          syncLevel: "live",
          mode: "acp",
        },
      },
    };
  }

  detach(phone: PhoneLink): void {
    this.attached.delete(phone);
  }

  async prompt(_phone: PhoneLink, params: Json): Promise<PromptResponse> {
    await this.ensureStarted();
    if (this.closed || !this.remoteSessionId) {
      throw new RpcError(-32000, "This ACP session is closed.");
    }
    const blocks = Array.isArray(params["prompt"]) ? (params["prompt"] as Json[]) : [];
    const text = blocks
      .filter((b) => isObject(b) && b["type"] === "text" && typeof b["text"] === "string")
      .map((b) => String(b["text"]))
      .join("\n")
      .trim();
    if (text) {
      const userUpdate: Update = {
        sessionUpdate: "user_message_chunk",
        content: { type: "text", text },
      };
      this.history.push(userUpdate);
      this.publish(userUpdate);
    }
    this._working = true;
    this.updatedAt = Date.now();
    this.onChange(this);
    try {
      const result = await this.process.request<PromptResponse>("session/prompt", {
        sessionId: this.remoteSessionId,
        prompt: blocks,
      });
      return result;
    } finally {
      this._working = false;
      this.updatedAt = Date.now();
      this.onChange(this);
    }
  }

  cancel(): void {
    if (!this.remoteSessionId) return;
    this.process.notify("session/cancel", { sessionId: this.remoteSessionId });
  }

  async setConfigOption(_phone: PhoneLink, params: Json): Promise<Json> {
    if (!this.remoteSessionId) throw new RpcError(-32000, "Session not ready.");
    const result = await this.process.request<Json>("session/set_config_option", {
      ...params,
      sessionId: this.remoteSessionId,
    });
    if (Array.isArray(result["configOptions"])) {
      this.configOptions = result["configOptions"] as Json[];
    }
    return result;
  }

  async setMode(_phone: PhoneLink, params: Json): Promise<Json> {
    if (!this.remoteSessionId) throw new RpcError(-32000, "Session not ready.");
    return this.process.request<Json>("session/set_mode", {
      ...params,
      sessionId: this.remoteSessionId,
    });
  }

  rename(title: string): void {
    const clean = title.trim();
    if (!clean) return;
    this.customTitle = clean;
    this.updatedAt = Date.now();
    this.onChange(this);
  }

  async close(): Promise<void> {
    this.destroy();
  }

  destroy(): void {
    if (this.closed) return;
    this.closed = true;
    this._working = false;
    this.attached.clear();
    this.process.stop();
  }
}
