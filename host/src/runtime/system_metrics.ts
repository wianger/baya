/**
 * Cross-platform real-time host telemetry sampler:
 * - True CPU utilization via `os.cpus()` tick deltas (works on Windows, Linux/WSL, macOS)
 * - Disk space via Node `statfsSync` (no shell spawning)
 * - NVIDIA GPU utilization / VRAM / temperature via async `nvidia-smi` (cached)
 * - 10-minute rolling ring buffer (120 samples @ 5s) for mobile sparklines
 */
import { execFile } from "node:child_process";
import { existsSync, statfsSync } from "node:fs";
import { cpus, freemem, homedir, platform, totalmem } from "node:os";

export interface CpuTicks {
  idle: number;
  total: number;
}

export interface DiskMetrics {
  path: string;
  totalBytes: number;
  usedBytes: number;
  freeBytes: number;
  usedPct: number;
}

export interface GpuMetrics {
  name: string;
  utilPct: number;
  memoryUsedMb: number;
  memoryTotalMb: number;
  memoryUsedPct: number;
  temperatureC: number | null;
}

export interface TelemetryPoint {
  at: number;
  cpuPct: number;
  memPct: number;
  rttMs: number | null;
  gpuPct: number | null;
}

const HISTORY_LIMIT = 120; // 120 * 5s = 10 minutes
const CPU_INTERVAL_MS = 2_000;
const HISTORY_INTERVAL_MS = 5_000;
const GPU_INTERVAL_MS = 10_000;
const NVIDIA_QUERY_ARGS = [
  "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu",
  "--format=csv,noheader,nounits",
];

export function readCpuTicks(): CpuTicks {
  let idle = 0;
  let total = 0;
  for (const cpu of cpus()) {
    const t = cpu.times;
    idle += t.idle;
    total += t.user + t.nice + t.sys + t.idle + t.irq;
  }
  return { idle, total };
}

export function computeCpuDeltaPct(prev: CpuTicks, next: CpuTicks): number {
  const dt = next.total - prev.total;
  const di = next.idle - prev.idle;
  if (dt <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((1 - di / dt) * 100)));
}

export function parseNvidiaSmiOutput(stdout: string): GpuMetrics | null {
  const line = stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => l.length > 0);
  if (!line) return null;
  const parts = line.split(",").map((p) => p.trim());
  if (parts.length < 4) return null;
  const name = parts[0]!;
  const utilPct = Math.min(100, Math.max(0, Math.round(Number.parseFloat(parts[1]!) || 0)));
  const memoryUsedMb = Math.max(0, Math.round(Number.parseFloat(parts[2]!) || 0));
  const memoryTotalMb = Math.max(0, Math.round(Number.parseFloat(parts[3]!) || 0));
  const tempRaw = parts.length >= 5 ? Number.parseFloat(parts[4]!) : Number.NaN;
  const temperatureC = Number.isFinite(tempRaw) ? Math.round(tempRaw) : null;
  const memoryUsedPct =
    memoryTotalMb > 0 ? Math.min(100, Math.round((memoryUsedMb / memoryTotalMb) * 100)) : 0;
  return {
    name,
    utilPct,
    memoryUsedMb,
    memoryTotalMb,
    memoryUsedPct,
    temperatureC,
  };
}

function resolveNvidiaSmiBin(): string | null {
  if (platform() === "win32") return "nvidia-smi";
  if (existsSync("/usr/lib/wsl/lib/nvidia-smi")) return "/usr/lib/wsl/lib/nvidia-smi";
  if (existsSync("/usr/bin/nvidia-smi")) return "/usr/bin/nvidia-smi";
  return "nvidia-smi";
}

export function readDiskMetrics(targetPath = homedir()): DiskMetrics | null {
  try {
    const st = statfsSync(targetPath);
    const blockSize = Number(st.bsize) || Number(st.frsize) || 4096;
    const totalBytes = Math.max(0, Number(st.blocks) * blockSize);
    const freeBytes = Math.max(0, Number(st.bavail) * blockSize);
    const usedBytes = Math.max(0, totalBytes - freeBytes);
    const usedPct = totalBytes > 0 ? Math.min(100, Math.round((usedBytes / totalBytes) * 100)) : 0;
    return {
      path: targetPath,
      totalBytes,
      usedBytes,
      freeBytes,
      usedPct,
    };
  } catch {
    return null;
  }
}

