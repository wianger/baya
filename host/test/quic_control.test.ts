import { describe, expect, test } from "vitest";
import { LossTracker, Pacer } from "../src/transport/congestion.ts";

describe("Pacer", () => {
  test("lets a burst through, then asks for the missing time", () => {
    const pacer = new Pacer(10_000);
    expect(pacer.delay(8_000, 100_000, 0)).toBe(0);
    pacer.spend(8_000, 100_000, 0);
    expect(pacer.delay(8_000, 100_000, 0)).toBeGreaterThan(0);
    // 100 ms at 100 KB/s refills the bucket.
    expect(pacer.delay(8_000, 100_000, 100)).toBe(0);
  });
});

describe("LossTracker", () => {
  test("a hole followed by three ACKs asks for a fast retransmit", () => {
    const loss = new LossTracker();
    expect(loss.onAck(1, 0)).toBe(false);
    expect(loss.onAck(1, 1)).toBe(false);
    // 2 is lost; 3, 4, 5 arrive.
    expect(loss.onAck(1, 3)).toBe(false);
    expect(loss.onAck(1, 4)).toBe(false);
    expect(loss.onAck(1, 5)).toBe(true);
    expect(loss.acked(1)).toBe(5);
    // The missing 2 arrives; 3–5 were already acknowledged, so no repeat.
    expect(loss.onAck(1, 2)).toBe(false);
    expect(loss.onAck(1, 6)).toBe(false);
    expect(loss.onAck(1, 7)).toBe(false);
    expect(loss.onAck(1, 8)).toBe(false);
  });

  test("in-order ACKs never trigger it, and streams are independent", () => {
    const loss = new LossTracker();
    for (let seq = 0; seq < 10; seq++) expect(loss.onAck(1, seq)).toBe(false);
    expect(loss.onAck(2, 5)).toBe(false);
    expect(loss.acked(2)).toBe(5);
  });
});
