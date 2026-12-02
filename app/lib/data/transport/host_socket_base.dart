// The transport contract both BayaQUIC and the WebSocket implementation
// satisfy. It lives apart from either implementation so the two can import
// it without importing each other: the cycle made the analyzer mis-resolve
// QuicHostSocket as a HostSocket.

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/noise.dart';
import 'package:cryptography/cryptography.dart';

/// The prologue both sides bind into the handshake.
final Uint8List noisePrologue = ascii.encode('baya/1');

/// Standard or URL-safe base64, padded or not.
Uint8List decodeKey(String value) {
  final padded = value + '=' * ((4 - value.length % 4) % 4);
  try {
    return base64.decode(padded);
  } on FormatException {
    return base64Url.decode(padded);
  }
}

class SocketClosed {
  final int? code;
  final String? reason;
  const SocketClosed(this.code, this.reason);
}

/// An encrypted, authenticated JSON message pipe to one computer.
abstract class HostSocket {
  Stream<Json> get messages;
  void send(Json message);

  /// File bytes the computer streams (downloads).
  Stream<DataFrame> get data;

  /// File bytes for the computer (uploads); completes once handed to the
  /// socket.
  Future<void> sendData(int stream, int offset, List<int> bytes);

  /// Completes when the socket closes, with the host's code and reason.
  Future<SocketClosed> get closed;

  /// True when the transport negotiated hybrid X25519 + ML-KEM-768 keys.
  bool get postQuantum => false;

  /// True when the transport negotiated per-frame raw deflate compression.
  bool get compressed => false;

  /// True when the transport runs over multi-stream BayaQUIC UDP.
  bool get isQuic => false;

  /// True when the connection resumed in 0-RTT via a single-use session ticket.
  bool get isZeroRtt => false;

  /// True when UDP packets are forwarded through a zero-trust stateless relay.
  bool get isRelayed => false;

  /// The endpoint URL currently carrying this connection, if known.
  String? get activeEndpoint => null;

  /// Attempts in-place transport path migration (e.g. QUIC UDP rebind across
  /// Wi-Fi <-> 5G while preserving `connId`, cipher keys, and active streams).
  /// Returns `true` if the existing connection migrated seamlessly.
  Future<bool> migratePath() async => false;

  Future<void> close();
}

typedef HostSocketFactory = Future<HostSocket> Function({
  required String endpoint,
  required String hostKey,
  required SimpleKeyPair identity,
});
