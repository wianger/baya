/**
 * How much of each agent's plan is left, as the agent itself last saw it.
 * Codex writes its rate limits into every `token_count` event of its
 * sessions; the newest one is its account's standing.
 */
import { closeSync, existsSync, openSync, readdirSync, readSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { isObject, type Json } from "../acp/jsonrpc.ts";
import { probedQuotas, refreshProbes } from "./usage_probes.ts";

/** One limit window: how much is used and when it starts over. */
export interface QuotaWindow {
  /** What the agent calls it ("Current session", a model group), if it says. */
  label?: string;
  usedPct: number;
  windowMinutes: number;
  /** Unix ms, or null when the agent didn't say. */
  resetsAt: number | null;
  /** When it resets, as the agent words it, where it gives no time. */
  resetsText?: string | null;
}

export interface AgentBalance {
  currency: string;
  /** Decimal strings, as the provider sends them (never floats). */
  total: string;
  granted: string | null;
  toppedUp: string | null;
  available: boolean;
}

export interface AgentQuota {
  agent: string;
  plan: string | null;
  windows: QuotaWindow[];
  /** A wallet balance instead of time windows (DeepSeek). */
  balance?: AgentBalance;
  /** When the agent last reported it (Unix ms). */
  seenAt: number;
}

const codexHome = () => process.env["CODEX_HOME"] || join(homedir(), ".codex");

/** The newest files under [dir] (depth-first by name, then by time), up to [limit]. */
function newestSessions(dir: string, limit: number): string[] {
  const found: { path: string; at: number }[] = [];
  const walk = (at: string, depth: number) => {
    let names: string[];
    try {
      names = readdirSync(at).sort().reverse();
    } catch {
      return;
    }
    for (const name of names) {
      if (found.length >= limit * 4) return;
      const path = join(at, name);
      if (depth < 3) walk(path, depth + 1);
      else if (name.endsWith(".jsonl")) {
        try {
          found.push({ path, at: statSync(path).mtimeMs });
        } catch {
          // File rotated or deleted mid-scan.
        }
      }
    }
  };
  walk(dir, 0);
  return found
    .sort((a, b) => b.at - a.at)
    .slice(0, limit)
    .map((f) => f.path);
}

/** The last [bytes] of [path], whole lines only. */
function tailLines(path: string, bytes: number): string[] {
  try {
    const size = statSync(path).size;
    const start = Math.max(0, size - bytes);
    const buffer = Buffer.alloc(size - start);
    const fd = openSync(path, "r");
    let got = 0;
    try {
      got = readSync(fd, buffer, 0, buffer.length, start);
    } finally {
      closeSync(fd);
    }
    const lines = buffer.subarray(0, got).toString("utf8").split("\n");
    if (start > 0) lines.shift();
    return lines;
  } catch {
    return [];
  }
}

/**
 * A window as it stands [now]: one whose reset has passed since the agent
 * last looked has started over, nothing used.
 */
function codexWindow(raw: unknown, now: number): QuotaWindow | null {
  if (!isObject(raw) || typeof raw["used_percent"] !== "number") return null;
  const resets = typeof raw["resets_at"] === "number" ? raw["resets_at"] * 1000 : null;
  const over = resets !== null && resets <= now;
  return {
    usedPct: over ? 0 : Math.round(raw["used_percent"]),
    windowMinutes: typeof raw["window_minutes"] === "number" ? raw["window_minutes"] : 0,
    resetsAt: over ? null : resets,
  };
}

/** Codex's standing from the newest `rate_limits` in its sessions. */
export function codexQuota(home = codexHome(), now = Date.now()): AgentQuota | null {
  const dir = join(home, "sessions");
  if (!existsSync(dir)) return null;
  for (const path of newestSessions(dir, 5)) {
    const lines = tailLines(path, 512 * 1024);
    for (let i = lines.length - 1; i >= 0; i--) {
      const line = lines[i]!;
      if (!line.includes('"rate_limits"')) continue;
      let parsed: Json;
      try {
        parsed = JSON.parse(line) as Json;
      } catch {
        continue;
      }
      const payload = parsed["payload"];
      const limits = isObject(payload) ? payload["rate_limits"] : null;
      if (!isObject(limits)) continue;
      const windows = [
        codexWindow(limits["primary"], now),
        codexWindow(limits["secondary"], now),
      ].filter((w): w is QuotaWindow => w !== null);
      if (windows.length === 0) continue;
      const stamp = Date.parse(String(parsed["timestamp"] ?? ""));
      let fallbackMtime = now;
      if (!Number.isFinite(stamp)) {
        try {
          fallbackMtime = statSync(path).mtimeMs;
        } catch {
          fallbackMtime = now;
        }
      }
      return {
        agent: "codex",
        plan: typeof limits["plan_type"] === "string" ? limits["plan_type"] : null,
        windows,
        seenAt: Number.isFinite(stamp) ? stamp : fallbackMtime,
      };
    }
  }
  return null;
}

/**
 * Every agent's standing this computer can see: Codex's from its records,
 * Claude Code's and Antigravity's as their `/usage` last showed (read
 * again in the background when stale).
 */
export function agentQuotas(options: { force?: boolean } = {}): AgentQuota[] {
  refreshProbes(undefined, options);
  return [codexQuota(), ...probedQuotas()].filter((q): q is AgentQuota => q !== null);
}
