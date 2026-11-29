/**
 * Claude Code's questions, asked on the phone: its PermissionRequest hook
 * (a tool waiting for leave) and its PreToolUse hook on AskUserQuestion
 * run `baya hook claude`, which hands the question to this computer's Baya
 * and gives Claude Code the phone's answer. Without a phone, or with no
 * answer in time, the hook says nothing and Claude Code asks in its TUI.
 */
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import { selfCommand } from "../runtime/self.ts";

/** What marks a hook as Baya's, in Claude Code's settings. */
const MARK = "hook claude";

const quote = (part: string) => `"${part.replace(/"/gu, '\\"')}"`;

function hookCommand(): string {
  return [...selfCommand().map(quote), MARK].join(" ");
}

const settingsPath = () => join(homedir(), ".claude", "settings.json");

/** Seconds Claude Code gives the hook: the phone's wait, and some. */
const HOOK_TIMEOUT_S = 150;

const OURS: { event: string; matcher: string }[] = [
  { event: "PermissionRequest", matcher: "*" },
  { event: "PreToolUse", matcher: "AskUserQuestion" },
];

/**
 * Puts Baya's hooks in Claude Code's user settings, once: others' hooks
 * (herdr's) stay; Baya's from an older path are replaced.
 */
export function installClaudeHooks(path = settingsPath(), command = hookCommand()): boolean {
  let settings: Json = {};
  if (existsSync(path)) {
    try {
      settings = JSON.parse(readFileSync(path, "utf8")) as Json;
    } catch {
      // Not JSON we can read: left as it is.
      return false;
    }
  }
  const hooks = (settings["hooks"] ?? {}) as Record<string, Json[]>;
  const before = JSON.stringify(hooks);
  for (const { event, matcher } of OURS) {
    const groups: Json[] = (hooks[event] ?? [])
      .map(
        (group): Json => ({
          ...group,
          hooks: ((group["hooks"] as Json[] | undefined) ?? []).filter(
            (hook) => !String(hook["command"] ?? "").endsWith(MARK),
          ),
        }),
      )
      .filter((group) => (group["hooks"] as Json[]).length > 0);
    groups.push({ matcher, hooks: [{ type: "command", command, timeout: HOOK_TIMEOUT_S }] });
    hooks[event] = groups;
  }
  if (JSON.stringify(hooks) === before) return false;
  settings["hooks"] = hooks;
  mkdirSync(dirname(path), { recursive: true });
  const temporary = `${path}.baya-${process.pid}`;
  writeFileSync(temporary, `${JSON.stringify(settings, null, 2)}\n`);
  renameSync(temporary, path);
  return true;
}

/** The question a hook's input asks, for Baya's `ask`; null when it isn't one. */
export function hookQuestion(input: Json): Json | null {
  const event = input["hook_event_name"];
  const tool = input["tool_name"];
  if (event === "PreToolUse" && tool !== "AskUserQuestion") return null;
  if (event !== "PreToolUse" && event !== "PermissionRequest") return null;
  return {
    event,
    session_id: input["session_id"],
    tool_name: tool,
    tool_input: input["tool_input"] ?? {},
    permission_suggestions: input["permission_suggestions"] ?? [],
  };
}

/**
 * The phone's answer as Claude Code takes it from the hook, or null to let
 * Claude Code ask in its TUI.
 *
 * - A permission: `{ decision: "allow" | "always" | "deny" }`.
 * - Questions: `{ answers: { [question text]: label, labels joined ", ", or
 *   the person's own words } }`.
 */
export function hookOutput(input: Json, answer: Json | null): Json | null {
  if (!answer) return null;
  if (input["hook_event_name"] === "PermissionRequest") {
    const decision = answer["decision"];
    if (decision === "deny") {
      return {
        hookSpecificOutput: {
          hookEventName: "PermissionRequest",
          decision: { behavior: "deny", message: "Declined on the phone." },
        },
      };
    }
    if (decision !== "allow" && decision !== "always") return null;
    const suggestions = input["permission_suggestions"];
    return {
      hookSpecificOutput: {
        hookEventName: "PermissionRequest",
        decision: {
          behavior: "allow",
          ...(decision === "always" && Array.isArray(suggestions) && suggestions.length
            ? { updatedPermissions: suggestions }
            : {}),
        },
      },
    };
  }
  const answers = answer["answers"];
  if (!answers || typeof answers !== "object") return null;
  return {
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "allow",
      updatedInput: { ...((input["tool_input"] ?? {}) as Json), answers },
    },
  };
}
