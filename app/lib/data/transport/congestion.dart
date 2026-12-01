import 'dart:typed_data';

/// A minimal AIMD congestion window for BayaQUIC's bulk streams.
///
/// Same policy as the host's `congestion.ts`: slow start, additive increase,
/// halve on a loss, restart from the floor after an acknowledgement timeout.
/// The fixed send window is the ceiling.
class CongestionWindow {
  CongestionWindow({this.maximum = 512 * 1024, this.minimum = 96 * 1024})
    : _cwnd = 128 * 1024,
      _ssthresh = 256 * 1024;

  final int maximum;
  final int minimum;
  int _cwnd;
  int _ssthresh;

  int get bytes => _cwnd;
  int get floor => minimum;

  /// An acknowledged payload of [bytes]: slow start, then additive increase.
  void onAck(int bytes) {
    if (bytes <= 0) return;
    if (_cwnd < _ssthresh) {
      _cwnd = (_cwnd + bytes).clamp(minimum, maximum);
      return;
    }
    const mss = 1168;
    final increase = (mss * bytes) ~/ (_cwnd < 1 ? 1 : _cwnd);
    _cwnd = (_cwnd + (increase < 64 ? 64 : increase)).clamp(minimum, maximum);
  }

  /// A packet is being retransmitted: halve, then grow linearly from there.
  void onLoss() {
    _ssthresh = (_cwnd ~/ 2).clamp(minimum, maximum);
    _cwnd = _ssthresh;
  }

  /// No acknowledgement came back at all: restart from the floor.
  void onTimeout() {
    _ssthresh = (_cwnd ~/ 2).clamp(minimum, maximum);
    _cwnd = minimum;
  }
}

/// A token bucket for pacing: bytes are released at a given rate (bytes/second)
/// with a small burst, so an upload does not leave as one UDP burst.
/// Uses a monotonic [Stopwatch] by default so wall-clock jumps never stall it.
class Pacer {
  Pacer({this.burst = 128 * 1024}) : _tokens = burst, _at = 0 {
    _clock.start();
  }

  final int burst;
  final Stopwatch _clock = Stopwatch();
  int _tokens;
  int _at;

  void _refill(int rate, int now) {
    final elapsed = now - _at;
    _at = now;
    if (elapsed <= 0) return;
    _tokens = (_tokens + (elapsed / 1000 * (rate < 1 ? 1 : rate)).round())
        .clamp(0, burst);
  }

  /// 0 when [bytes] may go now; otherwise the milliseconds to wait first.
  int delay(int bytes, int rate, [int? at]) {
    final now = at ?? _clock.elapsedMilliseconds;
    _refill(rate, now);
    if (_tokens >= bytes) return 0;
    return ((bytes - _tokens) / (rate < 1 ? 1 : rate) * 1000).ceil();
  }

  /// Takes [bytes] from the bucket after a zero [delay].
  void spend(int bytes, int rate, [int? at]) {
    _refill(rate, at ?? _clock.elapsedMilliseconds);
    _tokens = (_tokens - bytes).clamp(0, burst);
  }
}

/// RFC 6479 sliding-window anti-replay filter for authenticated QUIC packet
/// numbers. Fixed O(1) memory and O(1) checks: rejects duplicates inside the
/// window and rejects any packet older than `highest - windowSize`.
class ReplayWindow {
  ReplayWindow({this.windowSize = 2048})
    : assert(windowSize >= 64 && windowSize % 32 == 0),
      _ringWords = (windowSize >> 5) + 1,
      _words = Uint32List((windowSize >> 5) + 1);

  final int windowSize;
  final int _ringWords;
  final Uint32List _words;
  int _highest = -1;

  /// Returns true and records [packetNum] if unseen and within the window.
  bool accept(int packetNum) {
    if (packetNum < 0 || packetNum > 0xffffffff) return false;
    if (_highest < 0) {
      _highest = packetNum;
      final wordIdx = (packetNum >> 5) % _ringWords;
      _words[wordIdx] |= 1 << (packetNum & 31);
      return true;
    }
    if (packetNum > _highest) {
      final diff = packetNum - _highest;
      if (diff >= windowSize) {
        _words.fillRange(0, _words.length, 0);
      } else {
        final oldWord = _highest >> 5;
        final newWord = packetNum >> 5;
        for (var w = oldWord + 1; w <= newWord; w++) {
          _words[w % _ringWords] = 0;
        }
      }
      _highest = packetNum;
      final wordIdx = (packetNum >> 5) % _ringWords;
      _words[wordIdx] |= 1 << (packetNum & 31);
      return true;
    }
    final diff = _highest - packetNum;
    if (diff >= windowSize) return false;
    final wordIdx = (packetNum >> 5) % _ringWords;
    final bit = 1 << (packetNum & 31);
    if ((_words[wordIdx] & bit) != 0) return false;
    _words[wordIdx] |= bit;
    return true;
  }
}

/// Per-stream loss signal for fast retransmit: three ACKs beyond a hole
/// retransmit the missing sequence before its RTO would.
class LossTracker {
  final _next = <int, int>{};
  final _received = <int, Set<int>>{};
  final _highest = <int, int>{};
  final _retransmittedAt = <int, int>{};

  bool onAck(int streamId, int seq) {
    final next = _next[streamId] ?? 0;
    // Duplicate ACK for an already in-order sequence must never enter `_received`.
    if (seq < next) return false;
    final received = _received.putIfAbsent(streamId, () => <int>{});
    received.add(seq);
    var at = next;
    while (received.contains(at)) {
      received.remove(at);
      at++;
    }
    _next[streamId] = at;
    _highest[streamId] = (_highest[streamId] ?? -1) < seq
        ? seq
        : _highest[streamId]!;
    if (received.isEmpty) {
      _retransmittedAt.remove(streamId);
      return false;
    }
    if (received.length >= 3 && _retransmittedAt[streamId] != at) {
      _retransmittedAt[streamId] = at;
      return true;
    }
    return false;
  }

  int acked(int streamId) => _highest[streamId] ?? -1;
}
