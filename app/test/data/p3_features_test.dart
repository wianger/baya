import 'dart:convert';
import 'dart:typed_data';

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

}
