import 'dart:io' show Platform;

import 'package:cryptography/cryptography.dart';
import 'package:cryptography/dart.dart';
import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:flutter/services.dart';

/// Function signature for invoking the Android native crypto method channel.
typedef NativeCryptoInvoker = Future<Uint8List?> Function(
  String method,
  Map<String, Object?> args,
);

/// Android BoringSSL/Conscrypt-accelerated [Cryptography] implementation.
///
/// Offloads large ChaCha20-Poly1305 AEAD operations (bulk terminal bursts,
/// file transfer chunks, snapshots) to Android's native `ChaCha20-Poly1305`
/// cipher via [MethodChannel], while keeping tiny packets in pure Dart to
/// avoid platform-channel overhead.
class BayaNativeCryptography extends DartCryptography {
  static const MethodChannel _channel = MethodChannel(
    'dev.wianger.baya/crypto',
  );

  final int nativeThreshold;
  final NativeCryptoInvoker? invoke;

  BayaNativeCryptography({
    this.nativeThreshold = NativeChacha20Poly1305.defaultNativeThreshold,
    this.invoke,
  });

  /// Installs [BayaNativeCryptography] as [Cryptography.instance] on Android.
  static void install() {
    if (kIsWeb) return;
    if (Platform.environment.containsKey('FLUTTER_TEST')) return;
    if (Platform.isAndroid) {
      Cryptography.instance = BayaNativeCryptography();
    }
  }

  @override
  Chacha20 chacha20Poly1305Aead() =>
      NativeChacha20Poly1305(nativeThreshold: nativeThreshold, invoke: invoke);
}

/// [Chacha20.poly1305Aead] backed by Android native BoringSSL/Conscrypt for
/// payloads at or above [nativeThreshold] bytes, with seamless fallback to
/// [DartChacha20.poly1305Aead].
class NativeChacha20Poly1305 extends DartChacha20 {
  static const int defaultNativeThreshold = 1024;
  static const int _tagLen = 16;

  final int nativeThreshold;
  final NativeCryptoInvoker _invoke;
  bool _channelBroken = false;

  NativeChacha20Poly1305({
    this.nativeThreshold = defaultNativeThreshold,
    NativeCryptoInvoker? invoke,
  }) : _invoke = invoke ?? _defaultInvoke,
       super.poly1305Aead();

  static Future<Uint8List?> _defaultInvoke(
    String method,
    Map<String, Object?> args,
  ) => BayaNativeCryptography._channel.invokeMethod<Uint8List>(method, args);

  static Uint8List _asBytes(List<int> data) =>
      data is Uint8List ? data : Uint8List.fromList(data);

  @override
  Future<SecretBox> encrypt(
    List<int> clearText, {
    required SecretKey secretKey,
    List<int>? nonce,
    List<int> aad = const <int>[],
    int keyStreamIndex = 0,
    int? chunkSize,
    Uint8List? possibleBuffer,
  }) async {
    if (_channelBroken ||
        keyStreamIndex != 0 ||
        clearText.length < nativeThreshold) {
      return super.encrypt(
        clearText,
        secretKey: secretKey,
        nonce: nonce,
        aad: aad,
        keyStreamIndex: keyStreamIndex,
        chunkSize: chunkSize,
        possibleBuffer: possibleBuffer,
      );
    }
    final resolvedNonce = nonce ?? newNonce();
    checkParameters(
      length: clearText.length,
      secretKey: secretKey,
      nonceLength: resolvedNonce.length,
      aadLength: aad.length,
      keyStreamIndex: keyStreamIndex,
    );
    final keyBytes = _asBytes((await secretKey.extract()).bytes);
    final nonceBytes = _asBytes(resolvedNonce);
    try {
      final combined = await _invoke('chacha20_encrypt', {
        'key': keyBytes,
        'nonce': nonceBytes,
        'plaintext': _asBytes(clearText),
        'aad': _asBytes(aad),
      });
      if (combined != null && combined.length == clearText.length + _tagLen) {
        final ctLen = combined.length - _tagLen;
        return SecretBox(
          Uint8List.sublistView(combined, 0, ctLen),
          nonce: nonceBytes,
          mac: Mac(Uint8List.sublistView(combined, ctLen)),
        );
      }
    } on MissingPluginException {
      _channelBroken = true;
    } on PlatformException {
      // Fall back to pure Dart on unexpected platform error.
    }
    return super.encrypt(
      clearText,
      secretKey: secretKey,
      nonce: nonceBytes,
      aad: aad,
      keyStreamIndex: keyStreamIndex,
      chunkSize: chunkSize,
      possibleBuffer: possibleBuffer,
    );
  }

  @override
  Future<List<int>> decrypt(
    SecretBox secretBox, {
    required SecretKey secretKey,
    List<int> aad = const <int>[],
    int keyStreamIndex = 0,
    int? chunkSize,
    Uint8List? possibleBuffer,
  }) async {
    if (_channelBroken ||
        keyStreamIndex != 0 ||
        secretBox.cipherText.length < nativeThreshold) {
      return super.decrypt(
        secretBox,
        secretKey: secretKey,
        aad: aad,
        keyStreamIndex: keyStreamIndex,
        chunkSize: chunkSize,
        possibleBuffer: possibleBuffer,
      );
    }
    checkParameters(
      length: secretBox.cipherText.length,
      secretKey: secretKey,
      nonceLength: secretBox.nonce.length,
      aadLength: aad.length,
      keyStreamIndex: keyStreamIndex,
    );
    final keyBytes = _asBytes((await secretKey.extract()).bytes);
    final nonceBytes = _asBytes(secretBox.nonce);
    final combined = Uint8List(secretBox.cipherText.length + _tagLen)
      ..setAll(0, secretBox.cipherText)
      ..setAll(secretBox.cipherText.length, secretBox.mac.bytes);
    try {
      final plain = await _invoke('chacha20_decrypt', {
        'key': keyBytes,
        'nonce': nonceBytes,
        'ciphertext': combined,
        'aad': _asBytes(aad),
      });
      if (plain == null) {
        throw SecretBoxAuthenticationError();
      }
      return plain;
    } on MissingPluginException {
      _channelBroken = true;
    } on PlatformException {
      // Fall back to pure Dart on unexpected platform error.
    }
    return super.decrypt(
      secretBox,
      secretKey: secretKey,
      aad: aad,
      keyStreamIndex: keyStreamIndex,
      chunkSize: chunkSize,
      possibleBuffer: possibleBuffer,
    );
  }
}
