/**
 * Plan limits and wallet balances for agents that do not write quotas to
 * local session logs:
 *  - Claude Code (`/usage` panel via hidden herdr-core terminal)
 *  - Antigravity CLI (`/usage` panel via hidden herdr-core terminal, empty DB cleaned up)
 *  - dsh / DeepSeek: prefers direct read-only Platform/API balance lookup using
 *    `~/.dsh/.credentials.yaml` (`deepseek-account-platform/default` OAuth grant or
 *    `DEEPSEEK_API_KEY`) with zero PTY overhead, falling back to `dsh-tui /balance`.
 *
 * Each agent tracks its own last attempt, last success, source, and error so a
 * single failure never locks out retries for 20 minutes or hides diagnostics.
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

export interface ProbeStatus {
  agent: string;
  status: "ok" | "failed" | "skipped";
  source: "api" | "pty" | "none";
  lastAttemptAt: number;
  lastSuccessAt: number | null;
  error: string | null;
}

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

function formatWalletAmount(value: number): string {
  if (!Number.isFinite(value)) return "0.00";
  return (Math.round(value * 100) / 100).toFixed(2);
}

/** Parses DeepSeek Platform OAuth `/api/v0/users/get_user_summary` wallet data into an [AgentQuota]. */
export function parseDshAccountSummary(payload: unknown, now = Date.now()): AgentQuota | null {
  if (!payload || typeof payload !== "object") return null;
  const root = payload as Record<string, unknown>;
  const data = (
    root["data"] && typeof root["data"] === "object"
      ? (root["data"] as Record<string, unknown>)
      : null
  ) as Record<string, unknown> | null;
  const biz = (
    data?.["biz_data"] && typeof data["biz_data"] === "object"
      ? (data["biz_data"] as Record<string, unknown>)
      : root
  ) as Record<string, unknown>;
  const normal = Array.isArray(biz["normal_wallets"]) ? biz["normal_wallets"] : [];
  const bonus = Array.isArray(biz["bonus_wallets"]) ? biz["bonus_wallets"] : [];
  if (normal.length === 0 && bonus.length === 0) return null;

  type WalletRow = { currency: string; amount: number };
  const readWallets = (list: unknown[]): WalletRow[] => {
    const out: WalletRow[] = [];
    for (const item of list) {
      if (!item || typeof item !== "object") continue;
      const row = item as Record<string, unknown>;
      const currency = typeof row["currency"] === "string" ? row["currency"].toUpperCase() : "";
      const amount = Number(row["balance"]);
      if ((currency === "CNY" || currency === "USD") && Number.isFinite(amount)) {
        out.push({ currency, amount });
      }
    }
    return out;
  };

  const normalRows = readWallets(normal);
  const bonusRows = readWallets(bonus);
  if (normalRows.length === 0 && bonusRows.length === 0) return null;

  const preferred =
    normalRows.find((w) => w.amount > 0)?.currency ??
    bonusRows.find((w) => w.amount > 0)?.currency ??
    normalRows.find((w) => w.currency === "CNY")?.currency ??
    normalRows[0]?.currency ??
    bonusRows[0]!.currency;

  const toppedUpNum = normalRows
    .filter((w) => w.currency === preferred)
    .reduce((sum, w) => sum + w.amount, 0);
  const grantedNum = bonusRows
    .filter((w) => w.currency === preferred)
    .reduce((sum, w) => sum + w.amount, 0);
  const totalNum = toppedUpNum + grantedNum;

  return {
    agent: "dsh",
    plan: "DeepSeek Account",
    windows: [],
    balance: {
      currency: preferred,
      total: formatWalletAmount(totalNum),
      granted: formatWalletAmount(grantedNum),
      toppedUp: formatWalletAmount(toppedUpNum),
      available: totalNum > 0,
    },
    seenAt: now,
  };
}

