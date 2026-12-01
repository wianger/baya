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
import { randomBytes } from "node:crypto";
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
  tokens: Map<string, { device: string; expires: number }>;
  access: Map<string, PreviewAccess>;
  idleTimer: NodeJS.Timeout;
}

interface PreviewAccess {
  device: string;
  active: Set<() => void>;
}

function parseCookie(header: string | undefined, name: string): string | null {
  if (!header) return null;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    if (part.slice(0, eq).trim() === name) {
      return part.slice(eq + 1).trim();
    }
  }
  return null;
}

export class PreviewProxyManager {
  private readonly proxies = new Map<number, PreviewEntry>();
  private readonly opening = new Map<number, Promise<PreviewEntry>>();
  private readonly bindHost: string;

  constructor(bindHost = "127.0.0.1") {
    this.bindHost = bindHost;
  }

  /** Opens (or reuses) an authenticated HTTP+WebSocket proxy for `127.0.0.1:<targetPort>`. */
  async open(
    targetPort: number,
    device: string,
    initialPath?: string,
    stillPaired: () => boolean = () => true,
  ): Promise<{
    targetPort: number;
    proxyPort: number;
    authPath: string;
    token: string;
  }> {
    if (!Number.isInteger(targetPort) || targetPort < 1 || targetPort > 65535) {
      throw RpcError.invalidParams("port must be an integer between 1 and 65535.");
    }
    if (targetPort === 7480 || targetPort === 7481) {
      throw RpcError.invalidParams("Refusing to proxy Baya's internal service port.");
    }
    if (!stillPaired()) throw new RpcError(-32000, "This phone is no longer paired.");
    let entry = this.proxies.get(targetPort);
    if (!entry) {
      let opening = this.opening.get(targetPort);
      if (!opening) {
        opening = this.createEntry(targetPort)
          .then((created) => {
            this.proxies.set(targetPort, created);
            this.touch(created);
            return created;
          })
          .finally(() => this.opening.delete(targetPort));
        this.opening.set(targetPort, opening);
      }
      entry = await opening;
    }
    if (!stillPaired()) throw new RpcError(-32000, "This phone is no longer paired.");
    this.touch(entry);
    const token = randomBytes(24).toString("base64url");
    const now = Date.now();
    for (const [key, invite] of entry.tokens) {
      if (invite.expires <= now) entry.tokens.delete(key);
    }
    entry.tokens.set(token, { device, expires: now + EXCHANGE_TTL_MS });
    const safeNext =
      initialPath?.startsWith("/") && !initialPath.startsWith("//") && !initialPath.includes("\\")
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
    for (const access of entry.access.values()) {
      for (const close of access.active) close();
    }
    entry.access.clear();
    entry.tokens.clear();
    await new Promise<void>((resolve) => entry.server.close(() => resolve()));
    return true;
  }

  async closeAll(): Promise<void> {
    await Promise.all([...this.proxies.keys()].map((port) => this.close(port)));
  }

  revokeUnpaired(isPaired: (device: string) => boolean): void {
    for (const entry of this.proxies.values()) {
      for (const [token, invite] of entry.tokens) {
        if (!isPaired(invite.device)) entry.tokens.delete(token);
      }
      for (const [secret, access] of entry.access) {
        if (isPaired(access.device)) continue;
        entry.access.delete(secret);
        for (const close of access.active) close();
      }
    }
  }

  list(): { targetPort: number; proxyPort: number }[] {
    return [...this.proxies.values()].map((e) => ({
      targetPort: e.targetPort,
      proxyPort: e.listenPort,
    }));
  }

  private touch(entry: PreviewEntry): void {
    clearTimeout(entry.idleTimer);
    entry.idleTimer = setTimeout(() => {
      void this.close(entry.targetPort);
    }, IDLE_TTL_MS);
    entry.idleTimer.unref?.();
  }

  private authorizedAccess(entry: PreviewEntry, req: IncomingMessage): PreviewAccess | undefined {
    const cookie = parseCookie(req.headers.cookie, COOKIE_NAME);
    return cookie === null ? undefined : entry.access.get(cookie);
  }

