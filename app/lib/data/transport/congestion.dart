import 'dart:typed_data';

/// BBR-inspired Bandwidth-Delay Product (BDP) congestion controller for
/// BayaQUIC's bulk streams, matching the host's `congestion.ts`.
class CongestionWindow {
  CongestionWindow({this.maximum = 4 * 1024 * 1024, this.minimum = 96 * 1024})
    : _cwnd = 128 * 1024,
      _ssthresh = 512 * 1024 {
    _clock.start();
  }

  final int maximum;
  final int minimum;
  final Stopwatch _clock = Stopwatch();
  int _cwnd;
  int _ssthresh;
  double _minRttMs = double.infinity;
  int _minRttAt = 0;
  double _maxBwBps = 2 * 1024 * 1024;
  int _deliveredBytes = 0;
  int _windowStartAt = 0;
  final List<double> _bwSamples = <double>[];

  int get bytes => _cwnd;
  int get floor => minimum;

  /// Pacing rate (bytes/second) derived from estimated bottleneck bandwidth.
  int pacingRateBytesPerSec() {
    final gain = _cwnd < _ssthresh ? 2.0 : 1.25;
    return (_maxBwBps * gain).round().clamp(256 * 1024, 64 * 1024 * 1024);
  }

  /// An acknowledged payload of [bytes] with optional observed [rttMs].
  void onAck(int bytes, {int? rttMs, int? nowMs}) {
    if (bytes <= 0) return;
    final now = nowMs ?? _clock.elapsedMilliseconds;
    if (rttMs != null && rttMs > 0) {
      if (rttMs < _minRttMs || now - _minRttAt > 10000) {
        _minRttMs = rttMs.toDouble();
        _minRttAt = now;
      }
    }
    _deliveredBytes += bytes;
    final elapsedMs = now - _windowStartAt;
    if (elapsedMs >= 100) {
      final rate = (_deliveredBytes / elapsedMs) * 1000.0;
      _bwSamples.add(rate);
      if (_bwSamples.length > 10) _bwSamples.removeAt(0);
      var maxSample = rate;
      for (final s in _bwSamples) {
        if (s > maxSample) maxSample = s;
      }
      _maxBwBps = maxSample;
      _deliveredBytes = 0;
      _windowStartAt = now;
    }

    if (_minRttMs.isFinite) {
      final bdp = _maxBwBps * (_minRttMs / 1000.0);
      final bbrTarget = (bdp * 2.0).round().clamp(minimum, maximum);
      if (_cwnd < _ssthresh) {
        final grown = _cwnd + bytes;
        _cwnd = (grown > bbrTarget ? grown : bbrTarget).clamp(minimum, maximum);
      } else {
        const mss = 1168;
        final inc = (mss * bytes) ~/ (_cwnd < 1 ? 1 : _cwnd);
        final next = _cwnd + (inc < 64 ? 64 : inc);
        _cwnd = (next > bbrTarget ? next : bbrTarget).clamp(minimum, maximum);
      }
      return;
    }

    if (_cwnd < _ssthresh) {
      _cwnd = (_cwnd + bytes).clamp(minimum, maximum);
      return;
    }
    const mss = 1168;
    final increase = (mss * bytes) ~/ (_cwnd < 1 ? 1 : _cwnd);
    _cwnd = (_cwnd + (increase < 64 ? 64 : increase)).clamp(minimum, maximum);
  }

  /// Gentle BBRv2-style loss reduction (0.85x) to avoid WAN throughput collapse.
  void onLoss() {
    _ssthresh = (_cwnd * 85 ~/ 100).clamp(minimum, maximum);
    _cwnd = _ssthresh;
  }

  /// No acknowledgement came back at all: restart from the floor.
  void onTimeout() {
    _ssthresh = (_cwnd ~/ 2).clamp(minimum, maximum);
    _cwnd = minimum;
  }
}

/// RFC 8899 PLPMTUD path-MTU probe ladder (`1200 -> 1350 -> 1440` bytes).
class MtuProbe {
  static const List<int> _ladder = [1200, 1350, 1440];
  int _index = 0;
  int? _probingIndex;
  int _consecutiveLosses = 0;

  int get mtu => _ladder[_index];
  int get maxPayload => mtu - 32; // 16B header + 16B Poly1305 tag

  int? nextProbeMtu() {
    if (_index + 1 >= _ladder.length) return null;
    _probingIndex = _index + 1;
    return _ladder[_probingIndex!];
  }

  void onProbeAcked() {
    if (_probingIndex != null && _probingIndex! > _index) {
      _index = _probingIndex!;
    }
    _probingIndex = null;
    _consecutiveLosses = 0;
  }

  void onLoss() {
    _probingIndex = null;
    _consecutiveLosses++;
    if (_consecutiveLosses >= 3 && _index > 0) {
      _index = 0;
      _consecutiveLosses = 0;
    }
  }

  /// Resets discovered MTU back to the RFC 9000 safe floor after path migration.
  void reset() {
    _index = 0;
    _probingIndex = null;
    _consecutiveLosses = 0;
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
