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

/** What marks a legacy CLI hook as Baya's, in Claude Code's settings. */
const MARK = "hook claude";

/** Loopback HTTP hook path owned by Baya's HookHttpServer. */
const HTTP_MARK = /^http:\/\/127\.0\.0\.1:\d+\/hooks\/claude$/u;

export interface ClaudeHttpHookTarget {
  url: string;
  token: string;
}

const quote = (part: string) => `"${part.replace(/"/gu, '\\"')}"`;

function hookCommand(): string {
  return [...selfCommand().map(quote), MARK].join(" ");
}

function isBayaHook(hook: Json): boolean {
  if (String(hook["command"] ?? "").endsWith(MARK)) return true;
  if (hook["type"] === "http" && HTTP_MARK.test(String(hook["url"] ?? ""))) return true;
  return false;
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
 * (herdr's) stay; any older Baya command or HTTP hook is replaced cleanly.
 */
export function installClaudeHooks(
  path = settingsPath(),
  target: string | ClaudeHttpHookTarget = hookCommand(),
): boolean {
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
  const entry: Json =
    typeof target === "string"
      ? { type: "command", command: target, timeout: HOOK_TIMEOUT_S }
      : {
          type: "http",
          url: target.url,
          timeout: HOOK_TIMEOUT_S,
          headers: { Authorization: `Bearer ${target.token}` },
        };
  for (const { event, matcher } of OURS) {
    const groups: Json[] = (hooks[event] ?? [])
      .map(
        (group): Json => ({
          ...group,
          hooks: ((group["hooks"] as Json[] | undefined) ?? []).filter((hook) => !isBayaHook(hook)),
        }),
      )
      .filter((group) => (group["hooks"] as Json[]).length > 0);
    groups.push({ matcher, hooks: [entry] });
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

/** Summarizes Claude Code `permission_suggestions` into a short readable scope. */
export function summarizeSuggestions(suggestions: unknown): string | null {
  if (!Array.isArray(suggestions) || suggestions.length === 0) return null;
  const parts: string[] = [];
  for (const item of suggestions) {
    if (!item || typeof item !== "object") continue;
    const rec = item as Json;
    const type = typeof rec["type"] === "string" ? rec["type"] : "";
    if (type === "addRules" && Array.isArray(rec["rules"])) {
      for (const rule of rec["rules"]) {
        if (!rule || typeof rule !== "object") continue;
        const r = rule as Json;
        const tool = typeof r["toolName"] === "string" ? r["toolName"] : "";
        const content = typeof r["ruleContent"] === "string" ? r["ruleContent"].trim() : "";
        if (tool && content) parts.push(`${tool}(${content})`);
        else if (tool) parts.push(tool);
      }
    } else if (type === "setMode" && typeof rec["mode"] === "string") {
      parts.push(`mode: ${rec["mode"]}`);
    } else if (type === "addDirectories" && Array.isArray(rec["directories"])) {
      const dirs = rec["directories"].filter((d): d is string => typeof d === "string" && d !== "");
      if (dirs.length) parts.push(dirs.join(", "));
    } else if (typeof rec["toolName"] === "string") {
      const content = typeof rec["ruleContent"] === "string" ? rec["ruleContent"].trim() : "";
      parts.push(content ? `${rec["toolName"]}(${content})` : rec["toolName"]);
    }
  }
  const unique = [...new Set(parts)];
  if (unique.length === 0) return null;
  const joined = unique.slice(0, 3).join(", ");
  return unique.length > 3 ? `${joined} (+${unique.length - 3})` : joined;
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
    ...(typeof input["cwd"] === "string" && input["cwd"] ? { cwd: input["cwd"] } : {}),
    ...(typeof input["transcript_path"] === "string" && input["transcript_path"]
      ? { transcript_path: input["transcript_path"] }
      : {}),
  };
}

/**
 * The phone's answer as Claude Code takes it from the hook, or null to let
 * Claude Code ask in its TUI.
 *
 * - A permission: `{ decision: "allow" | "always" | "deny" | "defer" }`.
 * - Questions: `{ answers: { [question text]: label, labels joined ", ", or
 *   the person's own words } }` or `{ decision: "defer" }`.
 */
export function hookOutput(input: Json, answer: Json | null): Json | null {
  if (!answer || answer["decision"] === "defer") return null;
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
