import 'dart:async';
import 'dart:typed_data';

import 'package:app/acp/acp.dart';
import 'package:app/data/transport/noise.dart';
import 'package:app/data/transport/quic_socket.dart';
import 'package:app/data/voice/speech_service.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/domain/transcript.dart';
import 'package:app/ui/chat/voice/states/voice_input_state.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter_test/flutter_test.dart';

class _StreamingSpeechService implements SpeechService {
  final _levels = StreamController<double>.broadcast();
  final _partials = StreamController<String>.broadcast();
  String finalText = '';

  void emitPartial(String text) => _partials.add(text);

  @override
  Future<SpeechAvailability> init({String? preferredLocaleId}) async =>
      const SpeechReady('en_US');

  @override
  Stream<double> get soundLevel => _levels.stream;

  @override
  Stream<String> get partialTranscript => _partials.stream;

  @override
  Future<void> start({
    required String localeId,
    required Duration maxDuration,
  }) async {}

  @override
  Future<String> stop() async => finalText;

  @override
  Future<void> cancel() async {}

  @override
  void dispose() {
    unawaited(_levels.close());
    unawaited(_partials.close());
  }
}

void main() {
  group('P4 App features', () {
    test('Transcript deduplicates cumulative snapshots, merges interleaved messageIds, and clears merged queued prompts', () {
      final t = Transcript();

      // Interleaved Agy thought + reply + repeated cumulative snapshots
      t.apply(
        const MessageChunk(
          ChunkRole.thought,
          TextContent('Thinking step 1'),
          'agy-1:thought',
        ),
      );
      t.apply(
        const MessageChunk(
          ChunkRole.agent,
          TextContent('Working on it'),
          'agy-1',
        ),
      );
      // Cumulative snapshot arrives for the earlier thought (not last row!)
      t.apply(
        const MessageChunk(
          ChunkRole.thought,
          TextContent('Thinking step 1 + step 2'),
          'agy-1:thought',
        ),
      );
      // Exact duplicate replay for reply
      t.apply(
        const MessageChunk(
          ChunkRole.agent,
          TextContent('Working on it'),
          'agy-1',
        ),
      );
      // True incremental delta for reply
      t.apply(
        const MessageChunk(ChunkRole.agent, TextContent(' — done!'), 'agy-1'),
      );

      expect(t.messages.length, 2);
      expect((t.messages[0] as ThinkingMsg).text, 'Thinking step 1 + step 2');
      expect((t.messages[1] as AssistantMsg).text, 'Working on it — done!');

      // Pending queued prompts merged into a single combined user turn clear immediately
      t.addPending(
        const UserMsg(
          id: 'q1',
          text: 'first follow-up',
          status: UserMsgStatus.pending,
        ),
      );
      t.addPending(
        const UserMsg(
          id: 'q2',
          text: 'second follow-up',
          status: UserMsgStatus.pending,
        ),
      );
      t.apply(
        const MessageChunk(
          ChunkRole.user,
          TextContent('first follow-up\nsecond follow-up'),
          'agy-2',
        ),
      );
      expect(
        t.messages.whereType<UserMsg>().where(
          (m) => m.status == UserMsgStatus.pending,
        ),
        isEmpty,
      );
    });

    test('VoiceInputViewModel streams live partial transcripts into VoiceRecording', () async {
      final speech = _StreamingSpeechService()..finalText = 'deploy to prod';
      final vm = VoiceInputViewModel(
        speech,
        tickInterval: const Duration(seconds: 5),
      );
      addTearDown(() {
        vm.dispose();
        speech.dispose();
      });

      await vm.startRecording();
      expect(vm.state, isA<VoiceRecording>());
      expect((vm.state as VoiceRecording).partial, '');

      speech.emitPartial('deploy');
      await Future<void>.delayed(Duration.zero);
      expect((vm.state as VoiceRecording).partial, 'deploy');

      speech.emitPartial('deploy to prod');
      await Future<void>.delayed(Duration.zero);
      expect((vm.state as VoiceRecording).partial, 'deploy to prod');

      final result = await vm.stopAndTranscribe();
      expect(result, 'deploy to prod');
      expect(vm.state, const VoiceIdle());
    });

    test('BayaQUIC packet seal/open authenticates header AAD and rejects tampering', () async {
      final key = SecretKey(
        Uint8List.fromList(List.generate(32, (i) => i + 1)),
      );
      final header = buildQuicHeader(
        type: 0x03,
        connId: 0x11223344,
        packetNum: 42,
        streamId: 100,
        streamSeq: 7,
        flags: 0x01,
      );
      final payload = Uint8List.fromList('hello quic stream'.codeUnits);

      final sealed = await sealQuicPacket(key, header, payload);
      final opened = await openQuicPacket(key, sealed);
      expect(opened.header, header);
      expect(opened.plaintext, payload);

      // Tamper with streamId byte in header AAD -> must fail Poly1305 tag check
      final tampered = Uint8List.fromList(sealed);
      tampered[10] ^= 0xff;
      await expectLater(
        () => openQuicPacket(key, tampered),
        throwsA(isA<NoiseException>()),
      );
    });
  });
}
