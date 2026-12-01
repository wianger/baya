/**
 * Host & session observability snapshot: CPU / RAM / uptime, Noise transport
 * RTT & compression ratio, and per-session Token usage + estimated USD cost.
 */
import { arch, cpus, freemem, hostname, loadavg, platform, totalmem, uptime } from "node:os";
import { HeadlessAcpSession } from "../acp/headless_session.ts";
import type { SessionHub } from "../acp/hub.ts";
import { PaneSession } from "../herdr/pane_session.ts";
import { transportStats } from "../transport/direct_server.ts";
import { type AgentQuota, agentQuotas } from "./quotas.ts";
import {
  type DiskMetrics,
  type GpuMetrics,
  hostMetrics,
  readDiskMetrics,
  type TelemetryPoint,
} from "./system_metrics.ts";
import { type ProbeStatus, probeStatuses, probing } from "./usage_probes.ts";
import { packageVersion } from "./version.ts";

export interface SessionTokenTelemetry {
  sessionId: string;
  title: string;
  agent: string;
  workspace: string;
  model: string | null;
  status: string;
  contextUsed: number;
  contextWindow: number;
  contextPct: number;
  highContextWarning: boolean;
  estimatedCostUsd: number;
}

export interface HostObservabilitySnapshot {
  collectedAt: number;
  host: {
    hostname: string;
    platform: string;
    arch: string;
    version: string;
    nodeVersion: string;
    processUptimeSec: number;
    systemUptimeSec: number;
    cpuCount: number;
    loadAvg1m: number | null;
    cpuUsagePct: number;
    processCpuPct: number;
    memoryTotalBytes: number;
    memoryUsedBytes: number;
    memoryUsedPct: number;
    processRssBytes: number;
    disk: DiskMetrics | null;
    gpu: GpuMetrics | null;
  };
  history: TelemetryPoint[];
  transport: {
    connectedPhones: number;
    postQuantumLinks: number;
    compressedLinks: number;
    quicLinks: number;
    lastRttMs: number | null;
    bytesSent: number;
    bytesReceived: number;
    bytesUncompressedSent: number;
    compressionSavedPct: number;
  };
  usage: {
    activeSessions: number;
    workingSessions: number;
    blockedSessions: number;
    totalContextTokens: number;
    totalEstimatedCostUsd: number;
    highContextCount: number;
    sessions: SessionTokenTelemetry[];
  };
  /** Each agent's plan limits, where the agent reports them. */
  quotas: AgentQuota[];
  /** Limits are being read again: ask once more shortly. */
  quotasPending: boolean;
  /** Per-agent probe diagnostic status (ok / failed / skipped + error). */
  probeStatus: ProbeStatus[];
}

/** Rough blended USD price per 1M tokens for mobile cost visibility. */
function blendedRatePerMillion(agent: string, model: string | null): number {
  const probe = `${agent} ${model ?? ""}`.toLowerCase();
  if (probe.includes("opus")) return 25.0;
  if (probe.includes("haiku")) return 1.25;
  if (probe.includes("claude") || probe.includes("sonnet")) return 4.5;
  if (probe.includes("deepseek") || probe.includes("dsh")) return 0.45;
  if (probe.includes("gemini") || probe.includes("agy") || probe.includes("antigravity")) {
    return 1.75;
  }
  if (probe.includes("codex") || probe.includes("gpt") || probe.includes("o3")) return 3.5;
  return 2.5;
}

/** Estimates USD cost from token volume + agent/model family (clearly approximate). */
export function estimateTokenCostUsd(tokens: number, agent: string, model: string | null): number {
  if (!Number.isFinite(tokens) || tokens <= 0) return 0;
  const usd = (tokens / 1_000_000) * blendedRatePerMillion(agent, model);
  return Math.round(usd * 10_000) / 10_000;
}

