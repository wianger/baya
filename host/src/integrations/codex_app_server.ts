/**
 * Real-time bidirectional bridge to `codex app-server --stdio` (Codex CLI v2
 * JSON-RPC protocol).
 *
 * Enables L3 live co-writing on shared Codex threads between desktop and phone:
 * - Resumes an active or on-disk Codex thread (`thread/resume`)
 * - Submits user turns directly (`turn/start`) without PTY typing hacks
 * - Streams token deltas (`item/agentMessage/delta`, `item/reasoning/*Delta`,
 *   `item/commandExecution/outputDelta`) and turn completion (`turn/completed`)
 *   to attached phones with sub-50ms latency
 * - Supports clean turn cancellation (`turn/interrupt`)
 */
import { type ChildProcessByStdio, spawn } from "node:child_process";
import { createInterface, type Interface } from "node:readline";
import type { Readable, Writable } from "node:stream";
import type { Json } from "../acp/jsonrpc.ts";
import type { Update } from "../herdr/records.ts";
import { packageVersion } from "../runtime/version.ts";
import { findExecutable } from "../workspace/directories.ts";

export type CodexApprovalDecision = "accept" | "acceptForSession" | "decline" | "cancel";

export interface CodexApprovalRequest {
  requestId: number | string;
  threadId: string;
  kind: "command" | "file_change";
  tool: string;
  input: Json;
}

export interface CodexThreadEvent {
  threadId: string;
  update?: Update;
  turnStarted?: string;
  turnCompleted?: { turnId: string; status: string };
  approvalRequest?: CodexApprovalRequest;
}

/**
 * Translates an incoming `codex app-server` v2 server approval request into a
 * structured approval payload compatible with Baya's `AgentQuestionCard`.
 */
export function mapCodexApprovalRequest(
  requestId: number | string,
  method: string,
  params: Json,
): CodexThreadEvent | null {
  const threadId = typeof params["threadId"] === "string" ? params["threadId"] : "";
  if (!threadId) return null;

  if (method === "item/commandExecution/requestApproval") {
    const command =
      typeof params["command"] === "string"
        ? params["command"]
        : Array.isArray(params["command"])
          ? params["command"].map(String).join(" ")
          : "";
    const cwd = typeof params["cwd"] === "string" ? params["cwd"] : undefined;
    const reason = typeof params["reason"] === "string" ? params["reason"] : undefined;
    return {
      threadId,
      approvalRequest: {
        requestId,
        threadId,
        kind: "command",
        tool: "Bash",
        input: {
          command,
          ...(cwd ? { cwd } : {}),
          ...(reason ? { description: reason } : {}),
        },
      },
    };
  }

  if (method === "item/fileChange/requestApproval") {
    const reason = typeof params["reason"] === "string" ? params["reason"] : undefined;
    const grantRoot = typeof params["grantRoot"] === "string" ? params["grantRoot"] : undefined;
    return {
      threadId,
      approvalRequest: {
        requestId,
        threadId,
        kind: "file_change",
        tool: "Edit",
        input: {
          ...(grantRoot ? { file_path: grantRoot } : {}),
          ...(reason ? { description: reason } : {}),
        },
      },
    };
  }

  return null;
}

export interface CodexTransport {
  send(line: string): void;
  onLine(handler: (line: string) => void): void;
  onClose(handler: () => void): void;
  close(): void;
}

/**
 * Pure mapper translating `codex app-server` v2 server notifications into
 * standard ACP `session/update` payloads and turn lifecycle signals.
 */
