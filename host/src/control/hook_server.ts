import { randomBytes, timingSafeEqual } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";
import { hookOutput, hookQuestion } from "../integrations/claude_hooks.ts";

const DEFAULT_HOOK_PORT = 41937;
const MAX_BODY_BYTES = 1024 * 1024;
export const CLAUDE_HOOK_PATH = "/hooks/claude";
const AGENT_HOOK_RE = /^\/hooks\/([a-z0-9_-]+)$/iu;

export interface HookEndpoint {
  port: number;
  url: string;
  token: string;
}

export interface HookAsker {
  ask(question: Json, signal: AbortSignal, agentHint?: string): Promise<Json | null>;
  receiveHookEvent?(agent: string, payload: Json): boolean;
}

interface PersistedHookConfig {
  port: number;
  token: string;
}

export function hookConfigPath(): string {
  return join(BAYA_HOME, "runtime", "hook.json");
}

function loadOrCreateHookConfig(path: string, preferredPort?: number): PersistedHookConfig {
  if (existsSync(path)) {
    try {
      const parsed = JSON.parse(readFileSync(path, "utf8")) as Partial<PersistedHookConfig>;
      if (
        typeof parsed.token === "string" &&
        parsed.token.length >= 24 &&
        typeof parsed.port === "number" &&
        Number.isInteger(parsed.port) &&
        parsed.port >= 0 &&
        parsed.port <= 65535
      ) {
        return { port: preferredPort ?? parsed.port, token: parsed.token };
      }
    } catch {
      // Corrupt file: regenerate cleanly.
    }
  }
  return {
    port: preferredPort ?? DEFAULT_HOOK_PORT,
    token: randomBytes(32).toString("base64url"),
  };
}

/**
 * Localhost-only HTTP endpoint for Claude Code `type: "http"` hooks.
 *
 * Eliminates the 200–400ms Node/SEA process-spawn cold start on every
 * PermissionRequest / AskUserQuestion while keeping a stable port and
 * bearer token across `baya restart` so already-open Claude sessions keep
 * routing approvals to the phone seamlessly.
 */
export class HookHttpServer {
  private server: Server | null = null;
  private readonly asker: HookAsker;
  private readonly configPath: string;
  private readonly preferredPort: number | undefined;
  private token = "";

  constructor(
    asker: HookAsker,
    options?: {
      configPath?: string;
      port?: number;
    },
  ) {
    this.asker = asker;
    this.configPath = options?.configPath ?? hookConfigPath();
    this.preferredPort = options?.port;
  }

  async start(): Promise<HookEndpoint> {
    const config = loadOrCreateHookConfig(this.configPath, this.preferredPort);
    this.token = config.token;

    const server = createServer((req, res) => {
      void this.handle(req, res);
    });
    this.server = server;

    const listen = (port: number): Promise<number> =>
      new Promise((resolve, reject) => {
        const onError = (error: NodeJS.ErrnoException) => {
          server.off("listening", onListening);
          reject(error);
        };
        const onListening = () => {
          server.off("error", onError);
          const addr = server.address();
          if (!addr || typeof addr === "string") {
            reject(new Error("Could not allocate the Baya hook HTTP port."));
            return;
          }
          resolve(addr.port);
        };
        server.once("error", onError);
        server.once("listening", onListening);
        server.listen(port, "127.0.0.1");
      });

    let boundPort: number;
    try {
      boundPort = await listen(config.port);
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (config.port !== 0 && (code === "EADDRINUSE" || code === "EACCES")) {
        boundPort = await listen(0);
      } else {
        throw error;
      }
    }

    writeFileAtomicSync(
      this.configPath,
      `${JSON.stringify({ port: boundPort, token: this.token }, null, 2)}\n`,
      0o600,
    );

    return {
      port: boundPort,
      url: `http://127.0.0.1:${boundPort}${CLAUDE_HOOK_PATH}`,
      token: this.token,
    };
  }

  async close(): Promise<void> {
    const server = this.server;
    this.server = null;
    if (!server) return;
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }

  private async handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const pathOnly = (req.url ?? "").split("?")[0] ?? "";
    const routeMatch = AGENT_HOOK_RE.exec(pathOnly);
    if (!routeMatch) {
      sendJson(res, 404, { error: "Not found." });
      return;
    }
    const agent = routeMatch[1]!.toLowerCase();
    if (req.method !== "POST") {
      sendJson(res, 405, { error: "Method not allowed." });
      return;
    }
    const auth = typeof req.headers.authorization === "string" ? req.headers.authorization : "";
    const expected = `Bearer ${this.token}`;
    if (!sameSecret(auth, expected)) {
      sendJson(res, 401, { error: "Unauthorized." });
      return;
    }

