import { describe, expect, it } from "vitest";
import {
  computeCpuDeltaPct,
  parseNvidiaSmiOutput,
  readDiskMetrics,
  SystemMetricsSampler,
} from "../src/runtime/system_metrics.ts";

describe("system_metrics", () => {
  it("computes real CPU utilization from tick deltas", () => {
    expect(computeCpuDeltaPct({ idle: 100, total: 200 }, { idle: 175, total: 300 })).toBe(25);
    expect(computeCpuDeltaPct({ idle: 100, total: 200 }, { idle: 100, total: 300 })).toBe(100);
    expect(computeCpuDeltaPct({ idle: 100, total: 200 }, { idle: 200, total: 300 })).toBe(0);
    expect(computeCpuDeltaPct({ idle: 100, total: 200 }, { idle: 100, total: 200 })).toBe(0);
  });

  it("parses nvidia-smi CSV output including fractional temperatures", () => {
    const gpu = parseNvidiaSmiOutput("NVIDIA GeForce RTX 4060 Laptop GPU, 42, 2048, 8188, 54.30\n");
    expect(gpu).toEqual({
      name: "NVIDIA GeForce RTX 4060 Laptop GPU",
      utilPct: 42,
      memoryUsedMb: 2048,
      memoryTotalMb: 8188,
      memoryUsedPct: 25,
      temperatureC: 54,
    });
    expect(parseNvidiaSmiOutput("")).toBeNull();
  });

  it("reads local disk metrics via statfs", () => {
    const disk = readDiskMetrics();
    expect(disk).not.toBeNull();
    expect(disk!.totalBytes).toBeGreaterThan(0);
    expect(disk!.usedPct).toBeGreaterThanOrEqual(0);
    expect(disk!.usedPct).toBeLessThanOrEqual(100);
  });

  it("maintains bounded telemetry history points", () => {
    const sampler = new SystemMetricsSampler();
    const history = sampler.history();
    expect(history.length).toBeGreaterThanOrEqual(1);
    expect(history[0]!.cpuPct).toBeGreaterThanOrEqual(0);
    expect(history[0]!.memPct).toBeGreaterThanOrEqual(0);
    sampler.stop();
  });
});
