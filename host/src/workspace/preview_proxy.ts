/**
 * Cookie-authenticated reverse proxy for previewing localhost dev servers
 * (Vite, Next.js, Flutter Web, etc.) from the phone with full WebSocket HMR
 * support.
 *
 * Flow:
 * 1. Phone calls `_baya/preview_open` with a local port (e.g. 5173).
 * 2. Host spins up (or reuses) a proxy bound to loopback/LAN with a short-lived
 *    one-time exchange token (`/__baya_auth?token=...`).
 * 3. Opening the returned URL sets an `HttpOnly; SameSite=Lax` session cookie
 *    and redirects cleanly to `/`; all subsequent HTTP requests AND WebSocket
 *    HMR upgrades (`upgrade` events) carry that cookie and tunnel straight to
 *    `127.0.0.1:<targetPort>`.
 */
import { randomBytes, timingSafeEqual } from "node:crypto";
import {
  createServer,
  request as httpRequest,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from "node:http";
import { connect as netConnect, type Socket } from "node:net";
import { RpcError } from "../acp/jsonrpc.ts";

const COOKIE_NAME = "baya_preview";
const AUTH_PATH = "/__baya_auth";
const EXCHANGE_TTL_MS = 5 * 60_000;
const IDLE_TTL_MS = 60 * 60_000;

interface PreviewEntry {
  targetPort: number;
  listenPort: number;
  server: Server;
  sessionSecret: string;
  tokens: Map<string, number>;
  lastActive: number;
  idleTimer: NodeJS.Timeout;
}

function sameSecret(a: string, b: string): boolean {
  const left = Buffer.from(a, "utf8");
  const right = Buffer.from(b, "utf8");
  return left.length === right.length && timingSafeEqual(left, right);
}

function parseCookie(header: string | undefined, name: string): string | null {
  if (!header) return null;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    if (part.slice(0, eq).trim() === name) {
      return decodeURIComponent(part.slice(eq + 1).trim());
    }
  }
  return null;
}

export class PreviewProxyManager {
  private readonly proxies = new Map<number, PreviewEntry>();
  private readonly bindHost: string;

  constructor(bindHost = "127.0.0.1") {
    this.bindHost = bindHost;
  }

  /** Opens (or reuses) an authenticated HTTP+WebSocket proxy for `127.0.0.1:<targetPort>`. */
  async open(
    targetPort: number,
    initialPath?: string,
  ): Promise<{
    targetPort: number;
    proxyPort: number;
    authPath: string;
    token: string;
  }> {
    if (!Number.isInteger(targetPort) || targetPort < 1 || targetPort > 65535) {
      throw RpcError.invalidParams("port must be an integer between 1 and 65535.");
    }
    let entry = this.proxies.get(targetPort);
    if (!entry) {
      entry = await this.createEntry(targetPort);
      this.proxies.set(targetPort, entry);
    }
    this.touch(entry);
    const token = randomBytes(24).toString("base64url");
    entry.tokens.set(token, Date.now() + EXCHANGE_TTL_MS);
    const safeNext =
      initialPath?.startsWith("/") && !initialPath.startsWith("//")
        ? `&next=${encodeURIComponent(initialPath)}`
        : "";
    return {
      targetPort,
      proxyPort: entry.listenPort,
      authPath: `${AUTH_PATH}?token=${encodeURIComponent(token)}${safeNext}`,
      token,
    };
  }

  /** Handles an HTTP request forwarded under a mounted prefix (e.g. Tailscale Serve). */
  handleMountedHttp(
    targetPort: number,
    strippedUrl: string,
    req: IncomingMessage,
    res: ServerResponse,
    mountPrefix: string,
  ): boolean {
    const entry = this.proxies.get(targetPort);
    if (!entry) return false;
    this.handleHttp(entry, req, res, strippedUrl, mountPrefix);
    return true;
  }

  /** Handles a WebSocket HMR upgrade forwarded under a mounted prefix. */
  handleMountedUpgrade(
    targetPort: number,
    strippedUrl: string,
    req: IncomingMessage,
    socket: Socket,
    head: Buffer,
  ): boolean {
    const entry = this.proxies.get(targetPort);
    if (!entry) return false;
    this.handleUpgrade(entry, req, socket, head, strippedUrl);
    return true;
  }

  async close(targetPort: number): Promise<boolean> {
    const entry = this.proxies.get(targetPort);
    if (!entry) return false;
    this.proxies.delete(targetPort);
    clearTimeout(entry.idleTimer);
    await new Promise<void>((resolve) => entry.server.close(() => resolve()));
    return true;
  }

  async closeAll(): Promise<void> {
    await Promise.all([...this.proxies.keys()].map((port) => this.close(port)));
  }

  list(): { targetPort: number; proxyPort: number }[] {
    return [...this.proxies.values()].map((e) => ({
      targetPort: e.targetPort,
      proxyPort: e.listenPort,
    }));
  }

  private touch(entry: PreviewEntry): void {
    entry.lastActive = Date.now();
    clearTimeout(entry.idleTimer);
    entry.idleTimer = setTimeout(() => {
      void this.close(entry.targetPort);
    }, IDLE_TTL_MS);
    entry.idleTimer.unref?.();
  }