  private async createEntry(targetPort: number): Promise<PreviewEntry> {
    const entry: PreviewEntry = {
      targetPort,
      listenPort: 0,
      server: null as unknown as Server,
      tokens: new Map(),
      access: new Map(),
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
    const effectiveUrl = overrideUrl ?? req.url ?? "/";
    let parsed: URL;
    try {
      parsed = new URL(effectiveUrl, "http://127.0.0.1");
    } catch {
      res.writeHead(400, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Invalid preview URL.");
      return;
    }

    // One-time token -> HttpOnly cookie exchange.
    if (parsed.pathname === AUTH_PATH) {
      const token = parsed.searchParams.get("token") ?? "";
      const invite = entry.tokens.get(token);
      entry.tokens.delete(token);
      if (!invite || invite.expires <= Date.now()) {
        res.writeHead(403, { "Content-Type": "text/plain; charset=utf-8" });
        res.end("Invalid or expired preview token.");
        return;
      }
      this.touch(entry);
      let secret = [...entry.access].find(([, access]) => access.device === invite.device)?.[0];
      if (!secret) {
        secret = randomBytes(32).toString("base64url");
        entry.access.set(secret, { device: invite.device, active: new Set() });
      }
      const next = parsed.searchParams.get("next") ?? "/";
      const safeNext =
        next.startsWith("/") && !next.startsWith("//") && !next.includes("\\") ? next : "/";
      const cookiePath = mountPrefix ? `${mountPrefix}/` : "/";
      const location = mountPrefix ? `${mountPrefix}${safeNext}` : safeNext;
      const isHttps =
        req.headers["x-forwarded-proto"] === "https" ||
        typeof req.headers["tailscale-user-login"] === "string";
      const secureFlag = isHttps ? "; Secure" : "";
      res.writeHead(302, {
        "Set-Cookie": `${COOKIE_NAME}=${secret}; Path=${cookiePath}; HttpOnly; SameSite=Lax${secureFlag}`,
        Location: location,
        "Cache-Control": "no-store",
      });
      res.end();
      return;
    }

    const access = this.authorizedAccess(entry, req);
    if (!access) {
      res.writeHead(401, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Unauthorized preview session.");
      return;
    }
    this.touch(entry);

    const strippedCookie = stripBayaCookie(req.headers.cookie);
    const origHost = typeof req.headers.host === "string" ? req.headers.host : "";
    const origProto =
      typeof req.headers["x-forwarded-proto"] === "string"
        ? req.headers["x-forwarded-proto"]
        : typeof req.headers["tailscale-user-login"] === "string"
          ? "https"
          : "http";
    const headers: Record<string, string | string[] | undefined> = {
      ...req.headers,
      host: `127.0.0.1:${entry.targetPort}`,
      ...(origHost ? { "x-forwarded-host": origHost } : {}),
      "x-forwarded-proto": origProto,
      ...(mountPrefix ? { "x-forwarded-prefix": mountPrefix } : {}),
    };
    if (strippedCookie) {
      headers["cookie"] = strippedCookie;
    } else {
      delete headers["cookie"];
    }
    if (typeof headers["origin"] === "string") {
      headers["origin"] = `http://127.0.0.1:${entry.targetPort}`;
    }
    for (const key of Object.keys(headers)) {
      if (key.toLowerCase().startsWith("tailscale-")) delete headers[key];
    }
    const upstream = httpRequest(
      {
        host: "127.0.0.1",
        port: entry.targetPort,
        method: req.method,
        path: effectiveUrl,
        headers,
      },
      (upRes) => {
        const outHeaders: Record<string, string | string[] | undefined> = {
          ...upRes.headers,
          "cache-control": "no-store",
        };
        if (mountPrefix) {
          if (typeof outHeaders["location"] === "string") {
            outHeaders["location"] = rewriteLocationHeader(
              outHeaders["location"],
              entry.targetPort,
              mountPrefix,
            );
          }
          if (outHeaders["set-cookie"]) {
            const list = Array.isArray(outHeaders["set-cookie"])
              ? outHeaders["set-cookie"]
              : [outHeaders["set-cookie"]];
            outHeaders["set-cookie"] = list.map((c) => rewriteSetCookiePath(c, mountPrefix));
          }
        }
        res.writeHead(upRes.statusCode ?? 502, outHeaders);
        upRes.pipe(res);
      },
    );
    upstream.on("error", () => {
      if (!res.headersSent) {
        res.writeHead(502, { "Content-Type": "text/plain; charset=utf-8" });
      }
      res.end(`Preview target 127.0.0.1:${entry.targetPort} is unavailable.`);
    });
    const close = () => {
      res.destroy();
      upstream.destroy();
    };
    access.active.add(close);
    res.once("close", () => {
      access.active.delete(close);
      upstream.destroy();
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
    const access = this.authorizedAccess(entry, req);
    if (!access) {
      clientSocket.write("HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n");
      clientSocket.destroy();
      return;
    }
    this.touch(entry);
    const effectiveUrl = overrideUrl ?? req.url ?? "/";
    const upstream = netConnect(entry.targetPort, "127.0.0.1", () => {
      // Reconstruct the HTTP upgrade request line & headers cleanly, rewriting
      // Host and Origin to loopback so Vite / Next.js / Webpack HMR servers
      // accept proxied WebSocket upgrades, while stripping only baya_preview.
      const lines = [`${req.method ?? "GET"} ${effectiveUrl} HTTP/1.1`];
      let sawOrigin = false;
      for (const [key, value] of Object.entries(req.headers)) {
        if (value === undefined) continue;
        const lower = key.toLowerCase();
        if (lower.startsWith("tailscale-")) continue;
        if (lower === "cookie") {
          const stripped = stripBayaCookie(Array.isArray(value) ? value.join("; ") : value);
          if (stripped) lines.push(`cookie: ${stripped}`);
          continue;
        }
        if (lower === "origin") {
          sawOrigin = true;
          lines.push(`origin: http://127.0.0.1:${entry.targetPort}`);
          continue;
        }
        const headerVal =
          lower === "host"
            ? `127.0.0.1:${entry.targetPort}`
            : Array.isArray(value)
              ? value.join(", ")
              : value;
        lines.push(`${key}: ${headerVal}`);
      }
      if (!sawOrigin) {
        lines.push(`origin: http://127.0.0.1:${entry.targetPort}`);
      }
      upstream.write(`${lines.join("\r\n")}\r\n\r\n`);
      if (head.length > 0) upstream.write(head);
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });
    upstream.on("error", () => clientSocket.destroy());
    clientSocket.on("error", () => upstream.destroy());
    const close = () => {
      clientSocket.destroy();
      upstream.destroy();
    };
    access.active.add(close);
    clientSocket.once("close", () => {
      access.active.delete(close);
      upstream.destroy();
    });
    upstream.once("close", () => clientSocket.destroy());
  }
}

/** Strips only Baya's proxy auth cookie so upstream dev-app cookies pass through. */
export function stripBayaCookie(raw: string | undefined): string {
  if (!raw) return "";
  return raw
    .split(";")
    .map((part) => part.trim())
    .filter((part) => part.length > 0 && !part.startsWith(`${COOKIE_NAME}=`))
    .join("; ");
}

/** Keeps upstream redirects scoped inside the mounted reverse-proxy prefix. */
export function rewriteLocationHeader(
  location: string,
  targetPort: number,
  mountPrefix: string,
): string {
  if (location.startsWith("/") && !location.startsWith("//")) {
    return location.startsWith(`${mountPrefix}/`) || location === mountPrefix
      ? location
      : `${mountPrefix}${location}`;
  }
  try {
    const u = new URL(location);
    if (
      (u.hostname === "127.0.0.1" || u.hostname === "localhost") &&
      Number(u.port || (u.protocol === "https:" ? 443 : 80)) === targetPort
    ) {
      return `${mountPrefix}${u.pathname}${u.search}${u.hash}`;
    }
  } catch {
    // Non-URL location: leave untouched.
  }
  return location;
}

/** Rewrites upstream Set-Cookie Path=/ to scope within mountPrefix and strips loopback Domain. */
export function rewriteSetCookiePath(cookie: string, mountPrefix: string): string {
  const parts = cookie.split(";").map((p) => p.trim());
  const out: string[] = [];
  let hasPath = false;
  for (const part of parts) {
    if (/^domain=/iu.test(part)) continue;
    if (/^path=/iu.test(part)) {
      hasPath = true;
      const val = part.slice(5).trim();
      const scoped = val.startsWith(mountPrefix)
        ? val
        : `${mountPrefix}${val.startsWith("/") ? val : `/${val}`}`;
      out.push(`Path=${scoped}`);
      continue;
    }
    out.push(part);
  }
  if (!hasPath) out.push(`Path=${mountPrefix}/`);
  return out.join("; ");
}

export const previewProxies = new PreviewProxyManager();
