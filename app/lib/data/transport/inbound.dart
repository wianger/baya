// What a computer sends and receives, encrypted/decrypted and JSON-coded off
// the UI isolate.
//
// ChaCha20-Poly1305 in Dart and JSON coding cost real time on a phone: a long
// conversation's history or a large file upload/download is megabytes of both.
// Dedicated receive (`baya-noise-rx`) and send (`baya-noise-tx`) worker
// isolates take over each direction of the Noise session once the handshake is
// done, keeping each direction's nonce counter strictly in order while
// allowing full-duplex file uploads and live terminal/chat streaming to run in
// parallel without head-of-line contention or UI jank.

import 'dart:async';
import 'dart:convert';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/noise.dart';

class InboundWorker {
  InboundWorker._(
    this._recvIsolate,
    this._recvResults,
    this._sendIsolate,
    this._sendResults,
  );

  final Isolate _recvIsolate;
  final ReceivePort _recvResults;
  final Isolate? _sendIsolate;
  final ReceivePort? _sendResults;

  SendPort? _recvCommands;
  SendPort? _sendCommands;
  final _waitingRecv = <Object>[];
  final _waitingSend = <Object>[];
  final _pendingSeals = <int, Completer<List<Uint8List>>>{};
  int _nextSealId = 0;
  bool _closed = false;

  /// Starts dedicated worker isolate(s) carrying on [cipher]'s receiving
  /// direction and, when [sendCipher] is provided, its sending direction in a
  /// separate full-duplex isolate.
  static Future<InboundWorker> start(
    CipherState cipher, {
    CipherState? sendCipher,
    required void Function(Json message) onMessage,
    required void Function(DataFrame frame) onData,
    required void Function(Object error) onError,
  }) async {
    final exported = await cipher.export();
    if (exported == null) throw StateError('The handshake is not done.');
    final (recvKey, recvNonce) = exported;
    (List<int>, int)? sendExported;
    if (sendCipher != null) {
      sendExported = await sendCipher.export();
      if (sendExported == null) throw StateError('The handshake is not done.');
    }

    final recvResults = ReceivePort();
    ReceivePort? sendResults;
    final recvFuture = Isolate.spawn(_recvMain, (
      recvResults.sendPort,
      recvKey,
      recvNonce,
    ), debugName: 'baya-noise-rx');

    Future<Isolate>? sendFuture;
    if (sendExported != null) {
      sendResults = ReceivePort();
      sendFuture = Isolate.spawn(_sendMain, (
        sendResults.sendPort,
        sendExported.$1,
        sendExported.$2,
      ), debugName: 'baya-noise-tx');
    }

    final Isolate recvIsolate;
    final Isolate? sendIsolate;
    try {
      recvIsolate = await recvFuture;
      sendIsolate = sendFuture != null ? await sendFuture : null;
    } catch (_) {
      recvResults.close();
      sendResults?.close();
      rethrow;
    }

    final worker = InboundWorker._(
      recvIsolate,
      recvResults,
      sendIsolate,
      sendResults,
    );

    recvResults.listen((Object? result) {
      if (worker._closed) return;
      switch (result) {
        case final SendPort port:
          worker._recvCommands = port;
          for (final command in worker._waitingRecv) {
            port.send(command);
          }
          worker._waitingRecv.clear();
        case final Map<String, dynamic> message:
          onMessage(message);
        case (
          final int stream,
          final int offset,
          final TransferableTypedData bytes,
        ):
          onData(DataFrame(stream, offset, bytes.materialize().asUint8List()));
        case final String error:
          worker.close();
          onError(NoiseException(error));
      }
    });

    sendResults?.listen((Object? result) {
      if (worker._closed) return;
      switch (result) {
        case final SendPort port:
          worker._sendCommands = port;
          for (final command in worker._waitingSend) {
            port.send(command);
          }
          worker._waitingSend.clear();
        case ('sealed', final int id, final List<Object?> frames):
          final completer = worker._pendingSeals.remove(id);
          if (completer != null && !completer.isCompleted) {
            completer.complete([
              for (final f in frames)
                (f as TransferableTypedData).materialize().asUint8List(),
            ]);
          }
        case ('seal_err', final int id, final String error):
          final completer = worker._pendingSeals.remove(id);
          if (completer != null && !completer.isCompleted) {
            completer.completeError(NoiseException(error));
          }
      }
    });

    return worker;
  }

  void _postRecv(Object command) {
    final port = _recvCommands;
    if (port == null) {
      _waitingRecv.add(command);
    } else {
      port.send(command);
    }
  }

  void _postSend(Object command) {
    final port = _sendCommands;
    if (port == null) {
      _waitingSend.add(command);
    } else {
      port.send(command);
    }
  }

