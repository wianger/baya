/**
 * Plan limits that only the agent itself can ask for: Claude Code and the
 * Antigravity CLI keep none on disk, but each shows them on its own `/usage`
 * panel. A probe starts the agent in a hidden herdr-core terminal, opens the
 * panel, reads the screen and closes it, so no sign-in ever passes through
 * Baya. Nothing the person uses is touched; Antigravity's empty
 * conversation from the probe is removed.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";
import { agyFolder as agyRecordFolder, agySteps } from "../herdr/agy.ts";
import { type HerdrCore, herdr } from "../herdr/core.ts";
import { findExecutable } from "../workspace/directories.ts";
import type { AgentQuota, QuotaWindow } from "./quotas.ts";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** "5d 20h 22m" as milliseconds, or null. */
export function durationMs(text: string): number | null {
  let ms = 0;
  let any = false;
  for (const [, n, unit] of text.matchAll(/(\d+)\s*([dhms])/gu)) {
    any = true;
    ms += Number(n) * { d: 86_400_000, h: 3_600_000, m: 60_000, s: 1000 }[unit as "d"];
  }
  return any ? ms : null;
}

/**
 * Claude Code's `/usage` panel: each "Current …" limit, its share used and
 * when it resets, as the panel words it.
 */
export function claudeUsage(screen: string, now = Date.now()): AgentQuota | null {
  const lines = screen.split("\n").map((l) => l.trim());
  const windows: QuotaWindow[] = [];
  for (let i = 0; i < lines.length; i++) {
    const label = /^Current (session|week.*)$/u.exec(lines[i]!)?.[0];
    if (!label) continue;
    const used = /(\d+(?:\.\d+)?)% used/u.exec(lines[i + 1] ?? "")?.[1];
    if (used === undefined) continue;
    const resets = /^Resets (.+)$/u.exec(lines[i + 2] ?? "")?.[1] ?? null;
    windows.push({
      label,
      usedPct: Math.round(Number(used)),
      windowMinutes: label === "Current session" ? 300 : 10_080,
      resetsAt: null,
      resetsText: resets,
    });
  }
  if (windows.length === 0) return null;
  const plan = /Claude (Pro|Max[^·\n]*|Team|Enterprise)/u.exec(screen)?.[0]?.trim() ?? null;
  return { agent: "claude", plan, windows, seenAt: now };
}

/**
 * The Antigravity CLI's `/usage` panel: per model group, its weekly and
 * five-hour limits, each's share left and when it refreshes.
 */
export function agyUsage(screen: string, now = Date.now()): AgentQuota | null {
  const lines = screen.split("\n").map((l) => l.trim());
  const windows: QuotaWindow[] = [];
  let group = "";
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (/^[A-Z][A-Z &]+ MODELS$/u.test(line)) {
      group = line
        .replace(/ MODELS$/u, "")
        .toLowerCase()
        .replace(/\b\w/gu, (c) => c.toUpperCase())
        .replace(/\bGpt\b/u, "GPT")
        .replace(/\bAnd\b/u, "&");
      continue;
    }
    const kind = /^(Weekly|Five Hour) Limit Remaining$/u.exec(line)?.[1];
    if (!kind) continue;
    const left = /(\d+(?:\.\d+)?)%/u.exec(lines[i + 1] ?? "")?.[1];
    if (left === undefined) continue;
    const refresh = /^Refreshes in (.+)$/u.exec(lines[i + 2] ?? "")?.[1];
    const inMs = refresh ? durationMs(refresh) : null;
    windows.push({
      label: group,
      usedPct: Math.max(0, Math.min(100, Math.round(100 - Number(left)))),
      windowMinutes: kind === "Weekly" ? 10_080 : 300,
      resetsAt: inMs === null ? null : now + inMs,
    });
  }
  if (windows.length === 0) return null;
  const plan = /\((Google AI [^)]+)\)/u.exec(screen)?.[1] ?? null;
  return { agent: "agy", plan, windows, seenAt: now };
}

