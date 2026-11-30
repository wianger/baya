import 'dart:async';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/inbound.dart';
import 'package:app/data/transport/noise.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'full-duplex Noise worker isolates seal and decrypt concurrently',
    () async {
      final keyA = List<int>.generate(32, (i) => i + 1);
      final keyB = List<int>.generate(32, (i) => 200 - i);

      final aliceMessages = <Json>[];
      final aliceData = <DataFrame>[];
      final aliceDone = Completer<void>();

      final bobMessages = <Json>[];
      final bobData = <DataFrame>[];
      final bobDone = Completer<void>();

      // Alice sends with keyA / receives with keyB; Bob is the mirror image.
      final alice = await InboundWorker.start(
        CipherState.resume(keyB, 0),
        sendCipher: CipherState.resume(keyA, 0),
        onMessage: (m) {
          aliceMessages.add(m);
          if (aliceMessages.length == 2 && aliceData.length == 1) {
            aliceDone.complete();
          }
        },
        onData: (f) {
          aliceData.add(f);
          if (aliceMessages.length == 2 && aliceData.length == 1) {
            aliceDone.complete();
          }
        },
        onError: (e) => fail('Alice unexpected error: $e'),
      );

      final bob = await InboundWorker.start(
        CipherState.resume(keyA, 0),
        sendCipher: CipherState.resume(keyB, 0),
        onMessage: (m) {
          bobMessages.add(m);
          if (bobMessages.length == 2 && bobData.length == 1) {
            bobDone.complete();
          }
        },
        onData: (f) {
          bobData.add(f);
          if (bobMessages.length == 2 && bobData.length == 1) {
            bobDone.complete();
          }
        },
        onError: (e) => fail('Bob unexpected error: $e'),
      );

      addTearDown(() {
        alice.close();
        bob.close();
      });

      // Seal JSON + binary payloads concurrently in both directions.
      final uploadBytes = Uint8List.fromList(
        List<int>.generate(4096, (i) => i & 0xff),
      );
      final downloadBytes = Uint8List.fromList(
        List<int>.generate(2048, (i) => (i * 7) & 0xff),
      );

      final results = await Future.wait([
        alice.sealJson({'jsonrpc': '2.0', 'method': 'ping', 'id': 1}),
        alice.sealFileData(7, 1024, uploadBytes),
        alice.sealJson({
          'jsonrpc': '2.0',
          'method': 'large',
          'blob': 'x' * 70000,
        }),
        bob.sealJson({'jsonrpc': '2.0', 'result': 'pong', 'id': 1}),
        bob.sealFileData(9, 2048, downloadBytes),
        bob.sealJson({'jsonrpc': '2.0', 'method': 'stream', 'chunk': 'hello'}),
      ]);

      for (final frame in results[0] as List<Uint8List>) {
        bob.add(frame);
      }
      bob.add(results[1] as Uint8List);
      for (final frame in results[2] as List<Uint8List>) {
        bob.add(frame);
      }

      for (final frame in results[3] as List<Uint8List>) {
        alice.add(frame);
      }
      alice.add(results[4] as Uint8List);
      for (final frame in results[5] as List<Uint8List>) {
        alice.add(frame);
      }

      await Future.wait([
        aliceDone.future.timeout(const Duration(seconds: 5)),
        bobDone.future.timeout(const Duration(seconds: 5)),
      ]);

      expect(bobMessages[0], {'jsonrpc': '2.0', 'method': 'ping', 'id': 1});
      expect(bobMessages[1]['blob'], 'x' * 70000);
      expect(bobData.single.stream, 7);
      expect(bobData.single.offset, 1024);
      expect(bobData.single.bytes, uploadBytes);

      expect(aliceMessages[0], {'jsonrpc': '2.0', 'result': 'pong', 'id': 1});
      expect(aliceMessages[1], {
        'jsonrpc': '2.0',
        'method': 'stream',
        'chunk': 'hello',
      });
      expect(aliceData.single.stream, 9);
      expect(aliceData.single.offset, 2048);
      expect(aliceData.single.bytes, downloadBytes);
    },
  );

  test('close rejects outbound seals cleanly', () async {
    final key = List<int>.filled(32, 42);
    final worker = await InboundWorker.start(
      CipherState.resume(key, 0),
      sendCipher: CipherState.resume(key, 0),
      onMessage: (_) {},
      onData: (_) {},
      onError: (_) {},
    );
    worker.close();
    await expectLater(worker.sealJson({'a': 1}), throwsStateError);
    await expectLater(
      worker.sealFileData(1, 0, Uint8List(4)),
      throwsStateError,
    );
  });
}