  /// A frame off the socket.
  void add(List<int> frame) {
    if (_closed) return;
    final bytes = frame is Uint8List ? frame : Uint8List.fromList(frame);
    _postRecv(TransferableTypedData.fromList([bytes]));
  }

  /// Encodes and encrypts [message] on the outbound isolate, preserving nonce
  /// order.
  Future<List<Uint8List>> sealJson(Json message) {
    if (_closed) return Future.error(StateError('The socket closed.'));
    if (_sendIsolate == null) {
      return Future.error(StateError('Outbound cipher was not initialized.'));
    }
    final id = ++_nextSealId;
    final completer = Completer<List<Uint8List>>();
    _pendingSeals[id] = completer;
    _postSend(('seal_json', id, message));
    return completer.future;
  }

  /// Encrypts a file/terminal data frame on the outbound isolate, preserving
  /// nonce order.
  Future<Uint8List> sealFileData(
    int stream,
    int offset,
    List<int> bytes,
  ) async {
    if (_closed) throw StateError('The socket closed.');
    if (_sendIsolate == null) {
      throw StateError('Outbound cipher was not initialized.');
    }
    final id = ++_nextSealId;
    final completer = Completer<List<Uint8List>>();
    _pendingSeals[id] = completer;
    final raw = bytes is Uint8List ? bytes : Uint8List.fromList(bytes);
    _postSend((
      'seal_data',
      id,
      stream,
      offset,
      TransferableTypedData.fromList([raw]),
    ));
    final frames = await completer.future;
    return frames.single;
  }

  void close() {
    if (_closed) return;
    _closed = true;
    _waitingRecv.clear();
    _waitingSend.clear();
    for (final completer in _pendingSeals.values) {
      if (!completer.isCompleted) {
        completer.completeError(StateError('The socket closed.'));
      }
    }
    _pendingSeals.clear();
    _recvResults.close();
    _recvIsolate.kill(priority: Isolate.immediate);
    _sendResults?.close();
    _sendIsolate?.kill(priority: Isolate.immediate);
  }
}

void _recvMain((SendPort, List<int>, int) setup) {
  final (out, recvKey, recvNonce) = setup;
  final recvCipher = CipherState.resume(recvKey, recvNonce);
  final reader = MessageReader();
  final commands = ReceivePort();
  out.send(commands.sendPort);
  // Counters must stay in step: one frame at a time, in order.
  var recvChain = Future<void>.value();
  var recvFailed = false;
  commands.listen((Object? raw) {
    if (raw is! TransferableTypedData) return;
    final frame = raw.materialize().asUint8List();
    recvChain = recvChain.then((_) async {
      if (recvFailed) return;
      try {
        final message = await reader.read(recvCipher, frame);
        switch (message) {
          case null:
            return;
          case DataFrame(:final stream, :final offset, :final bytes):
            out.send((stream, offset, TransferableTypedData.fromList([bytes])));
          case final Uint8List bytes:
            final json = jsonDecode(utf8.decode(bytes));
            if (json is Map<String, dynamic>) out.send(json);
        }
      } catch (error) {
        recvFailed = true;
        out.send('$error');
        commands.close();
      }
    });
  });
}

void _sendMain((SendPort, List<int>, int) setup) {
  final (out, sendKey, sendNonce) = setup;
  final sendCipher = CipherState.resume(sendKey, sendNonce);
  final commands = ReceivePort();
  out.send(commands.sendPort);
  var sendChain = Future<void>.value();
  var sendFailed = false;
  commands.listen((Object? raw) {
    switch (raw) {
      case ('seal_json', final int id, final Map<String, dynamic> message):
        sendChain = sendChain.then((_) async {
          if (sendFailed) {
            out.send(('seal_err', id, 'Outbound cipher failed.'));
            return;
          }
          try {
            final plaintext = utf8.encode(jsonEncode(message));
            final frames = await sealMessage(sendCipher, plaintext);
            out.send((
              'sealed',
              id,
              [
                for (final f in frames) TransferableTypedData.fromList([f]),
              ],
            ));
          } catch (error) {
            sendFailed = true;
            out.send(('seal_err', id, '$error'));
          }
        });
      case (
        'seal_data',
        final int id,
        final int stream,
        final int offset,
        final TransferableTypedData payload,
      ):
        final bytes = payload.materialize().asUint8List();
        sendChain = sendChain.then((_) async {
          if (sendFailed) {
            out.send(('seal_err', id, 'Outbound cipher failed.'));
            return;
          }
          try {
            final frame = await sealData(sendCipher, stream, offset, bytes);
            out.send((
              'sealed',
              id,
              [
                TransferableTypedData.fromList([frame]),
              ],
            ));
          } catch (error) {
            sendFailed = true;
            out.send(('seal_err', id, '$error'));
          }
        });
    }
  });
}