export function mapCodexNotification(method: string, params: Json): CodexThreadEvent | null {
  const threadId = typeof params["threadId"] === "string" ? params["threadId"] : "";
  if (!threadId) return null;

  switch (method) {
    case "item/agentMessage/delta": {
      const delta = typeof params["delta"] === "string" ? params["delta"] : "";
      if (!delta) return null;
      const itemId = typeof params["itemId"] === "string" ? params["itemId"] : undefined;
      return {
        threadId,
        update: {
          sessionUpdate: "agent_message_chunk",
          ...(itemId ? { messageId: itemId } : {}),
          content: { type: "text", text: delta },
        } as Update,
      };
    }
    case "item/reasoning/summaryTextDelta":
    case "item/reasoning/textDelta": {
      const delta = typeof params["delta"] === "string" ? params["delta"] : "";
      if (!delta) return null;
      const itemId = typeof params["itemId"] === "string" ? params["itemId"] : undefined;
      return {
        threadId,
        update: {
          sessionUpdate: "agent_thought_chunk",
          ...(itemId ? { messageId: itemId } : {}),
          content: { type: "text", text: delta },
        } as Update,
      };
    }
    case "item/commandExecution/outputDelta": {
      const delta = typeof params["delta"] === "string" ? params["delta"] : "";
      const itemId = typeof params["itemId"] === "string" ? params["itemId"] : "";
      if (!delta || !itemId) return null;
      return {
        threadId,
        update: {
          sessionUpdate: "tool_call_update",
          toolCallId: itemId,
          status: "in_progress",
          content: [{ type: "content", content: { type: "text", text: delta } }],
        } as Update,
      };
    }
    case "turn/started": {
      const turn = params["turn"] as Json | undefined;
      const turnId = typeof turn?.["id"] === "string" ? turn["id"] : "";
      return turnId ? { threadId, turnStarted: turnId } : null;
    }
    case "turn/completed": {
      const turn = params["turn"] as Json | undefined;
      const turnId = typeof turn?.["id"] === "string" ? turn["id"] : "";
      const status = typeof turn?.["status"] === "string" ? turn["status"] : "completed";
      return { threadId, turnCompleted: { turnId, status } };
    }
    default:
      return null;
  }
}

class StdioCodexTransport implements CodexTransport {
  private readonly child: ChildProcessByStdio<Writable, Readable, null>;
  private readonly rl: Interface;

  constructor(binary: string) {
    this.child = spawn(binary, ["app-server", "--stdio"], {
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    });
    this.rl = createInterface({ input: this.child.stdout });
  }

  send(line: string): void {
    if (!this.child.killed && this.child.stdin.writable) {
      this.child.stdin.write(`${line}\n`);
    }
  }

  onLine(handler: (line: string) => void): void {
    this.rl.on("line", handler);
  }

  onClose(handler: () => void): void {
    this.child.once("exit", handler);
    this.child.once("error", handler);
  }

  close(): void {
    this.rl.close();
    if (!this.child.killed) this.child.kill();
  }
}

export class CodexAppServerClient {
  private transport: CodexTransport | null = null;
  private initPromise: Promise<void> | null = null;
  private nextId = 1;
  private readonly pending = new Map<
    number,
    { resolve: (result: Json) => void; reject: (error: Error) => void }
  >();
  private readonly listeners = new Map<string, Set<(event: CodexThreadEvent) => void>>();
  private readonly createTransport: () => Promise<CodexTransport | null> | CodexTransport | null;

  constructor(createTransport?: () => Promise<CodexTransport | null> | CodexTransport | null) {
    this.createTransport =
      createTransport ??
      (async () => {
        const bin = await findExecutable("codex");
        return bin ? new StdioCodexTransport(bin) : null;
      });
  }

  async ensureReady(): Promise<boolean> {
    if (this.initPromise) {
      await this.initPromise;
      return this.transport !== null;
    }
    const transport = await this.createTransport();
    if (!transport) return false;
    this.transport = transport;
    transport.onLine((line) => this.handleLine(line));
    transport.onClose(() => this.reset());
    this.initPromise = this.request("initialize", {
      clientInfo: { name: "baya", title: "Baya Host", version: packageVersion() },
      capabilities: null,
    })
      .then(() => {
        this.notify("initialized", {});
      })
      .catch((error: unknown) => {
        this.reset();
        throw error;
      });
    try {
      await this.initPromise;
      return true;
    } catch {
      return false;
    }
  }

  async resumeThread(threadId: string, cwd?: string): Promise<boolean> {
    if (!(await this.ensureReady())) return false;
    try {
      await this.request("thread/resume", {
        threadId,
        ...(cwd ? { cwd } : {}),
        excludeTurns: true,
      });
      return true;
    } catch {
      return false;
    }
  }

