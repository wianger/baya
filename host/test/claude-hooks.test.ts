import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { Json } from "../src/acp/jsonrpc.ts";
import { HookHttpServer } from "../src/control/hook_server.ts";
import {
  hookOutput,
  hookQuestion,
  installClaudeHooks,
  summarizeSuggestions,
} from "../src/integrations/claude_hooks.ts";

const settings = () => join(mkdtempSync(join(tmpdir(), "claude-")), "settings.json");

describe("Claude Code's hooks for questions on the phone", () => {
  it("are put beside others' hooks, once, and replace an older path", () => {
    const path = settings();
    writeFileSync(
      path,
      JSON.stringify({
        model: "opus",
        hooks: {
          PreToolUse: [{ matcher: "*", hooks: [{ type: "command", command: "herdr-state.sh" }] }],
        },
      }),
    );
    expect(installClaudeHooks(path, '"/old/node" "/old/cli.js" hook claude')).toBe(true);
    expect(installClaudeHooks(path, '"/new/node" "/new/cli.js" hook claude')).toBe(true);
    expect(installClaudeHooks(path, '"/new/node" "/new/cli.js" hook claude')).toBe(false);
    const saved = JSON.parse(readFileSync(path, "utf8"));
    expect(saved.model).toBe("opus");
    expect(saved.hooks.PreToolUse).toEqual([
      { matcher: "*", hooks: [{ type: "command", command: "herdr-state.sh" }] },
      {
        matcher: "AskUserQuestion",
        hooks: [
          { type: "command", command: '"/new/node" "/new/cli.js" hook claude', timeout: 150 },
        ],
      },
    ]);
    expect(saved.hooks.PermissionRequest).toHaveLength(1);
  });

  it("leave settings they can't read alone", () => {
    const path = settings();
    writeFileSync(path, "{ not json");
    expect(installClaudeHooks(path, "x hook claude")).toBe(false);
    expect(readFileSync(path, "utf8")).toBe("{ not json");
  });

  it("ask only for a permission or AskUserQuestion", () => {
    expect(hookQuestion({ hook_event_name: "PreToolUse", tool_name: "Bash" })).toBeNull();
    expect(
      hookQuestion({ hook_event_name: "PermissionRequest", session_id: "s", tool_name: "Bash" }),
    ).toMatchObject({ event: "PermissionRequest", session_id: "s", tool_name: "Bash" });
  });

  it("give Claude Code the phone's answer as it takes it", () => {
    const permission = {
      hook_event_name: "PermissionRequest",
      permission_suggestions: [{ type: "addRules", rules: [{ toolName: "Bash" }] }],
    };
    expect(hookOutput(permission, { decision: "allow" })).toEqual({
      hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "allow" } },
    });
    expect(hookOutput(permission, { decision: "always" })).toMatchObject({
      hookSpecificOutput: {
        decision: { behavior: "allow", updatedPermissions: permission.permission_suggestions },
      },
    });
    expect(hookOutput(permission, { decision: "deny" })).toMatchObject({
      hookSpecificOutput: { decision: { behavior: "deny" } },
    });
    // Defer & no answer: its TUI asks immediately.
    expect(hookOutput(permission, { decision: "defer" })).toBeNull();
    expect(hookOutput(permission, null)).toBeNull();
    expect(
      summarizeSuggestions([
        { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "git:*" }] },
        { type: "setMode", mode: "acceptEdits" },
      ]),
    ).toBe("Bash(git:*), mode: acceptEdits");
    const questions = { questions: [{ question: "Which?", options: [{ label: "A" }] }] };
    expect(
      hookOutput(
        { hook_event_name: "PreToolUse", tool_name: "AskUserQuestion", tool_input: questions },
        { answers: { "Which?": "A" } },
      ),
    ).toEqual({
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        permissionDecision: "allow",
        updatedInput: { ...questions, answers: { "Which?": "A" } },
      },
    });
  });

  const dirs: string[] = [];
  afterEach(() => {
    for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  });

  it("installs native HTTP hooks, replaces legacy command hooks, and preserves others", () => {
    const dir = mkdtempSync(join(tmpdir(), "claude-http-"));
    dirs.push(dir);
    const path = join(dir, "settings.json");
    writeFileSync(
      path,
      JSON.stringify({
        hooks: {
          PermissionRequest: [
            { matcher: "*", hooks: [{ type: "command", command: '"/old/baya" hook claude' }] },
            { matcher: "*", hooks: [{ type: "command", command: "herdr-guard.sh" }] },
          ],
        },
      }),
    );
    const target = { url: "http://127.0.0.1:41937/hooks/claude", token: "secret-tok" };
    expect(installClaudeHooks(path, target)).toBe(true);
    expect(installClaudeHooks(path, target)).toBe(false);
    const saved = JSON.parse(readFileSync(path, "utf8"));
    expect(saved.hooks.PermissionRequest).toEqual([
      { matcher: "*", hooks: [{ type: "command", command: "herdr-guard.sh" }] },
      {
        matcher: "*",
        hooks: [
          {
            type: "http",
            url: "http://127.0.0.1:41937/hooks/claude",
            timeout: 150,
            headers: { Authorization: "Bearer secret-tok" },
          },
        ],
      },
    ]);
  });

  it("HookHttpServer authenticates requests, forwards answers, and handles defer/abort", async () => {
    const dir = mkdtempSync(join(tmpdir(), "hook-srv-"));
    dirs.push(dir);
    let nextAnswer: Json | null = { decision: "allow" };
    let lastQuestion: Json | null = null;
    const server = new HookHttpServer(
      {
        async ask(question) {
          lastQuestion = question;
          return nextAnswer;
        },
      },
      { configPath: join(dir, "hook.json"), port: 0 },
    );
    const endpoint = await server.start();
    try {
      // Missing/wrong bearer token is rejected.
      const unauth = await fetch(endpoint.url, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: "Bearer wrong" },
        body: JSON.stringify({}),
      });
      expect(unauth.status).toBe(401);

      // Valid PermissionRequest returns Claude's hookSpecificOutput.
      const ok = await fetch(endpoint.url, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${endpoint.token}`,
        },
        body: JSON.stringify({
          hook_event_name: "PermissionRequest",
          session_id: "sess-1",
          tool_name: "Bash",
          tool_input: { command: "pnpm test" },
          cwd: "/repo",
        }),
      });
      expect(ok.status).toBe(200);
      expect(await ok.json()).toEqual({
        hookSpecificOutput: {
          hookEventName: "PermissionRequest",
          decision: { behavior: "allow" },
        },
      });
      expect(lastQuestion).toMatchObject({ session_id: "sess-1", cwd: "/repo" });

      // Defer returns empty JSON object so Claude Code falls back to its TUI.
      nextAnswer = { decision: "defer" };
      const deferred = await fetch(endpoint.url, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${endpoint.token}`,
        },
        body: JSON.stringify({
          hook_event_name: "PermissionRequest",
          session_id: "sess-1",
          tool_name: "Bash",
          tool_input: { command: "rm -rf build" },
        }),
      });
      expect(deferred.status).toBe(200);
      expect(await deferred.json()).toEqual({});
    } finally {
      await server.close();
    }
  });
});
