// The phone's end of one computer's WebSocket.
//
//   1. Connect to the host's `…/direct` address (through `tailscale serve`).
//   2. Noise IK handshake (see noise.dart): the phone knows the computer's key
//      from the pairing code, sends its own Ed25519 identity in the first
//      payload, and both sides end up with fresh transport keys.
//   3. Every frame after that is a Noise transport message carrying (a piece
//      of) one JSON-RPC message.

import 'dart:async';
import 'dart:convert';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/inbound.dart';
import 'package:app/data/transport/ml_kem_768.dart';
import 'package:app/data/transport/noise.dart';
import 'package:app/data/transport/quic_socket.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';
import 'package:web_socket_channel/io.dart';
import 'package:web_socket_channel/web_socket_channel.dart';

/// Close codes the host uses.
abstract final class HostClose {
  static const noise = 4002;
  static const unpaired = 4003;
}

/// The prologue both sides bind into the handshake.
final Uint8List noisePrologue = ascii.encode('baya/1');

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

  /// The endpoint URL currently carrying this connection, if known.
  String? get activeEndpoint => null;

  Future<void> close();
}

typedef HostSocketFactory = Future<HostSocket> Function({
  required String endpoint,
  required String hostKey,
  required SimpleKeyPair identity,
});

/// Methods that preempt queued bulk uploads / large payloads.
const _urgentMethods = <String>{
  '_baya/terminal_input',
  '_baya/terminal_resize',
  '_baya/ping',
  'session/cancel',
  '_baya/answer',
};

class WsHostSocket implements HostSocket {
  WsHostSocket._(this._ws, this._session, this._endpoint);

  final WebSocketChannel _ws;
  final NoiseSession _session;
  final String _endpoint;

  @override
  bool get postQuantum => _session.postQuantum;

  @override
  bool get compressed => true;

  @override
  bool get isQuic => false;

  @override
  String get activeEndpoint => _endpoint;

  /// Decrypts and parses what arrives, off the UI isolate.
  late final InboundWorker _inbound;
  final _messages = StreamController<Json>.broadcast();
  final _data = StreamController<DataFrame>.broadcast();
  final _closed = Completer<SocketClosed>();
  // 3-tier priority queues drained strictly one-by-one before encryption so
  // interactive keystrokes preempt bulk uploads while keeping Noise nonces
  // strictly monotonic.
  final _urgentQueue = <Future<void> Function()>[];
  final _normalQueue = <Future<void> Function()>[];
  final _bulkQueue = <Future<void> Function()>[];
  bool _draining = false;

  static Future<HostSocket> connect({
    required String endpoint,
    required String hostKey,
    required SimpleKeyPair identity,
  }) async {
    if (endpoint.startsWith('quic://')) {
      return QuicHostSocket.connect(
        endpoint: endpoint,
        hostKey: hostKey,
        identity: identity,
      );
    }
    final ws = IOWebSocketChannel.connect(
      _webSocketUri(endpoint),
      pingInterval: const Duration(seconds: 20),
    );
    final reply = Completer<List<int>>();
    // When the connection fails before the handshake, `ws.ready` reports it
    // and [reply] is never awaited: keep its copy of the error from being
    // reported as unhandled (it surfaced as a crash).
    reply.future.ignore();
    WsHostSocket? socket;
    SocketClosed? closedEarly;
    final pending = <List<int>>[];
    ws.stream.listen(
      (raw) {
        if (raw is! List<int>) return;
        if (!reply.isCompleted) {
          reply.complete(raw);
        } else if (socket == null) {
          pending.add(raw);
        } else {
          socket._receive(raw);
        }
      },
      onError: (Object error) {
        if (!reply.isCompleted) reply.completeError(error);
      },
      onDone: () {
        if (!reply.isCompleted) {
          reply.completeError(
            const RpcClosed('The computer closed the connection.'),
          );
        }
        final closed = SocketClosed(ws.closeCode, ws.closeReason);
        if (socket != null) {
          socket._finish(closed);
        } else {
          closedEarly = closed;
        }
      },
    );

    try {
      await ws.ready;
      final edPublic = (await identity.extractPublicKey()).bytes;
      final pqKeys = mlKem768KeyGen();
      final initiator = await NoiseInitiator.create(
        prologue: noisePrologue,
        staticKey: await x25519KeyPair(
          await x25519FromEd25519Seed(await identity.extractPrivateKeyBytes()),
        ),
        remoteStatic: x25519PublicFromEd25519(decodeKey(hostKey)),
      );
      ws.sink.add(
        await initiator.writeMessage(
          utf8.encode(
            jsonEncode({
              'ed25519': base64.encode(edPublic),
              'pqEk': base64.encode(pqKeys.encapsulationKey),
              'compress': 'deflate',
            }),
          ),
        ),
      );
      final (_, session) = await initiator.readMessage(
        await reply.future,
        decapsulatePq: (replyPayload) {
          final parsed = jsonDecode(utf8.decode(replyPayload));
          if (parsed is Map && parsed['pqCt'] is String) {
            final ct = base64.decode(parsed['pqCt'] as String);
            if (ct.length == mlKem768CiphertextLength) {
              return mlKem768Decapsulate(
                pqKeys.decapsulationKey,
                Uint8List.fromList(ct),
              );
            }
          }
          return null;
        },
      );
      final ready = WsHostSocket._(ws, session, endpoint);
      await ready._startInbound();
      socket = ready;
      for (final frame in pending) {
        ready._receive(frame);
      }
      if (closedEarly != null) ready._finish(closedEarly!);
      return ready;
    } catch (_) {
      await ws.sink.close();
      rethrow;
    }
  }