/**
 * dsh's `/balance` report: the DeepSeek wallet's total, its granted and
 * topped-up halves, and whether the account can still spend. Amounts stay
 * strings exactly as the platform sent them.
 */
export function dshBalance(screen: string, now = Date.now()): AgentQuota | null {
  const lines = screen.split("\n").map((line) => line.trim());
  // Scan from the end so an earlier "loading…" or error line never shadows the latest result.
  const summary = [...lines].reverse().find((line) => /DeepSeek\s*(?:余额|balance)/iu.test(line));
  if (!summary) return null;
  if (/(?:查询失败|query failed)/iu.test(summary)) return null;
  const totalMatch = /([$¥￥])\s*([\d.,]+)/u.exec(summary);
  const total = totalMatch?.[2] ?? null;
  const detail =
    /(CNY|USD)[^\n]*?(?:总额|total)\s*[$¥￥]?\s*([\d.,]+)[^\n]*?(?:赠送|granted)\s*[$¥￥]?\s*([\d.,]+)[^\n]*?(?:充值|topped up)\s*[$¥￥]?\s*([\d.,]+)/iu.exec(
      lines.join("\n"),
    );
  if (!total && !detail) return null;
  const available = !/(?:不可用|unavailable)/iu.test(summary);
  return {
    agent: "dsh",
    plan: null,
    windows: [],
    balance: {
      currency: detail?.[1]?.toUpperCase() ?? (totalMatch?.[1] === "$" ? "USD" : "CNY"),
      total: total ?? detail?.[2] ?? "0",
      granted: detail?.[3] ?? null,
      toppedUp: detail?.[4] ?? null,
      available,
    },
    seenAt: now,
  };
}

/** A folder Claude Code already trusts, so it opens without asking. */
function claudeFolder(): string | null {
  try {
    const config = JSON.parse(readFileSync(join(homedir(), ".claude.json"), "utf8")) as Json;
    const projects = (config["projects"] ?? {}) as Record<string, Json>;
    for (const [folder, project] of Object.entries(projects)) {
      if (project["hasTrustDialogAccepted"] === true && existsSync(folder)) return folder;
    }
  } catch {
    // No settings yet.
  }
  return null;
}

const agyConversations = () => join(homedir(), ".gemini", "antigravity-cli", "conversations");

/** A folder Antigravity already trusts, so it opens without asking. */
function agyFolder(): string | null {
  try {
    const settings = JSON.parse(
      readFileSync(join(homedir(), ".gemini", "antigravity-cli", "settings.json"), "utf8"),
    ) as Json;
    const trusted = settings["trustedWorkspaces"];
    if (!Array.isArray(trusted)) return null;
    return (
      trusted.find(
        (folder): folder is string => typeof folder === "string" && existsSync(folder),
      ) ?? null
    );
  } catch {
    // No settings yet.
    return null;
  }
}

function agyIds(): Set<string> {
  try {
    return new Set(readdirSync(agyConversations()).filter((n) => n.endsWith(".db")));
  } catch {
    return new Set();
  }
}

/**
 * Antigravity's empty conversation created specifically by this probe in [cwd].
 * Never touches conversations in other workspaces or any DB with recorded steps
 * so a live session opened by the user during the probe window is never deleted.
 */
function dropProbeConversations(before: Set<string>, cwd: string): void {
  const targetFolder = cwd.replace(/[\\/]+$/u, "");
  for (const name of agyIds()) {
    if (before.has(name)) continue;
    const path = join(agyConversations(), name);
    try {
      const folder = agyRecordFolder(path)?.replace(/[\\/]+$/u, "") ?? null;
      if (folder !== targetFolder) continue;
      if (agySteps(path).length > 0) continue;
    } catch {
      continue;
    }
    for (const part of ["", "-wal", "-shm"]) rmSync(`${path}${part}`, { force: true });
  }
}

