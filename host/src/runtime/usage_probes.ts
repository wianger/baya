/**
 * Plan limits that only the agent itself can ask for: Claude Code and the
 * Antigravity CLI keep none on disk, but each shows them on its own `/usage`
 * panel. A probe starts the agent in a hidden herdr-core terminal, opens the
 * panel, reads the screen and closes it, so no sign-in ever passes through
 * Baya. Nothing the person uses is touched; Antigravity's empty
 * conversation from the probe is removed.
 */
import { existsSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { Json } from "../acp/jsonrpc.ts";
import { agyFolder, agySteps, lastWrite } from "../herdr/agy.ts";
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

/** Where Antigravity last worked: a folder it trusts, so it opens without asking. */
function agyLastFolder(): string | null {
  const dir = agyConversations();
  try {
    const newest = readdirSync(dir)
      .filter((n) => n.endsWith(".db"))
      .map((n) => join(dir, n))
      .sort((a, b) => lastWrite(b) - lastWrite(a));
    for (const path of newest.slice(0, 10)) {
      const folder = agyFolder(path);
      if (folder && existsSync(folder) && agySteps(path).some((s) => s.kind === "user")) {
        return folder;
      }
    }
  } catch {
    // None yet.
  }
  return null;
}

function agyIds(): Set<string> {
  try {
    return new Set(readdirSync(agyConversations()).filter((n) => n.endsWith(".db")));
  } catch {
    return new Set();
  }
}

/** Antigravity's conversations the probe started, if nobody spoke in them. */
function dropProbeConversations(before: Set<string>): void {
  for (const name of agyIds()) {
    if (before.has(name)) continue;
    const path = join(agyConversations(), name);
    try {
      if (agySteps(path).some((s) => s.kind === "user")) continue;
    } catch {
      continue;
    }
    for (const part of ["", "-wal", "-shm"]) rmSync(`${path}${part}`, { force: true });
  }
}

interface Probe {
  agent: "claude" | "agy";
  command: string;
  /** A folder the agent opens in without asking to trust it. */
  folder: () => string | null;
  /** Keys that clear what the agent shows first (a promotion). */
  clear: string[];
  read: (screen: string) => AgentQuota | null;
}

export const PROBES: Probe[] = [
  { agent: "claude", command: "claude", folder: claudeFolder, clear: [], read: claudeUsage },
  { agent: "agy", command: "agy", folder: agyLastFolder, clear: ["esc"], read: agyUsage },
];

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
      await core.call("terminal.send", { terminal, text: "/usage" });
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
    await core.call("terminal.keys", { terminal, keys: ["esc"] }).catch(() => {});
    await core.call("terminal.kill", { terminal }).catch(() => {});
    await sleep(500);
    await core.call("terminal.rm", { terminal }).catch(() => {});
    if (before) dropProbeConversations(before);
  }
}

const TTL_MS = 10 * 60_000;
const known = new Map<string, AgentQuota>();
let lastRun = 0;
let running: Promise<void> | null = null;

/** What the probes last read. */
export function probedQuotas(): AgentQuota[] {
  return [...known.values()];
}

/** True while a probe runs (the phone asks again shortly). */
export function probing(): boolean {
  return running !== null;
}

/**
 * Reads each installed agent's limits again when the last read is older
 * than ten minutes; one round at a time.
 */
export function refreshProbes(core: HerdrCore = herdr): void {
  if (running || Date.now() - lastRun < TTL_MS) return;
  lastRun = Date.now();
  running = (async () => {
    if (!(await core.available())) return;
    for (const spec of PROBES) {
      const cwd = spec.folder();
      if (!cwd || !(await findExecutable(spec.command))) continue;
      const quota = await probe(core, spec, cwd).catch(() => null);
      if (quota) known.set(spec.agent, quota);
    }
  })().finally(() => {
    running = null;
  });
}