  @override
  Stream<Json> get messages => _messages.stream;

  @override
  Future<SocketClosed> get closed => _closed.future;

  void _enqueueOutbound(int priority, Future<void> Function() task) {
    if (_closed.isCompleted) return;
    if (priority == 0) {
      _urgentQueue.add(task);
    } else if (priority == 1) {
      _normalQueue.add(task);
    } else {
      _bulkQueue.add(task);
    }
    if (!_draining) {
      _draining = true;
      unawaited(_drainOutbound());
    }
  }

  Future<void> _drainOutbound() async {
    try {
      while (!_closed.isCompleted) {
        final next = _urgentQueue.isNotEmpty
            ? _urgentQueue.removeAt(0)
            : _normalQueue.isNotEmpty
            ? _normalQueue.removeAt(0)
            : _bulkQueue.isNotEmpty
            ? _bulkQueue.removeAt(0)
            : null;
        if (next == null) break;
        await next();
      }
    } finally {
      _draining = false;
    }
  }

  @override
  void send(Json message) {
    final method = message['method'];
    final priority = method is String && _urgentMethods.contains(method)
        ? 0
        : 1;
    _enqueueOutbound(priority, () async {
      try {
        final frames = await _inbound.sealJson(message);
        for (final frame in frames) {
          if (_closed.isCompleted) return;
          _ws.sink.add(frame);
        }
      } catch (error) {
        debugPrint('[host] send failed: $error');
        unawaited(close());
      }
    });
  }

  @override
  Stream<DataFrame> get data => _data.stream;

  @override
  Future<void> sendData(int stream, int offset, List<int> bytes) {
    final completer = Completer<void>();
    _enqueueOutbound(2, () async {
      try {
        if (_closed.isCompleted) {
          completer.completeError(StateError('The socket closed.'));
          return;
        }
        final frame = await _inbound.sealFileData(stream, offset, bytes);
        if (_closed.isCompleted) {
          completer.completeError(StateError('The socket closed.'));
          return;
        }
        _ws.sink.add(frame);
        completer.complete();
      } catch (error, st) {
        if (!completer.isCompleted) completer.completeError(error, st);
      }
    });
    return completer.future;
  }

  Future<void> _startInbound() async {
    _inbound = await InboundWorker.start(
      _session.receive,
      sendCipher: _session.send,
      compress: true,
      onMessage: (message) {
        if (!_messages.isClosed) _messages.add(message);
      },
      onData: (frame) {
        if (!_data.isClosed) _data.add(frame);
      },
      onError: (error) async {
        // Counters are out of step after a bad frame: end the connection.
        debugPrint('[host] frame rejected: $error');
        await close();
      },
    );
  }

  void _receive(List<int> frame) => _inbound.add(frame);

  void _finish(SocketClosed closed) {
    _urgentQueue.clear();
    _normalQueue.clear();
    _bulkQueue.clear();
    _inbound.close();
    if (!_closed.isCompleted) _closed.complete(closed);
    unawaited(_messages.close());
    unawaited(_data.close());
  }

  @override
  Future<void> close() async {
    await _ws.sink.close();
    _finish(const SocketClosed(null, null));
  }
}

/// Standard or URL-safe base64, padded or not.
Uint8List decodeKey(String value) {
  final padded = value + '=' * ((4 - value.length % 4) % 4);
  try {
    return base64.decode(padded);
  } on FormatException {
    return base64Url.decode(padded);
  }
}

/// `https://…` → `wss://…`: endpoints are stored as the pairing code named them.
Uri _webSocketUri(String endpoint) {
  final uri = Uri.parse(endpoint);
  return uri.replace(
    scheme: uri.scheme == 'http' || uri.scheme == 'ws' ? 'ws' : 'wss',
  );
}