interface Probe {
  agent: "claude" | "agy" | "dsh";
  /** Executable name checked via PATH before spawning. */
  binary: string;
  /** Command line run inside the hidden probe terminal. */
  command: string;
  /** The command whose panel shows the limits (`/usage`, `/balance`). */
  panel: string;
  /** A folder the agent opens in without asking to trust it. */
  folder: () => string | null;
  /** Keys that clear what the agent shows first (a promotion). */
  clear: string[];
  read: (screen: string) => AgentQuota | null;
}

/** Dedicated isolated sandbox directory so dsh probes never scan the user's home folder. */
function dshFolder(): string | null {
  if (!existsSync(join(homedir(), ".dsh"))) return null;
  const sandbox = join(BAYA_HOME, "probe-sandbox");
  try {
    mkdirSync(sandbox, { recursive: true, mode: 0o700 });
    return sandbox;
  } catch {
    return homedir();
  }
}

export const PROBES: Probe[] = [
  {
    agent: "claude",
    binary: "claude",
    // Isolate probe from project MCP servers, project hooks, and session JSONL persistence.
    command: "claude --strict-mcp-config --no-session-persistence --setting-sources user",
    panel: "/usage",
    folder: claudeFolder,
    clear: [],
    read: claudeUsage,
  },
  {
    agent: "agy",
    binary: "agy",
    command: "agy",
    panel: "/usage",
    folder: agyFolder,
    clear: ["esc"],
    read: agyUsage,
  },
  {
    agent: "dsh",
    binary: "dsh-tui",
    command: "dsh-tui",
    panel: "/balance",
    folder: dshFolder,
    clear: [],
    read: dshBalance,
  },
];

let activeProbeTerminal: string | null = null;

/** Kills and removes any in-flight probe terminal during host shutdown. */
export async function stopProbes(core: HerdrCore = herdr): Promise<void> {
  const terminal = activeProbeTerminal;
  activeProbeTerminal = null;
  if (!terminal) return;
  await core.call("terminal.kill", { terminal }).catch(() => {});
  await core.call("terminal.rm", { terminal }).catch(() => {});
}

/** Runs one probe: the agent's `/usage`, read off its screen. */
export async function probe(core: HerdrCore, spec: Probe, cwd: string): Promise<AgentQuota | null> {
  const before = spec.agent === "agy" ? agyIds() : null;
  const run = await core.call("terminal.run", {
    line: spec.command,
    cwd,
    size: { cols: 200, rows: 60 },
    no_parent: true,
    labels: { "baya.probe": spec.agent },
  });
  const terminal = String(run["address"] ?? "");
  if (!terminal) return null;
  activeProbeTerminal = terminal;
  try {
    const screen = async () =>
      String(
        (await core.call("terminal.read", { terminal, lines: 0 }).catch(() => null))?.["text"] ??
          "",
      );
    // Up and drawn: its screen has settled (its status reads idle early).
    let last = "";
    let steady = 0;
    for (let i = 0; i < 25 && steady < 2; i++) {
      await sleep(1000);
      const got = await core.call("terminal.get", { terminal }).catch(() => null);
      if (got?.["state"] !== "live") return null;
      const now = await screen();
      steady = now.trim() && now === last && i >= 5 ? steady + 1 : 0;
      last = now;
    }
    const opening = last;
    if (spec.clear.length) {
      await core.call("terminal.keys", { terminal, keys: spec.clear });
      await sleep(500);
    }
    for (let attempt = 0; attempt < 2; attempt++) {
      await core.call("terminal.send", { terminal, text: spec.panel });
      for (let i = 0; i < 8; i++) {
        await sleep(1000);
        // The plan is on the banner, which the panel may cover.
        const quota = spec.read(`${opening}\n${await screen()}`);
        if (quota) return quota;
      }
      await core.call("terminal.keys", { terminal, keys: ["esc"] }).catch(() => {});
    }
    return null;
  } finally {
    if (activeProbeTerminal === terminal) activeProbeTerminal = null;
    await core.call("terminal.keys", { terminal, keys: ["esc"] }).catch(() => {});
    await core.call("terminal.kill", { terminal }).catch(() => {});
    await sleep(500);
    await core.call("terminal.rm", { terminal }).catch(() => {});
    if (before) dropProbeConversations(before, cwd);
  }
}

