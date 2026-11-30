import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:app/data/hosts/offline_outbox.dart';
import 'package:app/data/transport/noise.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  group('Noise compressed framing (deflateRaw)', () {
    test(
      'roundtrips compressed JSON messages and compressed DataFrames',
      () async {
        final key = Uint8List.fromList(List<int>.generate(32, (i) => i + 1));
        final sendCipher = CipherState.resume(key, 0);
        final recvCipher = CipherState.resume(key, 0);
        final reader = MessageReader();

        final bigJson = utf8.encode(
          jsonEncode({
            'updates': [
              for (var i = 0; i < 200; i++)
                {'i': i, 'text': 'baya compressed frame payload ' * 8},
            ],
          }),
        );
        final frames = await sealMessage(sendCipher, bigJson);
        expect(frames.length, 1);
        expect(frames.single.length, lessThan(bigJson.length ~/ 4));

        Uint8List? decoded;
        for (final f in frames) {
          final out = await reader.read(recvCipher, f);
          if (out is Uint8List) decoded = out;
        }
        expect(decoded, equals(bigJson));

        final termBurst = Uint8List.fromList(
          utf8.encode('\x1b[32mPASS\x1b[0m test/example_test.dart\n' * 300),
        );
        final dataFrame = await sealData(sendCipher, 42, 2048, termBurst);
        expect(dataFrame.length, lessThan(termBurst.length ~/ 5));
        final outData = await reader.read(recvCipher, dataFrame);
        expect(outData, isA<DataFrame>());
        final df = outData! as DataFrame;
        expect(df.stream, 42);
        expect(df.offset, 2048);
        expect(df.bytes, equals(termBurst));
      },
    );
  });

  group('OfflineOutbox', () {
    test(
      'persists, deduplicates, and flushes FIFO across reconnects',
      () async {
        final dir = await Directory.systemTemp.createTemp('baya-outbox-test-');
        addTearDown(() => dir.delete(recursive: true));
        final file = File('${dir.path}/outbox.json');

        final outbox = OfflineOutbox(storageFile: file);
        await outbox.enqueue(
          const OutboxEntry(
            messageId: 'm1',
            hostKey: 'hostA',
            sessionId: 's1',
            text: 'first prompt',
            createdAtMs: 1000,
          ),
        );
        // Duplicate messageId is ignored.
        await outbox.enqueue(
          const OutboxEntry(
            messageId: 'm1',
            hostKey: 'hostA',
            sessionId: 's1',
            text: 'first prompt',
            createdAtMs: 1000,
          ),
        );
        await outbox.enqueue(
          const OutboxEntry(
            messageId: 'm2',
            hostKey: 'hostA',
            sessionId: 's1',
            text: 'second prompt',
            createdAtMs: 2000,
          ),
        );
        expect(outbox.countForHost('hostA'), 2);

        // Reload from disk to verify persistence.
        final reloaded = OfflineOutbox(storageFile: file);
        await reloaded.ensureLoaded();
        expect(reloaded.countForHost('hostA'), 2);

        // Simulate transient failure on second entry: first succeeds, second stays.
        final sent = <String>[];
        final count1 = await reloaded.flushHost('hostA', (entry) async {
          if (entry.messageId == 'm2') throw StateError('dropped');
          sent.add(entry.messageId);
        });
        expect(count1, 1);
        expect(sent, ['m1']);
        expect(reloaded.countForHost('hostA'), 1);

        // Next reconnect flushes remaining entry.
        final count2 = await reloaded.flushHost('hostA', (entry) async {
          sent.add(entry.messageId);
        });
        expect(count2, 1);
        expect(sent, ['m1', 'm2']);
        expect(reloaded.countForHost('hostA'), 0);
      },
    );
  });
}