/** Parses DeepSeek official API `/user/balance` JSON into an [AgentQuota]. */
export function parseDshApiBalance(payload: unknown, now = Date.now()): AgentQuota | null {
  if (!payload || typeof payload !== "object") return null;
  const root = payload as Record<string, unknown>;
  const infos = Array.isArray(root["balance_infos"]) ? root["balance_infos"] : [];
  if (infos.length === 0) return null;
  const pick =
    (infos.find(
      (i) =>
        i &&
        typeof i === "object" &&
        typeof (i as Record<string, unknown>)["currency"] === "string" &&
        ((i as Record<string, unknown>)["currency"] as string).toUpperCase() === "CNY",
    ) as Record<string, unknown> | undefined) ?? (infos[0] as Record<string, unknown>);
  if (!pick || typeof pick !== "object") return null;
  const currency = typeof pick["currency"] === "string" ? pick["currency"].toUpperCase() : "CNY";
  const total = String(pick["total_balance"] ?? "");
  if (!total || !Number.isFinite(Number(total))) return null;
  const granted = pick["granted_balance"] !== undefined ? String(pick["granted_balance"]) : null;
  const toppedUp =
    pick["topped_up_balance"] !== undefined ? String(pick["topped_up_balance"]) : null;
  return {
    agent: "dsh",
    plan: "DeepSeek API",
    windows: [],
    balance: {
      currency,
      total: formatWalletAmount(Number(total)),
      granted:
        granted !== null && Number.isFinite(Number(granted))
          ? formatWalletAmount(Number(granted))
          : null,
      toppedUp:
        toppedUp !== null && Number.isFinite(Number(toppedUp))
          ? formatWalletAmount(Number(toppedUp))
          : null,
      available: root["is_available"] === true,
    },
    seenAt: now,
  };
}

interface DshCredentials {
  oauthToken?: string;
  oauthIssuer?: string;
  apiKey?: string;
}

