import 'package:app/data/transport/congestion.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('grows in slow start, halves on loss, restarts on timeout', () {
    final cwnd = CongestionWindow();
    expect(cwnd.bytes, 128 * 1024);
    cwnd.onAck(64 * 1024);
    expect(cwnd.bytes, greaterThan(128 * 1024));
    final beforeLoss = cwnd.bytes;
    cwnd.onLoss();
    expect(cwnd.bytes, beforeLoss ~/ 2);
    expect(cwnd.bytes, greaterThanOrEqualTo(cwnd.floor));
    cwnd.onTimeout();
    expect(cwnd.bytes, cwnd.floor);
    expect(cwnd.bytes, greaterThan(64 * 1024));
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
}