export function collectObservability(
  hub: SessionHub,
  options: { forceQuotas?: boolean } = {},
): HostObservabilitySnapshot {
  hostMetrics.ensureStarted(() => transportStats().lastRttMs);
  const cpuCount = Math.max(1, cpus().length);
  const isWin = platform() === "win32";
  const loadAvg1m = isWin ? null : Math.round((loadavg()[0] ?? 0) * 100) / 100;
  const cpuUsagePct = hostMetrics.cpuUsagePct();
  const processCpuPct = hostMetrics.processCpuPct();
  const memTotal = totalmem();
  const memFree = freemem();
  const memUsed = Math.max(0, memTotal - memFree);
  const memUsedPct = memTotal > 0 ? Math.round((memUsed / memTotal) * 100) : 0;
  const disk = readDiskMetrics();
  const gpu = hostMetrics.gpu();

  const net = transportStats();
  const savedPct =
    net.bytesUncompressedSent > 0 && net.bytesUncompressedSent > net.bytesSent
      ? Math.round(((net.bytesUncompressedSent - net.bytesSent) / net.bytesUncompressedSent) * 100)
      : 0;

  const sessions: SessionTokenTelemetry[] = [];
  let workingSessions = 0;
  let blockedSessions = 0;
  let totalContextTokens = 0;
  let totalEstimatedCostUsd = 0;
  let highContextCount = 0;

  for (const conv of hub.list()) {
    if (!(conv instanceof PaneSession) && !(conv instanceof HeadlessAcpSession)) continue;
    const metrics = conv.tokenMetrics();
    const contextPct =
      metrics.contextWindow > 0
        ? Math.min(100, Math.round((metrics.contextUsed / metrics.contextWindow) * 100))
        : 0;
    const highContextWarning = contextPct >= 80;
    const cost = estimateTokenCostUsd(metrics.contextUsed, conv.agent, metrics.model);
    const isBlocked =
      conv instanceof PaneSession ? conv.blocked || conv.hasQuestion : conv.hasQuestion;
    const isWorking = conv.working;
    if (isWorking) workingSessions++;
    if (isBlocked) blockedSessions++;
    totalContextTokens += metrics.contextUsed;
    totalEstimatedCostUsd += cost;
    if (highContextWarning) highContextCount++;
    sessions.push({
      sessionId: conv.id,
      title: conv.record.title || conv.id,
      agent: conv.agent,
      workspace: conv instanceof PaneSession ? conv.workspace : conv.cwd,
      model: metrics.model,
      status: isBlocked ? "blocked" : isWorking ? "working" : "idle",
      contextUsed: metrics.contextUsed,
      contextWindow: metrics.contextWindow,
      contextPct,
      highContextWarning,
      estimatedCostUsd: cost,
    });
  }

  sessions.sort((a, b) => b.contextUsed - a.contextUsed);

  return {
    collectedAt: Date.now(),
    host: {
      hostname: hostname(),
      platform: platform(),
      arch: arch(),
      version: packageVersion(),
      nodeVersion: process.version,
      processUptimeSec: Math.round(process.uptime()),
      systemUptimeSec: Math.round(uptime()),
      cpuCount,
      loadAvg1m,
      cpuUsagePct,
      processCpuPct,
      memoryTotalBytes: memTotal,
      memoryUsedBytes: memUsed,
      memoryUsedPct: memUsedPct,
      processRssBytes: process.memoryUsage().rss,
      disk,
      gpu,
    },
    history: hostMetrics.history(),
    transport: {
      ...net,
      compressionSavedPct: savedPct,
    },
    usage: {
      activeSessions: sessions.length,
      workingSessions,
      blockedSessions,
      totalContextTokens,
      totalEstimatedCostUsd: Math.round(totalEstimatedCostUsd * 10_000) / 10_000,
      highContextCount,
      sessions,
    },
    quotas: agentQuotas({ force: options.forceQuotas === true }),
    quotasPending: probing(),
    probeStatus: probeStatuses(),
  };
}
