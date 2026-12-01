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
        await TranscriptCache.close();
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

  test('FTS5 full-text search indexes and returns ranked snippets', () async {
    final directory = await Directory.systemTemp.createTemp(
      'baya-transcript-fts-',
    );
    const channel = MethodChannel('plugins.flutter.io/path_provider');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (_) async => directory.path);
    addTearDown(() async {
      await TranscriptCache.close();
      messenger.setMockMethodCallHandler(channel, null);
      await directory.delete(recursive: true);
    });

    final host = testPeer(seed: 7).remoteEpk;
    await TranscriptCache.save(
      host,
      'sess-quic',
      const CachedTranscript(
        epoch: 'e1',
        seq: 10,
        earliestIndex: 0,
        updates: [
          {
            'sessionUpdate': 'agent_message_chunk',
            'content': {
              'type': 'text',
              'text': 'Implemented BBR congestion control and zero-trust UDP relay.',
            },
          },
        ],
      ),
    );
    final hits = await TranscriptCache.search('congestion relay');
    expect(hits, hasLength(1));
    expect(hits.first.sessionId, 'sess-quic');
    expect(hits.first.snippet.toLowerCase(), contains('congestion'));
  });
}
