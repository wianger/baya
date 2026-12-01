import { describe, expect, it } from "vitest";
import {
  agyUsage,
  claudeUsage,
  dshBalance,
  durationMs,
  PROBES,
  parseDshAccountSummary,
  parseDshApiBalance,
} from "../src/runtime/usage_probes.ts";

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

describe("dsh's /balance report", () => {
  it("reads the DeepSeek wallet, its halves and availability", () => {
    const screen = [
      "DeepSeek 余额 ¥12.34 · 可用",
      "CNY 总额 ¥12.34 · 赠送 ¥2.00 · 充值 ¥10.34",
    ].join("\n");
    expect(dshBalance(screen, NOW)).toEqual({
      agent: "dsh",
      plan: null,
      windows: [],
      balance: {
        currency: "CNY",
        total: "12.34",
        granted: "2.00",
        toppedUp: "10.34",
        available: true,
      },
      seenAt: NOW,
    });
  });

  it("is nothing while the balance is still loading or failed", () => {
    expect(dshBalance("DeepSeek 余额 · 查询中…", NOW)).toBeNull();
    expect(dshBalance("DeepSeek 余额 · 查询失败", NOW)).toBeNull();
  });
});

describe("probe isolation & direct DeepSeek API parsers", () => {
  it("runs Claude /usage probe without MCP servers or project hooks (and without --no-session-persistence)", () => {
    const claude = PROBES.find((p) => p.agent === "claude");
    expect(claude?.binary).toBe("claude");
    expect(claude?.command).toContain("--strict-mcp-config");
    expect(claude?.command).toContain("--setting-sources user");
    // Claude Code rejects --no-session-persistence in interactive TUI mode.
    expect(claude?.command).not.toContain("--no-session-persistence");
  });

  it("configures dsh probe with startup readiness check, enter confirm, and direct API fast-path", () => {
    const dsh = PROBES.find((p) => p.agent === "dsh");
    expect(dsh?.confirmKeys).toEqual(["enter"]);
    expect(dsh?.ready?.("● Starting DSH…")).toBe(false);
    expect(dsh?.ready?.("Claude · Checking…")).toBe(false);
    expect(dsh?.ready?.("deepseek-flash · Max")).toBe(true);
    expect(typeof dsh?.direct).toBe("function");
  });

  it("parses DeepSeek Platform OAuth get_user_summary wallets", () => {
    const payload = {
      code: 0,
      data: {
        biz_code: 0,
        biz_data: {
          normal_wallets: [{ currency: "CNY", balance: "61.7223997400000000" }],
          bonus_wallets: [{ currency: "CNY", balance: "5.00" }],
        },
      },
    };
    expect(parseDshAccountSummary(payload, NOW)).toEqual({
      agent: "dsh",
      plan: "DeepSeek Account",
      windows: [],
      balance: {
        currency: "CNY",
        total: "66.72",
        granted: "5.00",
        toppedUp: "61.72",
        available: true,
      },
      seenAt: NOW,
    });
  });

  it("parses DeepSeek official API /user/balance response", () => {
    const payload = {
      is_available: true,
      balance_infos: [
        {
          currency: "CNY",
          total_balance: "18.50",
          granted_balance: "3.50",
          topped_up_balance: "15.00",
        },
      ],
    };
    expect(parseDshApiBalance(payload, NOW)).toEqual({
      agent: "dsh",
      plan: "DeepSeek API",
      windows: [],
      balance: {
        currency: "CNY",
        total: "18.50",
        granted: "3.50",
        toppedUp: "15.00",
        available: true,
      },
      seenAt: NOW,
    });
  });
});
