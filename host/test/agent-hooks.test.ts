import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { Json } from "../src/acp/jsonrpc.ts";
import { HookHttpServer } from "../src/control/hook_server.ts";
import { installAgentHooks } from "../src/integrations/agent_hooks.ts";

function runNodeScript(
  scriptPath: string,
  args: string[],
  env: NodeJS.ProcessEnv,
  stdinText = "",
): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [scriptPath, ...args], {
      env,
      stdio: ["pipe", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => {
      stdout += String(d);
    });
    child.stderr.on("data", (d) => {
      stderr += String(d);
    });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
    child.stdin.end(stdinText);
  });
}

describe("non-Claude agent hook installer & bridge script", () => {
  const dirs: string[] = [];

  afterEach(() => {
    for (const dir of dirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function makeDir(prefix: string): string {
    const dir = mkdtempSync(join(tmpdir(), prefix));
    dirs.push(dir);
    return dir;
  }

  it("installs bridge, Pi extension, env file, and auto-installs Pi shim when ~/.pi/agent exists", () => {
    const bayaHome = makeDir("baya-hooks-home-");
    const userHome = makeDir("baya-user-home-");
    mkdirSync(join(userHome, ".pi", "agent"), { recursive: true });

    const first = installAgentHooks(
      { port: 41937, token: "tok_test_12345678901234567890" },
      {
        bayaHome,
        homeDir: userHome,
      },
    );
    expect(first.changed).toBe(true);
    expect(first.piAutoInstalled).toBe(true);
    expect(existsSync(first.bridgePath)).toBe(true);
    expect(existsSync(first.piExtensionPath)).toBe(true);
    expect(existsSync(first.envPath)).toBe(true);
    expect(existsSync(join(userHome, ".pi", "agent", "extensions", "baya-bridge.mjs"))).toBe(true);
    expect(readFileSync(first.envPath, "utf8")).toContain("http://127.0.0.1:41937");

    // Second run is strictly idempotent.
    const second = installAgentHooks(
      { port: 41937, token: "tok_test_12345678901234567890" },
      {
        bayaHome,
        homeDir: userHome,
      },
    );
    expect(second.changed).toBe(false);
  });

  it("executes baya-hook-bridge.mjs against a live HookHttpServer for dsh/agy events", async () => {
    const bayaHome = makeDir("baya-bridge-e2e-");
    const received: Array<{ agent: string; payload: Json }> = [];
    const server = new HookHttpServer(
      {
        ask: async () => null,
        receiveHookEvent: (agent, payload) => {
          received.push({ agent, payload });
          return true;
        },
      },
      { configPath: join(bayaHome, "runtime", "hook.json"), port: 0 },
    );
    const endpoint = await server.start();
    try {
      const installed = installAgentHooks(
        { port: endpoint.port, token: endpoint.token },
        { bayaHome, homeDir: bayaHome },
      );
      const res = await runNodeScript(
        installed.bridgePath,
        ["--agent", "dsh", "--event", "tool_call", "--cwd", "/tmp/demo-repo", "--tool", "bash"],
        { ...process.env, BAYA_HOME: bayaHome },
        JSON.stringify({ session_id: "sess-dsh-1" }),
      );
      expect(res.code).toBe(0);
      expect(JSON.parse(res.stdout)).toEqual({ ok: true, delivered: true });
      expect(received).toHaveLength(1);
      expect(received[0]!.agent).toBe("dsh");
      expect(received[0]!.payload["event"]).toBe("tool_call");
      expect(received[0]!.payload["cwd"]).toBe("/tmp/demo-repo");
      expect(received[0]!.payload["tool_name"]).toBe("bash");
      expect(received[0]!.payload["session_id"]).toBe("sess-dsh-1");
    } finally {
      await server.close();
    }
  });
});
