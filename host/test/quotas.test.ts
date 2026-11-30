import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { codexQuota } from "../src/runtime/quotas.ts";

describe("Codex's plan limits", () => {
  it("are the newest rate_limits its sessions recorded", () => {
    const home = mkdtempSync(join(tmpdir(), "codex-"));
    const day = join(home, "sessions", "2026", "12", "01");
    mkdirSync(day, { recursive: true });
    const event = (used: number) =>
      JSON.stringify({
        timestamp: "2026-11-29T14:00:00.000Z",
        type: "event_msg",
        payload: {
          type: "token_count",
          rate_limits: {
            primary: { used_percent: used, window_minutes: 10080, resets_at: 1795969269 },
            secondary: null,
            plan_type: "plus",
          },
        },
      });
    writeFileSync(join(day, "rollout-a.jsonl"), `${event(40)}\n${event(87)}\n{"type":"other"}\n`);
    const before = Date.parse("2026-11-29T15:00:00.000Z");
    expect(codexQuota(home, before)).toEqual({
      agent: "codex",
      plan: "plus",
      windows: [{ usedPct: 87, windowMinutes: 10080, resetsAt: 1795969269000 }],
      seenAt: Date.parse("2026-11-29T14:00:00.000Z"),
    });
    // Past its reset, the window has started over.
    expect(codexQuota(home, 1795969269000 + 1)?.windows).toEqual([
      { usedPct: 0, windowMinutes: 10080, resetsAt: null },
    ]);
  });

  it("is unknown without sessions", () => {
    expect(codexQuota(mkdtempSync(join(tmpdir(), "codex-")))).toBeNull();
  });
});
