import { describe, expect, test } from "vitest";
import { JsonRpcPeer } from "../src/acp/jsonrpc.ts";
import { agyRecord } from "../src/herdr/agy.ts";
import { resumeArgs } from "../src/herdr/aliases.ts";
import { isSafeSessionId, locateRecord } from "../src/herdr/records.ts";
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
});
