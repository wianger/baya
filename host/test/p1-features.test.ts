import { createServer } from "node:http";
import { afterEach, describe, expect, test } from "vitest";
import { WebSocket, WebSocketServer } from "ws";
import { parseGhosttyTheme } from "../src/herdr/theme.ts";
import {
  CodexAppServerClient,
  type CodexThreadEvent,
  type CodexTransport,
  mapCodexApprovalRequest,
  mapCodexNotification,
} from "../src/integrations/codex_app_server.ts";
import { parseHunks } from "../src/workspace/git.ts";
import { PreviewProxyManager } from "../src/workspace/preview_proxy.ts";

describe("Ghostty desktop theme parser", () => {
  test("extracts background, foreground, cursor, and sparse ANSI palette", () => {
    const theme = parseGhosttyTheme(
      `
# User Ghostty config
background = #1e1e2e
foreground = cdd6f4
cursor-color = #f5e0dc
palette = 0=#45475a
palette = 4=#89b4fa
palette = 15=#a6adc8
palette = 999=#ffffff
font-size = 13
`,
      "/home/u/.config/ghostty/config",
    );
    expect(theme).toEqual({
      background: "#1E1E2E",
      foreground: "#CDD6F4",
      cursor: "#F5E0DC",
      palette: {
        "0": "#45475A",
        "4": "#89B4FA",
        "15": "#A6ADC8",
      },
      source: "/home/u/.config/ghostty/config",
    });
    expect(parseGhosttyTheme("# no colors here\nfont-size = 14\n", "empty")).toBeNull();
  });
});

describe("pre-computed intra-line word diff spans", () => {
  test("annotates paired removed and added lines with exact changed character ranges", () => {
    const patch = [
      "@@ -10,3 +10,3 @@",
      " const host = '127.0.0.1';",
      "-const port = 3000;",
      "+const port = 8080;",
      " export { host, port };",
    ].join("\n");
    const hunks = parseHunks(patch);
    expect(hunks).toHaveLength(1);
    const del = hunks[0]!.lines[1]!;
    const add = hunks[0]!.lines[2]!;
    expect(del.spans).toEqual([[13, 16]]);
    expect(add.spans).toEqual([[13, 16]]);
    expect(del.text.slice(13, 16)).toBe("300");
    expect(add.text.slice(13, 16)).toBe("808");
  });
});

describe("PreviewProxyManager (cookie-auth HTTP + WebSocket HMR)", () => {
  const manager = new PreviewProxyManager("127.0.0.1");
  afterEach(async () => {
    await manager.closeAll();
  });

  test("exchanges one-time token for HttpOnly cookie and proxies HTTP + WebSocket upgrades", async () => {
    // Spin up a mock Vite-like upstream HTTP + WebSocket HMR server.
    const upstream = createServer((req, res) => {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`upstream:${req.url}:${req.headers.cookie ?? "no-cookie"}`);
    });
    const wss = new WebSocketServer({ server: upstream });
    wss.on("connection", (ws) => {
      ws.on("message", (data) => ws.send(`hmr:${data.toString()}`));
    });
    await new Promise<void>((resolve) => upstream.listen(0, "127.0.0.1", () => resolve()));
    const upstreamPort = (upstream.address() as { port: number }).port;

    try {
      const [opened, other] = await Promise.all([
        manager.open(upstreamPort, "phone-a"),
        manager.open(upstreamPort, "phone-b"),
      ]);
      expect(other.proxyPort).toBe(opened.proxyPort);
      const base = `http://127.0.0.1:${opened.proxyPort}`;

      // Unauthenticated HTTP request is rejected.
      const unauth = await fetch(`${base}/index.html`);
      expect(unauth.status).toBe(401);

      // Exchange one-time token for HttpOnly session cookie.
      const auth = await fetch(`${base}${opened.authPath}`, { redirect: "manual" });
      expect(auth.status).toBe(302);
      const setCookie = auth.headers.get("set-cookie") ?? "";
      expect(setCookie).toContain("baya_preview=");
      expect(setCookie).toContain("HttpOnly");
      const cookieHeader = setCookie.split(";")[0]!;

      // Token is strictly one-time use.
      const replay = await fetch(`${base}${opened.authPath}`, { redirect: "manual" });
      expect(replay.status).toBe(403);

      // Authenticated HTTP request reaches upstream without leaking the proxy cookie.
      const proxied = await fetch(`${base}/hello`, { headers: { Cookie: cookieHeader } });
      expect(proxied.status).toBe(200);
      expect(await proxied.text()).toBe("upstream:/hello:no-cookie");

      // Authenticated WebSocket HMR upgrade tunnels bidirectionally.
      const ws = new WebSocket(`ws://127.0.0.1:${opened.proxyPort}/hmr`, {
        headers: { Cookie: cookieHeader },
      });
      const reply = await new Promise<string>((resolve, reject) => {
        ws.once("open", () => ws.send("ping"));
        ws.once("message", (msg) => resolve(msg.toString()));
        ws.once("error", reject);
      });
      expect(reply).toBe("hmr:ping");
      const secondAuth = await fetch(`${base}${other.authPath}`, { redirect: "manual" });
      const otherCookie = secondAuth.headers.get("set-cookie")!.split(";")[0]!;
      expect(otherCookie).not.toBe(cookieHeader);
      const unused = await manager.open(upstreamPort, "phone-a");
      const ended = new Promise<void>((resolve) => ws.once("close", () => resolve()));
      manager.revokeUnpaired((device) => device !== "phone-a");
      await ended;
      expect((await fetch(`${base}${unused.authPath}`, { redirect: "manual" })).status).toBe(403);
      expect((await fetch(`${base}/hello`, { headers: { Cookie: cookieHeader } })).status).toBe(
        401,
      );
      expect((await fetch(`${base}/hello`, { headers: { Cookie: otherCookie } })).status).toBe(200);
    } finally {
      wss.close();
      await new Promise<void>((resolve) => upstream.close(() => resolve()));
    }
  });
});

