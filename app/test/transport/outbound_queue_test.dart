import 'dart:async';

import 'package:app/data/transport/outbound_queue.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('urgent preempts normal, which preempts bulk', () async {
    final queue = OutboundQueue(isClosed: () => false);
    final order = <String>[];
    queue.add(OutboundLane.bulk, () async => order.add('bulk'));
    queue.add(OutboundLane.normal, () async => order.add('normal'));
    queue.add(OutboundLane.urgent, () async => order.add('urgent'));
    await Future<void>.delayed(Duration.zero);
    expect(order, ['urgent', 'normal', 'bulk']);
  });

  test('a failed task does not stop the ones behind it', () async {
    final queue = OutboundQueue(isClosed: () => false);
    final ran = <String>[];
    queue.add(OutboundLane.normal, () async {
      throw StateError('seal failed');
    });
    queue.add(OutboundLane.normal, () async => ran.add('after'));
    await Future<void>.delayed(Duration.zero);
    expect(ran, ['after']);
  });

  test('fails receipts still queued when the socket goes away', () async {
    var closed = false;
    final queue = OutboundQueue(isClosed: () => closed);
    final gate = Completer<void>();
    final started = Completer<void>();
    final first = Completer<void>();
    final second = Completer<void>();
    var secondRan = false;
    queue.add(OutboundLane.bulk, () async {
      started.complete();
      await gate.future;
    }, receipt: first);
    queue.add(OutboundLane.bulk, () async {
      secondRan = true;
    }, receipt: second);
    await started.future;

    closed = true;
    queue.fail(const OutboundClosed());

    await expectLater(first.future, throwsA(isA<OutboundClosed>()));
    await expectLater(second.future, throwsA(isA<OutboundClosed>()));
    expect(secondRan, isFalse);
    gate.complete();
  });

  test('a piece added after close fails instead of waiting forever', () async {
    final queue = OutboundQueue(isClosed: () => true);
    final receipt = Completer<void>();
    queue.add(OutboundLane.bulk, () async {}, receipt: receipt);
    await expectLater(receipt.future, throwsA(isA<OutboundClosed>()));
  });
}
