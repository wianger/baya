import { createConnection } from "node:net";
import { describe, expect, test } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import { JsonRpcPeer } from "../src/acp/jsonrpc.ts";
import { ControlServer } from "../src/control/server.ts";
import { agyRecord } from "../src/herdr/agy.ts";
import { resumeArgs } from "../src/herdr/aliases.ts";
import { isSafeSessionId, locateRecord } from "../src/herdr/records.ts";
import { adbConnect } from "../src/integrations/adb.ts";
import { spawnPlan } from "../src/process/spawn.ts";
import { type HostInfo, TailnetPairingServer } from "../src/tailnet/pairing_server.ts";
import type { DirectServer } from "../src/transport/direct_server.ts";

describe("Host P0 security guards", () => {
  test("Windows batch spawn escapes cmd.exe metacharacters and rejects newlines", () => {
    const plan = spawnPlan("C:\\tools\\agent.cmd", ["hello&calc", "%USERPROFILE%", "a|b"], "win32");
    expect(plan.shellWrapper).toBe(true);
    expect(plan.command).toBe(process.env["ComSpec"]?.trim() || "cmd.exe");
    const cmdLine = plan.prefixArgs[3] ?? "";
    expect(cmdLine).toContain("hello^&calc");
    expect(cmdLine).toContain("^%USERPROFILE^%");
    expect(cmdLine).toContain("a^|b");
    expect(() => spawnPlan("C:\\tools\\agent.cmd", ["ok\ncalc"], "win32")).toThrow(/newline/);
  });

  test("session ids reject path traversal and shell metacharacters", () => {
    expect(isSafeSessionId("550e8400-e29b-41d4-a716-446655440000")).toBe(true);
    expect(isSafeSessionId("../../../etc/passwd")).toBe(false);
    expect(isSafeSessionId("abc$(whoami)")).toBe(false);
    expect(isSafeSessionId("abc;rm -rf /")).toBe(false);
    expect(locateRecord("claude", "../../evil", "/tmp")).toBeNull();
    expect(agyRecord("../../evil")).toBeNull();
    expect(resumeArgs("claude", "$(id)", false)).toBeNull();
    expect(resumeArgs("codex", "a/b", true)).toBeNull();
  });

  test("JsonRpcPeer isolates throwing notification handlers", () => {
    const peer = new JsonRpcPeer({
      write: () => {},
      onRequest: async () => ({}),
      onNotification: () => {
        throw new Error("boom");
      },
    });
    expect(() => peer.receive({ jsonrpc: "2.0", method: "test/notify", params: {} })).not.toThrow();
  });

  test("TailnetPairingServer supports POST /pair and sets Cache-Control: no-store", async () => {
    const self = { dnsName: "box.tail.ts.net", name: "box", login: "me@github" };
    const info: HostInfo = { label: "linux", name: "BOX", key: "a2V5" };
    const server = new TailnetPairingServer(
      info,
      async () => "baya://pair?t=abc",
      {} as DirectServer,
    );
    const port = 25_000 + Math.floor(Math.random() * 15_000);
    await server.start(self, port);
    try {
      const response = await fetch(`http://127.0.0.1:${port}/baya-pair/linux/pair`, {
        method: "POST",
        headers: { "Tailscale-User-Login": "me@github" },
      });
      expect(response.status).toBe(200);
      expect(response.headers.get("cache-control")).toBe("no-store");
      expect(await response.json()).toEqual({ uri: "baya://pair?t=abc", ...info });
    } finally {
      server.close();
    }
  });

  test("adb rejects leading-dash options and out-of-range ports", async () => {
    await expect(adbConnect("-H:5555")).rejects.toThrow(/ip:port/);
    await expect(adbConnect("127.0.0.1:99999")).rejects.toThrow(/ip:port/);
    await expect(adbConnect("127.0.0.1:0")).rejects.toThrow(/ip:port/);
  });

  test("ControlServer rejects bad tokens and survives abrupt client resets", async () => {
    const server = new ControlServer({} as SessionHub, () => {});
    const info = await server.start();
    try {
      const reply = await new Promise<string>((resolve, reject) => {
        const socket = createConnection({ host: "127.0.0.1", port: info.port }, () => {
          socket.write(`${JSON.stringify({ id: "1", token: "wrong", command: "status" })}\n`);
        });
        let data = "";
        socket.on("data", (chunk) => {
          data += chunk.toString("utf8");
        });
        socket.on("end", () => resolve(data));
        socket.on("error", reject);
      });
      expect(JSON.parse(reply)).toEqual({ id: "1", ok: false, error: "Unauthorized." });

      // Abrupt reset without sending a line must not crash the server.
      await new Promise<void>((resolve) => {
        const socket = createConnection({ host: "127.0.0.1", port: info.port }, () => {
          socket.resetAndDestroy();
          setTimeout(resolve, 20);
        });
      });
    } finally {
      await server.close();
    }
  });
});