describe("CodexAppServerClient", () => {
  test("handshakes, resumes thread, sends turns, streams deltas, and interrupts", async () => {
    const sent: Record<string, unknown>[] = [];
    let emitLine: (line: string) => void = () => {};
    const fakeTransport: CodexTransport = {
      send(line) {
        const msg = JSON.parse(line) as Record<string, unknown>;
        sent.push(msg);
        if (msg["method"] === "initialize") {
          emitLine(JSON.stringify({ jsonrpc: "2.0", id: msg["id"], result: {} }));
        } else if (msg["method"] === "thread/resume") {
          emitLine(
            JSON.stringify({ jsonrpc: "2.0", id: msg["id"], result: { thread: { id: "th_1" } } }),
          );
        } else if (msg["method"] === "turn/start") {
          emitLine(
            JSON.stringify({ jsonrpc: "2.0", id: msg["id"], result: { turn: { id: "turn_9" } } }),
          );
        } else if (msg["method"] === "turn/interrupt" || msg["method"] === "thread/unsubscribe") {
          emitLine(JSON.stringify({ jsonrpc: "2.0", id: msg["id"], result: {} }));
        }
      },
      onLine(handler) {
        emitLine = handler;
      },
      onClose() {},
      close() {},
    };

    const client = new CodexAppServerClient(() => fakeTransport);
    const events: unknown[] = [];
    const unsub = client.subscribe("th_1", (e) => events.push(e));

    expect(await client.resumeThread("th_1", "/repo")).toBe(true);
    const { turnId } = await client.sendTurn("th_1", "fix tests");
    expect(turnId).toBe("turn_9");

    emitLine(
      JSON.stringify({
        jsonrpc: "2.0",
        method: "item/agentMessage/delta",
        params: { threadId: "th_1", turnId: "turn_9", itemId: "it_1", delta: "Done!" },
      }),
    );
    emitLine(
      JSON.stringify({
        jsonrpc: "2.0",
        method: "turn/completed",
        params: { threadId: "th_1", turn: { id: "turn_9", status: "completed" } },
      }),
    );

    expect(events).toHaveLength(2);
    expect(
      mapCodexNotification("item/reasoning/summaryTextDelta", {
        threadId: "th_1",
        delta: "thinking",
      }),
    ).toEqual({
      threadId: "th_1",
      update: {
        sessionUpdate: "agent_thought_chunk",
        content: { type: "text", text: "thinking" },
      },
    });

    await client.interrupt("th_1", "turn_9");
    unsub();
    await client.unsubscribe("th_1");
    client.close();
    expect(sent.map((m) => m["method"])).toEqual([
      "initialize",
      "initialized",
      "thread/resume",
      "turn/start",
      "turn/interrupt",
      "thread/unsubscribe",
    ]);
  });

  test("maps server approval requests and responds with structured decisions", async () => {
    const sent: Record<string, unknown>[] = [];
    let emitLine: (line: string) => void = () => {};
    const fakeTransport: CodexTransport = {
      send(line) {
        const msg = JSON.parse(line) as Record<string, unknown>;
        sent.push(msg);
        if (msg["method"] === "initialize" || msg["method"] === "thread/resume") {
          emitLine(JSON.stringify({ jsonrpc: "2.0", id: msg["id"], result: {} }));
        }
      },
      onLine(handler) {
        emitLine = handler;
      },
      onClose() {},
      close() {},
    };

    const client = new CodexAppServerClient(() => fakeTransport);
    const events: CodexThreadEvent[] = [];
    const unsub = client.subscribe("th_2", (e) => events.push(e));
    expect(await client.resumeThread("th_2", "/repo")).toBe(true);

    emitLine(
      JSON.stringify({
        jsonrpc: "2.0",
        id: 77,
        method: "item/commandExecution/requestApproval",
        params: { threadId: "th_2", command: "rm -rf build", cwd: "/repo", reason: "clean build" },
      }),
    );
    expect(events).toHaveLength(1);
    expect(events[0]?.approvalRequest).toEqual({
      requestId: 77,
      threadId: "th_2",
      kind: "command",
      tool: "Bash",
      input: { command: "rm -rf build", cwd: "/repo", description: "clean build" },
    });

    client.respondApproval(77, "acceptForSession");
    expect(sent.at(-1)).toEqual({
      jsonrpc: "2.0",
      id: 77,
      result: { decision: "acceptForSession" },
    });

    expect(
      mapCodexApprovalRequest("req_2", "item/fileChange/requestApproval", {
        threadId: "th_2",
        grantRoot: "/repo/src",
        reason: "patch file",
      }),
    ).toEqual({
      threadId: "th_2",
      approvalRequest: {
        requestId: "req_2",
        threadId: "th_2",
        kind: "file_change",
        tool: "Edit",
        input: { file_path: "/repo/src", description: "patch file" },
      },
    });

    unsub();
    client.close();
  });
});