const DEFAULT_TTL_MS = 20 * 60_000;
const probeTtlMs = (): number => {
  const raw = Number(process.env["BAYA_PROBE_TTL_MS"]);
  return Number.isFinite(raw) && raw >= 60_000 ? raw : DEFAULT_TTL_MS;
};
const probeCacheFile = (bayaHome = BAYA_HOME): string => join(bayaHome, "cache", "quotas.json");

const known = new Map<string, AgentQuota>();
let lastRun = 0;
let cacheLoaded = false;
let running: Promise<void> | null = null;

/** Hydrates cached probe readings from disk so host restarts avoid immediate re-probing. */
export function loadProbeCache(bayaHome = BAYA_HOME): void {
  try {
    const raw = JSON.parse(readFileSync(probeCacheFile(bayaHome), "utf8")) as {
      lastRun?: unknown;
      quotas?: unknown;
    };
    if (typeof raw.lastRun === "number" && Number.isFinite(raw.lastRun)) {
      lastRun = Math.max(lastRun, raw.lastRun);
    }
    if (Array.isArray(raw.quotas)) {
      for (const item of raw.quotas) {
        if (item && typeof item === "object" && typeof (item as AgentQuota).agent === "string") {
          known.set((item as AgentQuota).agent, item as AgentQuota);
        }
      }
    }
  } catch {
    // No cache yet or corrupt cache: ignore.
  }
}

/** Atomically persists current probe readings to disk. */
export function saveProbeCache(bayaHome = BAYA_HOME): void {
  try {
    const file = probeCacheFile(bayaHome);
    mkdirSync(join(bayaHome, "cache"), { recursive: true, mode: 0o700 });
    writeFileAtomicSync(
      file,
      `${JSON.stringify({ lastRun, quotas: [...known.values()] }, null, 2)}\n`,
      0o600,
    );
  } catch {
    // Best-effort cache write.
  }
}

/** What the probes last read, with any expired reset windows zeroed out. */
export function probedQuotas(now = Date.now()): AgentQuota[] {
  if (!cacheLoaded) {
    cacheLoaded = true;
    loadProbeCache();
  }
  return [...known.values()].map((quota) => ({
    ...quota,
    windows: quota.windows.map((w) =>
      w.resetsAt !== null && w.resetsAt <= now ? { ...w, usedPct: 0, resetsAt: null } : w,
    ),
  }));
}

/** True while a probe runs (the phone asks again shortly). */
export function probing(): boolean {
  return running !== null;
}

/**
 * Reads each installed agent's limits again when the last read is older
 * than the probe TTL (default 20 minutes); one round at a time.
 */
export function refreshProbes(core: HerdrCore = herdr): void {
  if (!cacheLoaded) {
    cacheLoaded = true;
    loadProbeCache();
  }
  if (running || Date.now() - lastRun < probeTtlMs()) return;
  running = (async () => {
    if (!(await core.available())) return;
    lastRun = Date.now();
    // Clean up any orphaned probe terminals left behind by a prior host crash.
    const listed = await core.call("terminal.list", {}).catch(() => null);
    const terminals = (listed?.["terminals"] as Json[] | undefined) ?? [];
    for (const t of terminals) {
      const labels = t["labels"] as Record<string, string> | undefined;
      const address = typeof t["address"] === "string" ? t["address"] : "";
      if (address && labels?.["baya.probe"]) {
        await core.call("terminal.kill", { terminal: address }).catch(() => {});
        await core.call("terminal.rm", { terminal: address }).catch(() => {});
      }
    }
    let updated = false;
    for (const spec of PROBES) {
      const cwd = spec.folder();
      if (!cwd || !(await findExecutable(spec.binary))) continue;
      const quota = await probe(core, spec, cwd).catch(() => null);
      if (quota) {
        known.set(spec.agent, quota);
        updated = true;
      }
    }
    if (updated) saveProbeCache();
  })().finally(() => {
    running = null;
  });
}
