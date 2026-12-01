import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { afterEach, describe, expect, it } from "vitest";
import { WebSocket, WebSocketServer } from "ws";
import {
  PreviewProxyManager,
  rewriteLocationHeader,
  rewriteSetCookiePath,
  stripBayaCookie,
} from "../src/workspace/preview_proxy.ts";

const closers: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  while (closers.length > 0) {
    await closers.pop()!();
  }
});

describe("PreviewProxy reverse proxy & HMR WebSocket upgrade", () => {
  it("strips only baya_preview cookie and preserves upstream app cookies", () => {
    expect(stripBayaCookie("session=abc; baya_preview=secret123; theme=dark")).toBe(
      "session=abc; theme=dark",
    );
    expect(stripBayaCookie("baya_preview=only")).toBe("");
    expect(stripBayaCookie(undefined)).toBe("");
  });

  it("rewrites upstream Location redirects and Set-Cookie paths into mountPrefix", () => {
    const prefix = "/baya-pair/wsl/preview/5173";
    expect(rewriteLocationHeader("/dashboard?tab=1", 5173, prefix)).toBe(
      `${prefix}/dashboard?tab=1`,
    );
    expect(rewriteLocationHeader("http://127.0.0.1:5173/auth", 5173, prefix)).toBe(
      `${prefix}/auth`,
    );
    expect(rewriteLocationHeader("https://external.example.com/a", 5173, prefix)).toBe(
      "https://external.example.com/a",
    );
    expect(rewriteSetCookiePath("sid=1; Path=/; Domain=localhost; HttpOnly", prefix)).toBe(
      `sid=1; Path=${prefix}/; HttpOnly`,
    );
  });

  it("exchanges one-time token for HttpOnly cookie and proxies HMR WebSocket with rewritten Origin", async () => {
    let seenWsOrigin = "";
    let seenWsCookie = "";
    let seenHttpCookie = "";

    const targetServer = createServer((req, res) => {
      seenHttpCookie = String(req.headers.cookie ?? "");
      if (req.url === "/redirect") {
        res.writeHead(302, { Location: "/app" });
        res.end();
        return;
      }
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end("ok");
    });
    const wss = new WebSocketServer({ noServer: true });
    targetServer.on("upgrade", (req, socket, head) => {
      seenWsOrigin = String(req.headers.origin ?? "");
      seenWsCookie = String(req.headers.cookie ?? "");
      wss.handleUpgrade(req, socket, head, (ws) => {
        ws.on("message", (msg) => ws.send(`hmr:${msg.toString()}`));
      });
    });
    await new Promise<void>((r) => targetServer.listen(0, "127.0.0.1", () => r()));
    closers.push(() => new Promise<void>((r) => targetServer.close(() => r())));
    const targetPort = (targetServer.address() as AddressInfo).port;

    const manager = new PreviewProxyManager();
    closers.push(() => manager.closeAll());
    const opened = await manager.open(targetPort, "phone-1", "/");

    // 1. Exchange one-time token for HttpOnly baya_preview cookie.
    const authRes = await fetch(`http://127.0.0.1:${opened.proxyPort}${opened.authPath}`, {
      redirect: "manual",
    });
    expect(authRes.status).toBe(302);
    const setCookie = authRes.headers.get("set-cookie") ?? "";
    const cookiePair = setCookie.split(";")[0]!;
    expect(cookiePair.startsWith("baya_preview=")).toBe(true);

    // 2. HTTP request strips baya_preview while keeping upstream app cookie.
    const appRes = await fetch(`http://127.0.0.1:${opened.proxyPort}/`, {
      headers: { Cookie: `${cookiePair}; dev_sid=xyz` },
    });
    expect(appRes.status).toBe(200);
    expect(await appRes.text()).toBe("ok");
    expect(seenHttpCookie).toBe("dev_sid=xyz");

    // 3. HMR WebSocket upgrade rewrites external Origin to loopback and pipes messages.
    const ws = new WebSocket(`ws://127.0.0.1:${opened.proxyPort}/__vite_hmr`, {
      headers: {
        Origin: "https://phone.tail1234.ts.net",
        Cookie: `${cookiePair}; dev_sid=xyz`,
      },
    });
    closers.push(() => {
      ws.close();
    });
    const echo = await new Promise<string>((resolve, reject) => {
      ws.once("open", () => ws.send("ping"));
      ws.once("message", (data) => resolve(data.toString()));
      ws.once("error", reject);
    });
    expect(echo).toBe("hmr:ping");
    expect(seenWsOrigin).toBe(`http://127.0.0.1:${targetPort}`);
    expect(seenWsCookie).toBe("dev_sid=xyz");
  });
});