  private isAuthorized(entry: PreviewEntry, req: IncomingMessage): boolean {
    const cookie = parseCookie(req.headers.cookie, COOKIE_NAME);
    return cookie !== null && sameSecret(cookie, entry.sessionSecret);
  }

  private async createEntry(targetPort: number): Promise<PreviewEntry> {
    const sessionSecret = randomBytes(32).toString("base64url");
    const tokens = new Map<string, number>();

    const entry: PreviewEntry = {
      targetPort,
      listenPort: 0,
      server: null as unknown as Server,
      sessionSecret,
      tokens,
      lastActive: Date.now(),
      idleTimer: setTimeout(() => {}, IDLE_TTL_MS),
    };
    clearTimeout(entry.idleTimer);

    const server = createServer((req, res) => {
      this.handleHttp(entry, req, res);
    });
    server.on("upgrade", (req, socket, head) => {
      this.handleUpgrade(entry, req, socket as Socket, head);
    });
    entry.server = server;

    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, this.bindHost, () => {
        server.off("error", reject);
        resolve();
      });
    });
    const addr = server.address();
    if (!addr || typeof addr === "string") {
      throw new Error("Could not allocate preview proxy port.");
    }
    entry.listenPort = addr.port;
    return entry;
  }

  private handleHttp(
    entry: PreviewEntry,
    req: IncomingMessage,
    res: ServerResponse,
    overrideUrl?: string,
    mountPrefix = "",
  ): void {
    this.touch(entry);
    const effectiveUrl = overrideUrl ?? req.url ?? "/";
    const parsed = new URL(effectiveUrl, "http://127.0.0.1");

    // One-time token -> HttpOnly cookie exchange.
    if (parsed.pathname === AUTH_PATH) {
      const token = parsed.searchParams.get("token") ?? "";
      const expires = entry.tokens.get(token);
      const now = Date.now();
      for (const [k, exp] of entry.tokens) {
        if (exp <= now) entry.tokens.delete(k);
      }
      if (!expires || expires <= now) {
        res.writeHead(403, { "Content-Type": "text/plain; charset=utf-8" });
        res.end("Invalid or expired preview token.");
        return;
      }
      entry.tokens.delete(token);
      const next = parsed.searchParams.get("next") ?? "/";
      const safeNext = next.startsWith("/") && !next.startsWith("//") ? next : "/";
      const cookiePath = mountPrefix ? `${mountPrefix}/` : "/";
      const location = mountPrefix ? `${mountPrefix}${safeNext}` : safeNext;
      res.writeHead(302, {
        "Set-Cookie": `${COOKIE_NAME}=${encodeURIComponent(entry.sessionSecret)}; Path=${cookiePath}; HttpOnly; SameSite=Lax`,
        Location: location,
        "Cache-Control": "no-store",
      });
      res.end();
      return;
    }

    if (!this.isAuthorized(entry, req)) {
      res.writeHead(401, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Unauthorized preview session.");
      return;
    }

    const headers = { ...req.headers, host: `127.0.0.1:${entry.targetPort}` };
    delete headers["cookie"];
    const upstream = httpRequest(
      {
        host: "127.0.0.1",
        port: entry.targetPort,
        method: req.method,
        path: effectiveUrl,
        headers,
      },
      (upRes) => {
        res.writeHead(upRes.statusCode ?? 502, upRes.headers);
        upRes.pipe(res);
      },
    );
    upstream.on("error", () => {
      if (!res.headersSent) {
        res.writeHead(502, { "Content-Type": "text/plain; charset=utf-8" });
      }
      res.end(`Preview target 127.0.0.1:${entry.targetPort} is unavailable.`);
    });
    req.pipe(upstream);
  }

  private handleUpgrade(
    entry: PreviewEntry,
    req: IncomingMessage,
    clientSocket: Socket,
    head: Buffer,
    overrideUrl?: string,
  ): void {
    this.touch(entry);
    if (!this.isAuthorized(entry, req)) {
      clientSocket.write("HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n");
      clientSocket.destroy();
      return;
    }
    const effectiveUrl = overrideUrl ?? req.url ?? "/";
    const upstream = netConnect(entry.targetPort, "127.0.0.1", () => {
      // Reconstruct the HTTP upgrade request line & headers cleanly.
      const lines = [`${req.method ?? "GET"} ${effectiveUrl} HTTP/1.1`];
      for (const [key, value] of Object.entries(req.headers)) {
        if (value === undefined || key.toLowerCase() === "cookie") continue;
        const headerVal =
          key.toLowerCase() === "host"
            ? `127.0.0.1:${entry.targetPort}`
            : Array.isArray(value)
              ? value.join(", ")
              : value;
        lines.push(`${key}: ${headerVal}`);
      }
      upstream.write(`${lines.join("\r\n")}\r\n\r\n`);
      if (head.length > 0) upstream.write(head);
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });
    upstream.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => upstream.destroy());
  }
}

export const previewProxies = new PreviewProxyManager();