/** Reads local `~/.dsh/.credentials.yaml` or env without ever logging secret values. */
function readDshCredentials(dshHome = join(homedir(), ".dsh")): DshCredentials {
  const out: DshCredentials = {};
  if (process.env["DEEPSEEK_API_KEY"]) {
    out.apiKey = process.env["DEEPSEEK_API_KEY"];
  }
  const file = join(dshHome, ".credentials.yaml");
  if (!existsSync(file)) return out;
  try {
    const lines = readFileSync(file, "utf8").split(/\r?\n/u);
    let section = "";
    for (const line of lines) {
      const top = /^\s{2}([^:\s#][^:]*):\s*$/u.exec(line);
      if (top) {
        section = top[1]!.trim();
        continue;
      }
      if (section === "deepseek-account-platform/default") {
        const tm = /^\s+token:\s*["']?([^"'\s]+)["']?/u.exec(line);
        if (tm) out.oauthToken = tm[1]!;
        const im = /^\s+issuer:\s*["']?([^"'\s]+)["']?/u.exec(line);
        if (im) out.oauthIssuer = im[1]!;
      } else if (section === "DEEPSEEK_API_KEY" && !out.apiKey) {
        const vm = /^\s+value:\s*["']?([^"'\s]+)["']?/u.exec(line);
        if (vm) out.apiKey = vm[1]!;
      }
    }
  } catch {
    // Unreadable credentials file: fall back to PTY probe.
  }
  return out;
}

/**
 * Direct zero-PTY DeepSeek balance query using the user's local dsh OAuth grant
 * (`get_user_summary`) or `DEEPSEEK_API_KEY` (`/user/balance`).
 */
export async function probeDshDirect(
  fetchImpl: typeof fetch = fetch,
  dshHome = join(homedir(), ".dsh"),
  now = Date.now(),
): Promise<{ quota: AgentQuota | null; error: string | null }> {
  const creds = readDshCredentials(dshHome);
  if (creds.oauthToken && creds.oauthIssuer) {
    try {
      const origin = new URL(creds.oauthIssuer).origin;
      const res = await fetchImpl(`${origin}/api/v0/users/get_user_summary`, {
        headers: {
          "x-dsh-auth-token": creds.oauthToken,
          "x-client-platform": "web",
          "x-client-bundle-id": "",
          "x-client-locale": "zh_CN",
        },
        signal: AbortSignal.timeout(8_000),
      });
      if (res.ok) {
        const parsed = parseDshAccountSummary(await res.json().catch(() => null), now);
        if (parsed) return { quota: parsed, error: null };
        return { quota: null, error: "deepseek account summary schema unrecognized" };
      }
      if (!creds.apiKey) {
        return { quota: null, error: `deepseek account balance HTTP ${res.status}` };
      }
    } catch (err) {
      if (!creds.apiKey) {
        return { quota: null, error: `deepseek account balance failed: ${(err as Error).message}` };
      }
    }
  }
  if (creds.apiKey) {
    try {
      const res = await fetchImpl("https://api.deepseek.com/user/balance", {
        headers: { authorization: `Bearer ${creds.apiKey}` },
        signal: AbortSignal.timeout(8_000),
      });
      if (res.ok) {
        const parsed = parseDshApiBalance(await res.json().catch(() => null), now);
        if (parsed) return { quota: parsed, error: null };
        return { quota: null, error: "deepseek api balance schema unrecognized" };
      }
      return { quota: null, error: `deepseek api balance HTTP ${res.status}` };
    } catch (err) {
      return { quota: null, error: `deepseek api balance failed: ${(err as Error).message}` };
    }
  }
  return { quota: null, error: null };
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

export interface Probe {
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
  /** Extra keys sent right after typing [panel] (e.g. confirm slash autocomplete). */
  confirmKeys?: string[];
  /** Optional screen check that must return true before sending [panel]. */
  ready?: (screen: string) => boolean;
  /** Optional direct zero-PTY probe tried before spawning a hidden terminal. */
  direct?: () => Promise<{ quota: AgentQuota | null; error: string | null }>;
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
    // Isolate probe from project MCP servers and project hooks.
    // Note: `--no-session-persistence` is rejected in interactive TUI mode (`only works with --print`).
    command: "claude --strict-mcp-config --setting-sources user",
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
    confirmKeys: ["enter"],
    ready: (screen) => !screen.includes("Starting DSH") && !screen.includes("Checking…"),
    direct: () => probeDshDirect(),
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

/** Runs one probe: the agent's `/usage` or `/balance`, read off its screen. */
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
      if (got?.["state"] !== "live") {
        const finalScreen = (await screen()).trim().split("\n").slice(-3).join(" | ");
        throw new Error(`probe exited early: ${finalScreen || "no output"}`);
      }
      const now = await screen();
      const isReady = spec.ready ? spec.ready(now) : true;
      steady = now.trim() && isReady && now === last && i >= 4 ? steady + 1 : 0;
      last = now;
    }
    const opening = last;
    if (spec.clear.length) {
      await core.call("terminal.keys", { terminal, keys: spec.clear });
      await sleep(500);
    }
    for (let attempt = 0; attempt < 2; attempt++) {
      await core.call("terminal.send", { terminal, text: spec.panel });
      if (spec.confirmKeys?.length) {
        await sleep(400);
        await core.call("terminal.keys", { terminal, keys: spec.confirmKeys });
      }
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
const FAILED_RETRY_MS = 2 * 60_000;
const probeTtlMs = (): number => {
  const raw = Number(process.env["BAYA_PROBE_TTL_MS"]);
  return Number.isFinite(raw) && raw >= 60_000 ? raw : DEFAULT_TTL_MS;
};
const probeCacheFile = (bayaHome = BAYA_HOME): string => join(bayaHome, "cache", "quotas.json");

const known = new Map<string, AgentQuota>();
const statuses = new Map<string, ProbeStatus>();
let cacheLoaded = false;
let running: Promise<void> | null = null;

/** Hydrates cached probe readings and per-agent statuses from disk. */
export function loadProbeCache(bayaHome = BAYA_HOME): void {
  try {
    const raw = JSON.parse(readFileSync(probeCacheFile(bayaHome), "utf8")) as {
      quotas?: unknown;
      statuses?: unknown;
    };
    if (Array.isArray(raw.quotas)) {
      for (const item of raw.quotas) {
        if (item && typeof item === "object" && typeof (item as AgentQuota).agent === "string") {
          const q = item as AgentQuota;
          known.set(q.agent, q);
          if (!statuses.has(q.agent)) {
            statuses.set(q.agent, {
              agent: q.agent,
              status: "ok",
              source: "pty",
              lastAttemptAt: q.seenAt,
              lastSuccessAt: q.seenAt,
              error: null,
            });
          }
        }
      }
    }
    if (Array.isArray(raw.statuses)) {
      for (const item of raw.statuses) {
        if (item && typeof item === "object" && typeof (item as ProbeStatus).agent === "string") {
          statuses.set((item as ProbeStatus).agent, item as ProbeStatus);
        }
      }
    }
  } catch {
    // No cache yet or corrupt cache: ignore.
  }
}

/** Atomically persists current probe readings and per-agent diagnostics to disk. */
export function saveProbeCache(bayaHome = BAYA_HOME): void {
  try {
    const file = probeCacheFile(bayaHome);
    mkdirSync(join(bayaHome, "cache"), { recursive: true, mode: 0o700 });
    writeFileAtomicSync(
      file,
      `${JSON.stringify(
        {
          quotas: [...known.values()],
          statuses: [...statuses.values()],
        },
        null,
        2,
      )}\n`,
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

/** Diagnostic status of each probed agent (ok / failed / skipped + last error). */
export function probeStatuses(): ProbeStatus[] {
  if (!cacheLoaded) {
    cacheLoaded = true;
    loadProbeCache();
  }
  return [...statuses.values()];
}

/** True while a probe runs (the phone asks again shortly). */
export function probing(): boolean {
  return running !== null;
}

function isAgentDue(agent: string, now: number, force: boolean): boolean {
  if (force) return true;
  const st = statuses.get(agent);
  if (!st) return true;
  if (st.status === "ok" && st.lastSuccessAt !== null) {
    return now - st.lastSuccessAt >= probeTtlMs();
  }
  // Failed or skipped probes retry much sooner without re-probing healthy agents.
  return now - st.lastAttemptAt >= FAILED_RETRY_MS;
}

/**
 * Reads due agents' limits in the background. Healthy agents stay cached for
 * `BAYA_PROBE_TTL_MS` (default 20 min); failed agents retry after 2 minutes;
 * `force: true` refreshes every installed agent immediately.
 */
export function refreshProbes(core: HerdrCore = herdr, options: { force?: boolean } = {}): void {
  if (!cacheLoaded) {
    cacheLoaded = true;
    loadProbeCache();
  }
  const force = options.force === true;
  const now = Date.now();
  const due = PROBES.filter((spec) => isAgentDue(spec.agent, now, force));
  if (running || due.length === 0) return;

  running = (async () => {
    const herdrOk = await core.available();
    if (herdrOk) {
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
    }

    for (const spec of due) {
      const attemptAt = Date.now();
      const prev = statuses.get(spec.agent);

      // 1. Prefer direct zero-PTY API probe when available (e.g. dsh OAuth / API key).
      if (spec.direct) {
        const directResult = await spec.direct().catch((err: unknown) => ({
          quota: null,
          error: (err as Error).message,
        }));
        if (directResult.quota) {
          known.set(spec.agent, directResult.quota);
          statuses.set(spec.agent, {
            agent: spec.agent,
            status: "ok",
            source: "api",
            lastAttemptAt: attemptAt,
            lastSuccessAt: attemptAt,
            error: null,
          });
          continue;
        }
        if (directResult.error) {
          console.error(`[baya] direct quota probe failed (${spec.agent}): ${directResult.error}`);
        }
      }

      // 2. PTY panel probe via herdr-core.
      const cwd = spec.folder();
      const hasBin = cwd ? Boolean(await findExecutable(spec.binary)) : false;
      if (!cwd || !hasBin) {
        statuses.set(spec.agent, {
          agent: spec.agent,
          status: "skipped",
          source: "none",
          lastAttemptAt: attemptAt,
          lastSuccessAt: prev?.lastSuccessAt ?? null,
          error: !cwd ? "no trusted folder found" : `${spec.binary} not in PATH`,
        });
        continue;
      }
      if (!herdrOk) {
        statuses.set(spec.agent, {
          agent: spec.agent,
          status: "failed",
          source: "pty",
          lastAttemptAt: attemptAt,
          lastSuccessAt: prev?.lastSuccessAt ?? null,
          error: "herdr-core unavailable",
        });
        continue;
      }

      try {
        const quota = await probe(core, spec, cwd);
        if (quota) {
          known.set(spec.agent, quota);
          statuses.set(spec.agent, {
            agent: spec.agent,
            status: "ok",
            source: "pty",
            lastAttemptAt: attemptAt,
            lastSuccessAt: attemptAt,
            error: null,
          });
        } else {
          const msg = `${spec.panel} panel did not render recognizable quota`;
          console.error(`[baya] quota probe failed (${spec.agent}): ${msg}`);
          statuses.set(spec.agent, {
            agent: spec.agent,
            status: "failed",
            source: "pty",
            lastAttemptAt: attemptAt,
            lastSuccessAt: prev?.lastSuccessAt ?? null,
            error: msg,
          });
        }
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        console.error(`[baya] quota probe failed (${spec.agent}): ${msg}`);
        statuses.set(spec.agent, {
          agent: spec.agent,
          status: "failed",
          source: "pty",
          lastAttemptAt: attemptAt,
          lastSuccessAt: prev?.lastSuccessAt ?? null,
          error: msg,
        });
      }
    }
    saveProbeCache();
  })().finally(() => {
    running = null;
  });
}
