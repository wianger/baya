import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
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
});