  async sendTurn(
    threadId: string,
    text: string,
    localImagePaths: string[] = [],
  ): Promise<{ turnId: string }> {
    if (!(await this.ensureReady())) {
      throw new Error("Codex app-server is not available.");
    }
    const input: Json[] = [{ type: "text", text, text_elements: [] }];
    for (const path of localImagePaths) {
      input.push({ type: "localImage", path });
    }
    const res = await this.request("turn/start", { threadId, input });
    const turn = res["turn"] as Json | undefined;
    const turnId = typeof turn?.["id"] === "string" ? turn["id"] : "";
    return { turnId };
  }

  async interrupt(threadId: string, turnId: string): Promise<void> {
    if (!this.transport || !turnId) return;
    await this.request("turn/interrupt", { threadId, turnId }).catch(() => {});
  }

  async unsubscribe(threadId: string): Promise<void> {
    if (!this.transport) return;
    await this.request("thread/unsubscribe", { threadId }).catch(() => {});
  }

  /** Sends a JSON-RPC response settling a Codex server-initiated approval request. */
  respondApproval(requestId: number | string, decision: CodexApprovalDecision): void {
    this.transport?.send(JSON.stringify({ jsonrpc: "2.0", id: requestId, result: { decision } }));
  }

  subscribe(threadId: string, listener: (event: CodexThreadEvent) => void): () => void {
    let set = this.listeners.get(threadId);
    if (!set) {
      set = new Set();
      this.listeners.set(threadId, set);
    }
    set.add(listener);
    return () => {
      set?.delete(listener);
      if (set && set.size === 0) this.listeners.delete(threadId);
    };
  }

  close(): void {
    const t = this.transport;
    this.reset();
    t?.close();
  }

  private request(method: string, params: Json): Promise<Json> {
    const transport = this.transport;
    if (!transport) return Promise.reject(new Error("Codex app-server is closed."));
    const id = this.nextId++;
    return new Promise<Json>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.delete(id)) {
          reject(new Error(`Codex app-server request timed out: ${method}`));
        }
      }, 15_000);
      timer.unref?.();
      this.pending.set(id, {
        resolve: (value) => {
          clearTimeout(timer);
          resolve(value);
        },
        reject: (err) => {
          clearTimeout(timer);
          reject(err);
        },
      });
      transport.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    });
  }

  private notify(method: string, params: Json): void {
    this.transport?.send(JSON.stringify({ jsonrpc: "2.0", method, params }));
  }

  private handleLine(line: string): void {
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg: Json;
    try {
      msg = JSON.parse(trimmed) as Json;
    } catch {
      return;
    }
    if (typeof msg["id"] === "number" && !("method" in msg)) {
      const waiter = this.pending.get(msg["id"]);
      if (!waiter) return;
      this.pending.delete(msg["id"]);
      const err = msg["error"] as Json | undefined;
      if (err) {
        waiter.reject(new Error(typeof err["message"] === "string" ? err["message"] : "RPC error"));
      } else {
        waiter.resolve((msg["result"] as Json | undefined) ?? {});
      }
      return;
    }
    if (typeof msg["method"] === "string") {
      const params = (msg["params"] as Json | undefined) ?? {};
      const hasRequestId = typeof msg["id"] === "number" || typeof msg["id"] === "string";
      const event = hasRequestId
        ? mapCodexApprovalRequest(msg["id"] as number | string, msg["method"], params)
        : mapCodexNotification(msg["method"], params);
      if (!event) return;
      const set = this.listeners.get(event.threadId);
      if (!set) return;
      for (const listener of set) listener(event);
    }
  }

  private reset(): void {
    this.transport = null;
    this.initPromise = null;
    for (const waiter of this.pending.values()) {
      waiter.reject(new Error("Codex app-server disconnected."));
    }
    this.pending.clear();
  }
}

let sharedClient: CodexAppServerClient | null = null;

/** Shared Codex `app-server` client, disabled under Vitest unless injected. */
export function sharedCodexAppServer(): CodexAppServerClient | null {
  if (process.env["VITEST"]) return null;
  sharedClient ??= new CodexAppServerClient();
  return sharedClient;
}
