import { describe, expect, test } from "vitest";
import { CongestionWindow, LossTracker, Pacer, ReplayWindow } from "../src/transport/congestion.ts";

describe("CongestionWindow", () => {
  test("grows in slow start, backs off smoothly on loss and resets on timeout", () => {
    const cwnd = new CongestionWindow();
    const start = cwnd.bytes;
    expect(start).toBe(128 * 1024);

    cwnd.onAck(64 * 1024);
    expect(cwnd.bytes).toBeGreaterThan(start);

    const beforeLoss = cwnd.bytes;
    cwnd.onLoss();
    expect(cwnd.bytes).toBe(Math.max(cwnd.floor, Math.floor(beforeLoss * 0.85)));

    cwnd.onTimeout();
    expect(cwnd.bytes).toBe(cwnd.floor);
    expect(cwnd.bytes).toBeGreaterThanOrEqual(64 * 1024 + 12);
  });

  test("never exceeds its ceiling", () => {
    const cwnd = new CongestionWindow(128 * 1024);
    for (let i = 0; i < 100; i++) cwnd.onAck(64 * 1024);
    expect(cwnd.bytes).toBe(128 * 1024);
  });
});

describe("LossTracker", () => {
  test("ignores duplicate ACKs below next and recovers multiple sequential holes", () => {
    const loss = new LossTracker();
    expect(loss.onAck(1, 0)).toBe(false);
    expect(loss.onAck(1, 1)).toBe(false);
    // Repeated duplicate ACKs for already in-order sequences must never trigger fast retransmit.
    expect(loss.onAck(1, 0)).toBe(false);
    expect(loss.onAck(1, 0)).toBe(false);
    expect(loss.onAck(1, 1)).toBe(false);
    expect(loss.onAck(1, 1)).toBe(false);

    // Hole at seq 2 and another hole at seq 6.
    expect(loss.onAck(1, 3)).toBe(false);
    expect(loss.onAck(1, 4)).toBe(false);
    expect(loss.onAck(1, 5)).toBe(true); // First hole triggers fast retransmit once.
    expect(loss.onAck(1, 7)).toBe(false);
    expect(loss.onAck(1, 8)).toBe(false);
    expect(loss.onAck(1, 9)).toBe(false);
    // Filling seq 2 advances next to 6 while {7, 8, 9} remain buffered -> triggers fast retransmit for seq 6!
    expect(loss.onAck(1, 2)).toBe(true);
    expect(loss.onAck(1, 6)).toBe(false);
  });
});

describe("ReplayWindow", () => {
  test("accepts in-order and out-of-order packets once, rejects duplicates and stale packets", () => {
    const win = new ReplayWindow(64);
    expect(win.accept(1)).toBe(true);
    expect(win.accept(1)).toBe(false);
    expect(win.accept(10)).toBe(true);
    expect(win.accept(5)).toBe(true);
    expect(win.accept(5)).toBe(false);
    // Advance past the 64-packet window: packet 1 is now stale and must be rejected.
    expect(win.accept(100)).toBe(true);
    expect(win.accept(1)).toBe(false);
    expect(win.accept(36)).toBe(false); // 100 - 36 === 64 (outside window)
    expect(win.accept(37)).toBe(true); // 100 - 37 === 63 (inside window)
    expect(win.accept(37)).toBe(false);
    // Large jump clears old bitmap cleanly.
    expect(win.accept(5000)).toBe(true);
    expect(win.accept(100)).toBe(false);
    expect(win.accept(4999)).toBe(true);
    expect(win.accept(4999)).toBe(false);
  });
});

describe("Pacer", () => {
  test("paces bursts cleanly using explicit monotonic timestamps", () => {
    const pacer = new Pacer(10_000, 0);
    expect(pacer.delay(8_000, 100_000, 0)).toBe(0);
    pacer.spend(8_000, 100_000, 0);
    expect(pacer.delay(8_000, 100_000, 0)).toBeGreaterThan(0);
    expect(pacer.delay(8_000, 100_000, 100)).toBe(0);
  });
});
