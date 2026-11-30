import { describe, expect, it } from "vitest";
import { agyUsage, claudeUsage, durationMs } from "../src/runtime/usage_probes.ts";

const NOW = Date.parse("2026-12-01T05:30:00Z");

describe("Claude Code's /usage panel", () => {
  it("gives each current limit, its share used and its reset", () => {
    const screen = [
      "▝▜██████▀  Opus 5.5 with medium effort · Claude Pro",
      "  Settings  Status   Config   Usage   Stats",
      "  Current session",
      "  ███████████████████▌                               39% used",
      "  Resets 8:50am (Asia/Shanghai)",
      "  Current week (all models)",
      "  ███████                                            14% used",
      "  Resets Dec 4, 5am (Asia/Shanghai)",
      "  What's contributing to your usage?",
    ].join("\n");
    expect(claudeUsage(screen, NOW)).toEqual({
      agent: "claude",
      plan: "Claude Pro",
      seenAt: NOW,
      windows: [
        {
          label: "Current session",
          usedPct: 39,
          windowMinutes: 300,
          resetsAt: null,
          resetsText: "8:50am (Asia/Shanghai)",
        },
        {
          label: "Current week (all models)",
          usedPct: 14,
          windowMinutes: 10080,
          resetsAt: null,
          resetsText: "Dec 4, 5am (Asia/Shanghai)",
        },
      ],
    });
  });

  it("is nothing before the panel shows", () => {
    expect(claudeUsage("❯ \n  ⏵⏵ auto mode on")).toBeNull();
  });
});

describe("Antigravity's /usage panel", () => {
  it("gives each model group's weekly and five-hour share left", () => {
    const screen = [
      "      ▀▀▀▀▀▀       someone@example.com (Google AI Pro)",
      "└ Models & Quota",
      "GEMINI MODELS",
      "  Models within this group: Gemini 4 Neon, Gemini 3.8 Flash",
      "  Weekly Limit Remaining",
      "    [░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░] 0.12%",
      "    Refreshes in 5d 20h 22m",
      "  Five Hour Limit Remaining",
      "    [████████████████████████████████████████░░░░░░░░░░] 80.94%",
      "    Refreshes in 2h 30m",
      "CLAUDE AND GPT MODELS",
      "  Weekly Limit Remaining",
      "    [██████████████████████████████████████████████████] 100.00%",
      "    Quota available",
    ].join("\n");
    const quota = agyUsage(screen, NOW);
    expect(quota?.plan).toBe("Google AI Pro");
    expect(quota?.windows).toEqual([
      {
        label: "Gemini",
        usedPct: 100,
        windowMinutes: 10080,
        resetsAt: NOW + durationMs("5d 20h 22m")!,
      },
      { label: "Gemini", usedPct: 19, windowMinutes: 300, resetsAt: NOW + durationMs("2h 30m")! },
      { label: "Claude & GPT", usedPct: 0, windowMinutes: 10080, resetsAt: null },
    ]);
  });
});