export class SystemMetricsSampler {
  private prevTicks: CpuTicks = readCpuTicks();
  private lastCpuPct = 0;
  private hasCpuSample = false;
  private prevProcUsage = process.cpuUsage();
  private prevProcTime = process.hrtime.bigint();
  private lastProcCpuPct = 0;
  private lastGpu: GpuMetrics | null = null;
  private gpuUnavailable = false;
  private gpuProbing = false;
  private lastGpuProbeAt = 0;
  private lastHistoryAt = 0;
  private readonly points: TelemetryPoint[] = [];
  private timer: ReturnType<typeof setInterval> | null = null;
  private rttProvider: (() => number | null) | null = null;

  ensureStarted(rttProvider?: () => number | null): void {
    if (rttProvider) this.rttProvider = rttProvider;
    if (this.timer) return;
    // Prime GPU asynchronously without blocking collectObservability().
    this.maybeRefreshGpu();
    this.timer = setInterval(() => {
      this.tick();
    }, CPU_INTERVAL_MS);
    this.timer.unref();
  }

  private tick(): void {
    this.sampleCpuNow();
    const now = Date.now();
    if (now - this.lastHistoryAt >= HISTORY_INTERVAL_MS - 250) {
      this.recordHistoryPoint(now);
    }
    this.maybeRefreshGpu();
  }

  sampleCpuNow(): number {
    const next = readCpuTicks();
    const dt = next.total - this.prevTicks.total;
    if (dt >= 50) {
      this.lastCpuPct = computeCpuDeltaPct(this.prevTicks, next);
      this.prevTicks = next;
      this.hasCpuSample = true;
    }
    const nowHr = process.hrtime.bigint();
    const elapsedUs = Number(nowHr - this.prevProcTime) / 1000;
    if (elapsedUs >= 200_000) {
      const diff = process.cpuUsage(this.prevProcUsage);
      const usedUs = diff.user + diff.system;
      const cores = Math.max(1, cpus().length);
      this.lastProcCpuPct = Math.min(
        100,
        Math.max(0, Math.round((usedUs / (elapsedUs * cores)) * 1000) / 10),
      );
      this.prevProcUsage = process.cpuUsage();
      this.prevProcTime = nowHr;
    }
    return this.lastCpuPct;
  }

  cpuUsagePct(): number {
    this.sampleCpuNow();
    return this.lastCpuPct;
  }

  hasSample(): boolean {
    return this.hasCpuSample;
  }

  processCpuPct(): number {
    return this.lastProcCpuPct;
  }

  gpu(): GpuMetrics | null {
    this.maybeRefreshGpu();
    return this.lastGpu;
  }

  history(): TelemetryPoint[] {
    if (this.points.length === 0) {
      this.recordHistoryPoint(Date.now());
    }
    return this.points.slice();
  }

  private recordHistoryPoint(now: number): void {
    const memTotal = totalmem();
    const memUsed = Math.max(0, memTotal - freemem());
    const memPct = memTotal > 0 ? Math.round((memUsed / memTotal) * 100) : 0;
    const rttMs = this.rttProvider ? this.rttProvider() : null;
    this.points.push({
      at: now,
      cpuPct: this.lastCpuPct,
      memPct,
      rttMs,
      gpuPct: this.lastGpu ? this.lastGpu.utilPct : null,
    });
    if (this.points.length > HISTORY_LIMIT) {
      this.points.splice(0, this.points.length - HISTORY_LIMIT);
    }
    this.lastHistoryAt = now;
  }

  private maybeRefreshGpu(): void {
    if (this.gpuUnavailable || this.gpuProbing) return;
    const now = Date.now();
    if (this.lastGpuProbeAt > 0 && now - this.lastGpuProbeAt < GPU_INTERVAL_MS) return;
    const bin = resolveNvidiaSmiBin();
    if (!bin) {
      this.gpuUnavailable = true;
      return;
    }
    this.gpuProbing = true;
    this.lastGpuProbeAt = now;
    execFile(
      bin,
      NVIDIA_QUERY_ARGS,
      { timeout: 2_500, windowsHide: true, maxBuffer: 64 * 1024 },
      (err, stdout) => {
        this.gpuProbing = false;
        if (err) {
          // Permanent ENOENT means no nvidia-smi on this host; stop polling.
          if ((err as NodeJS.ErrnoException).code === "ENOENT") {
            this.gpuUnavailable = true;
          }
          return;
        }
        const parsed = parseNvidiaSmiOutput(stdout);
        if (parsed) this.lastGpu = parsed;
      },
    );
  }

  stop(): void {
    if (this.timer) {
      clearInterval(this.timer);
      this.timer = null;
    }
  }
}

export const hostMetrics = new SystemMetricsSampler();
