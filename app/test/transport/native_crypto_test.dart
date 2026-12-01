import 'package:app/data/transport/native_crypto.dart';
import 'package:cryptography/cryptography.dart';
import 'package:cryptography/dart.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  const dartCipher = DartChacha20.poly1305Aead();
  final key = SecretKeyData(List<int>.generate(32, (i) => i + 1));
  final nonce = List<int>.generate(12, (i) => 0x20 + i);
  final aad = Uint8List.fromList([1, 2, 3, 4]);

  test(
    'small payloads below threshold stay in Dart without invoking native',
    () async {
      var nativeCalls = 0;
      final cipher = NativeChacha20Poly1305(
        invoke: (method, args) async {
          nativeCalls++;
          return null;
        },
      );
      final plain = Uint8List.fromList(List<int>.filled(64, 0x42));
      final box = await cipher.encrypt(
        plain,
        secretKey: key,
        nonce: nonce,
        aad: aad,
      );
      final opened = await cipher.decrypt(box, secretKey: key, aad: aad);
      expect(opened, equals(plain));
      expect(nativeCalls, 0);
    },
  );

  test('payloads at or above threshold delegate to native channel', () async {
    final methods = <String>[];
    final cipher = NativeChacha20Poly1305(
      nativeThreshold: 64,
      invoke: (method, args) async {
        methods.add(method);
        final k = SecretKeyData(args['key']! as Uint8List);
        final n = args['nonce']! as Uint8List;
        final a = args['aad']! as Uint8List;
        if (method == 'chacha20_encrypt') {
          final box = await dartCipher.encrypt(
            args['plaintext']! as Uint8List,
            secretKey: k,
            nonce: n,
            aad: a,
          );
          return Uint8List.fromList([...box.cipherText, ...box.mac.bytes]);
        }
        if (method == 'chacha20_decrypt') {
          final combined = args['ciphertext']! as Uint8List;
          final ct = combined.sublist(0, combined.length - 16);
          final mac = Mac(combined.sublist(combined.length - 16));
          try {
            final pt = await dartCipher.decrypt(
              SecretBox(ct, nonce: n, mac: mac),
              secretKey: k,
              aad: a,
            );
            return Uint8List.fromList(pt);
          } on SecretBoxAuthenticationError {
            return null;
          }
        }
        return null;
      },
    );

    final plain = Uint8List.fromList(List<int>.generate(256, (i) => i & 0xff));
    final box = await cipher.encrypt(
      plain,
      secretKey: key,
      nonce: nonce,
      aad: aad,
    );
    final opened = await cipher.decrypt(box, secretKey: key, aad: aad);
    expect(opened, equals(plain));
    expect(methods, equals(['chacha20_encrypt', 'chacha20_decrypt']));

    // Tampered MAC must throw SecretBoxAuthenticationError.
    final badMac = Uint8List.fromList(box.mac.bytes)..[0] ^= 0x01;
    await expectLater(
      cipher.decrypt(
        SecretBox(box.cipherText, nonce: box.nonce, mac: Mac(badMac)),
        secretKey: key,
        aad: aad,
      ),
      throwsA(isA<SecretBoxAuthenticationError>()),
    );
  });

  test(
    'MissingPluginException transparently falls back to pure Dart',
    () async {
      var attempts = 0;
      final cipher = NativeChacha20Poly1305(
        nativeThreshold: 16,
        invoke: (method, args) async {
          attempts++;
          throw MissingPluginException('no channel in unit test');
        },
      );
      final plain = Uint8List.fromList(List<int>.filled(64, 0x7f));
      final box = await cipher.encrypt(
        plain,
        secretKey: key,
        nonce: nonce,
        aad: aad,
      );
      final opened = await cipher.decrypt(box, secretKey: key, aad: aad);
      expect(opened, equals(plain));
      // First call detected missing plugin and latched fallback.
      expect(attempts, 1);
    },
  );
}
