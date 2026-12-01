// A three-lane outbound queue: urgent control/RPC, normal, then bulk file
// bytes. Besides ordering, it owns receipts: a caller handing over a bulk
// piece gets a Future that must settle even when the socket dies while the
// piece is still queued — otherwise an upload awaits a send that will never
// run.

import 'dart:async';

/// The connection ended before a queued send ran.
class OutboundClosed implements Exception {
  const OutboundClosed();

  @override
  String toString() => 'The connection closed before this was sent.';
}

/// Lanes, most important first. Bulk file data goes last.
abstract final class OutboundLane {
  static const int urgent = 0;
  static const int normal = 1;
  static const int bulk = 2;
}

class OutboundQueue {
  OutboundQueue({required bool Function() isClosed}) : _closedNow = isClosed;

  final bool Function() _closedNow;
  final List<List<Future<void> Function()>> _lanes =
      List<List<Future<void> Function()>>.generate(
        3,
        (_) => <Future<void> Function()>[],
      );
  final Set<Completer<void>> _pending = <Completer<void>>{};
  bool _draining = false;
  bool _failed = false;

  /// Adds [task] to [lane]; [receipt], when given, settles once the task ran,
  /// failed, or the queue was failed.
  void add(int lane, Future<void> Function() task, {Completer<void>? receipt}) {
    assert(lane >= 0 && lane < _lanes.length);
    if (_closedNow() || _failed) {
      if (receipt != null && !receipt.isCompleted) {
        receipt.completeError(const OutboundClosed());
      }
      return;
    }
    if (receipt != null) _pending.add(receipt);
    _lanes[lane].add(() async {
      try {
        await task();
        if (receipt != null && !receipt.isCompleted) receipt.complete();
      } catch (error, stack) {
        if (receipt != null && !receipt.isCompleted) {
          receipt.completeError(error, stack);
        }
        rethrow;
      } finally {
        _pending.remove(receipt);
      }
    });
    if (!_draining) {
      _draining = true;
      // Defer the first pick one microtask so everything queued in the same
      // turn (a keystroke behind a file piece) is ordered by lane, not by
      // the order the calls happened to run.
      scheduleMicrotask(() => unawaited(_drain()));
    }
  }

  Future<void> _drain() async {
    try {
      while (!_closedNow() && !_failed) {
        final next = _next();
        if (next == null) break;
        try {
          await next();
        } catch (_) {
          // The task already reported through its receipt (or `send` handled
          // its own failure); the queue keeps draining.
        }
      }
    } finally {
      _draining = false;
      if (_closedNow() && !_failed) {
        fail(const OutboundClosed());
      }
    }
  }

  Future<void> Function()? _next() {
    for (final lane in _lanes) {
      if (lane.isNotEmpty) return lane.removeAt(0);
    }
    return null;
  }

  /// Ends the queue: nothing queued runs, and every waiting receipt fails with
  /// [error] instead of waiting for a send that cannot happen.
  void fail(Object error) {
    if (_failed) return;
    _failed = true;
    for (final lane in _lanes) {
      lane.clear();
    }
    for (final receipt in _pending) {
      if (!receipt.isCompleted) receipt.completeError(error);
    }
    _pending.clear();
  }
}
