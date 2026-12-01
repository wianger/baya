import 'package:app/data/transport/congestion.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'grows in slow start, backs off smoothly on loss, restarts on timeout',
    () {
      final cwnd = CongestionWindow();
      expect(cwnd.bytes, 128 * 1024);
      cwnd.onAck(64 * 1024, rttMs: 40, nowMs: 100);
      expect(cwnd.bytes, greaterThan(128 * 1024));
      expect(cwnd.pacingRateBytesPerSec(), greaterThanOrEqualTo(256 * 1024));
      final beforeLoss = cwnd.bytes;
      cwnd.onLoss();
      expect(
        cwnd.bytes,
        (beforeLoss * 85 ~/ 100).clamp(cwnd.floor, cwnd.maximum),
      );
      expect(cwnd.bytes, greaterThanOrEqualTo(cwnd.floor));
      cwnd.onTimeout();
      expect(cwnd.bytes, cwnd.floor);
      expect(cwnd.bytes, greaterThan(64 * 1024));
    },
  );

  test('PLPMTUD probe ladder steps up on ACK and falls back on loss', () {
    final probe = MtuProbe();
    expect(probe.mtu, 1200);
    expect(probe.nextProbeMtu(), 1350);
    probe.onProbeAcked();
    expect(probe.mtu, 1350);
    expect(probe.nextProbeMtu(), 1440);
    probe.onProbeAcked();
    expect(probe.mtu, 1440);
    probe.onLoss();
    probe.onLoss();
    probe.onLoss();
    expect(probe.mtu, 1200);
  });

  test('never exceeds the ceiling', () {
    final cwnd = CongestionWindow(maximum: 128 * 1024);
    for (var i = 0; i < 100; i++) {
      cwnd.onAck(64 * 1024);
    }
    expect(cwnd.bytes, 128 * 1024);
  });

  test('a hole followed by three ACKs asks for a fast retransmit', () {
    final loss = LossTracker();
    expect(loss.onAck(1, 0), isFalse);
    expect(loss.onAck(1, 1), isFalse);
    // Duplicate ACKs for already in-order sequences must never poison LossTracker.
    expect(loss.onAck(1, 0), isFalse);
    expect(loss.onAck(1, 0), isFalse);
    expect(loss.onAck(1, 1), isFalse);
    expect(loss.onAck(1, 1), isFalse);
    expect(loss.onAck(1, 3), isFalse);
    expect(loss.onAck(1, 4), isFalse);
    expect(loss.onAck(1, 5), isTrue);
    expect(loss.acked(1), 5);
    // Second hole at seq 6 after seq 2 recovers.
    expect(loss.onAck(1, 7), isFalse);
    expect(loss.onAck(1, 8), isFalse);
    expect(loss.onAck(1, 9), isFalse);
    expect(loss.onAck(1, 2), isTrue);
    expect(loss.onAck(1, 6), isFalse);
  });

  test('the pacer lets a burst through, then waits for tokens', () {
    final pacer = Pacer(burst: 10_000);
    expect(pacer.delay(8_000, 100_000, 0), 0);
    pacer.spend(8_000, 100_000, 0);
    expect(pacer.delay(8_000, 100_000, 0), greaterThan(0));
    expect(pacer.delay(8_000, 100_000, 100), 0);
  });

  test(
    'replay window rejects duplicates and packets older than the window',
    () {
      final win = ReplayWindow(windowSize: 64);
      expect(win.accept(1), isTrue);
      expect(win.accept(1), isFalse);
      expect(win.accept(10), isTrue);
      expect(win.accept(5), isTrue);
      expect(win.accept(5), isFalse);
      expect(win.accept(100), isTrue);
      expect(win.accept(1), isFalse);
      expect(win.accept(36), isFalse); // 100 - 36 == 64 (outside window)
      expect(win.accept(37), isTrue); // 100 - 37 == 63 (inside window)
      expect(win.accept(37), isFalse);
      expect(win.accept(5000), isTrue);
      expect(win.accept(100), isFalse);
      expect(win.accept(4999), isTrue);
      expect(win.accept(4999), isFalse);
    },
  );
}