    let rawBody: string;
    try {
      rawBody = await readBody(req, MAX_BODY_BYTES);
    } catch (error) {
      if (error instanceof BodyTooLargeError) {
        sendJson(res, 413, { error: "Payload too large." });
      } else {
        sendJson(res, 400, { error: "Could not read request body." });
      }
      return;
    }

    let input: Json;
    try {
      const parsed = JSON.parse(rawBody) as unknown;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        sendJson(res, 400, { error: "Expected a JSON object." });
        return;
      }
      input = parsed as Json;
    } catch {
      sendJson(res, 400, { error: "Invalid JSON." });
      return;
    }

    // Fire-and-forget live event hooks (`turn_start`, `delta`, `tool_call`, `turn_end`)
    // emitted by non-Codex agents (dsh, agy, pi, claude) for instant streaming.
    const liveEvent = typeof input["event"] === "string" ? input["event"] : null;
    if (
      liveEvent &&
      (liveEvent === "turn_start" ||
        liveEvent === "delta" ||
        liveEvent === "tool_call" ||
        liveEvent === "turn_end")
    ) {
      const delivered = this.asker.receiveHookEvent?.(agent, input) ?? false;
      sendJson(res, 200, { ok: true, delivered });
      return;
    }

    const question = agent === "claude" ? hookQuestion(input) : genericHookQuestion(input);
    if (!question) {
      sendJson(res, 200, {});
      return;
    }

    const gone = new AbortController();
    const onDisconnect = () => {
      if (!res.writableEnded) gone.abort();
    };
    req.once("close", onDisconnect);
    res.once("close", onDisconnect);

    try {
      const answer = await this.asker.ask(question, gone.signal, agent);
      if (res.writableEnded || gone.signal.aborted) return;
      if (agent === "claude") {
        const output = hookOutput(input, answer);
        sendJson(res, 200, output ?? {});
      } else {
        sendJson(res, 200, genericHookOutput(answer));
      }
    } catch {
      if (!res.writableEnded) sendJson(res, 200, {});
    } finally {
      req.off("close", onDisconnect);
      res.off("close", onDisconnect);
    }
  }
}

function genericHookQuestion(input: Json): Json | null {
  const claudeStyle = hookQuestion(input);
  if (claudeStyle) return claudeStyle;
  if (input["event"] !== "PermissionRequest" && input["event"] !== "approval") return null;
  return {
    event: "PermissionRequest",
    tool_name: typeof input["tool_name"] === "string" ? input["tool_name"] : "Tool",
    tool_input:
      input["tool_input"] && typeof input["tool_input"] === "object"
        ? (input["tool_input"] as Json)
        : {},
    ...(typeof input["session_id"] === "string" ? { session_id: input["session_id"] } : {}),
    ...(typeof input["cwd"] === "string" ? { cwd: input["cwd"] } : {}),
    ...(typeof input["transcript_path"] === "string"
      ? { transcript_path: input["transcript_path"] }
      : {}),
  };
}

function genericHookOutput(answer: Json | null): Json {
  if (!answer) return { decision: "defer" };
  const decision = typeof answer["decision"] === "string" ? answer["decision"] : null;
  if (decision) return { decision, allow: decision === "allow" || decision === "always" };
  const allow = answer["allow"] === true;
  return { decision: allow ? (answer["always"] === true ? "always" : "allow") : "deny", allow };
}

class BodyTooLargeError extends Error {}

function readBody(req: IncomingMessage, maxBytes: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let total = 0;
    req.on("data", (chunk: Buffer | string) => {
      const buf = typeof chunk === "string" ? Buffer.from(chunk, "utf8") : chunk;
      total += buf.length;
      if (total > maxBytes) {
        req.destroy();
        reject(new BodyTooLargeError());
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function sendJson(res: ServerResponse, status: number, body: Json): void {
  if (res.writableEnded) return;
  const payload = JSON.stringify(body);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(payload),
    "Cache-Control": "no-store",
  });
  res.end(payload);
}

function sameSecret(a: string, b: string): boolean {
  const left = Buffer.from(a, "utf8");
  const right = Buffer.from(b, "utf8");
  return left.length === right.length && timingSafeEqual(left, right);
}
