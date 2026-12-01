import 'dart:io';

import 'package:app/data/hosts/transcript_cache.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import '../../support/acp_harness.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'forgetting a host deletes its existing and in-flight cache files',
    () async {
      final directory = await Directory.systemTemp.createTemp(
        'baya-transcript-test-',
      );
      const channel = MethodChannel('plugins.flutter.io/path_provider');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(channel, (_) async => directory.path);
      addTearDown(() async {
        messenger.setMockMethodCallHandler(channel, null);
        await directory.delete(recursive: true);
      });

      final removed = testPeer(seed: 1).remoteEpk;
      final kept = testPeer(seed: 2).remoteEpk;
      const longId = '93b5d1aa-721f-44bc-9b90-85348450c23e';
      const snapshot = CachedTranscript(
        epoch: null,
        seq: 0,
        earliestIndex: 0,
        updates: [
          {'test': true},
        ],
      );
      await TranscriptCache.save(removed, longId, snapshot);
      await TranscriptCache.save(kept, longId, snapshot);
      expect(await TranscriptCache.load(removed, longId), isNotNull);
      final lastWrite = TranscriptCache.save(removed, 'other', snapshot);
      await TranscriptCache.clearHost(removed);
      await lastWrite;
      expect(await TranscriptCache.load(removed, longId), isNull);
      expect(await TranscriptCache.load(removed, 'other'), isNull);
      expect(await TranscriptCache.load(kept, longId), isNotNull);
    },
  );
}
