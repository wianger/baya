// What a computer sends and receives, encrypted/decrypted and JSON-coded off
// the UI isolate.
//
// ChaCha20-Poly1305 in Dart and JSON coding cost real time on a phone: a long
// conversation's history or a large file upload/download is megabytes of both.
// One worker isolate takes over both transport directions of the Noise session
// once the handshake is done, keeping each direction's nonce counter strictly
// in order while keeping the UI isolate free for 60/120fps rendering.

import 'dart:async';
import 'dart:convert';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/noise.dart';

class InboundWorker {
  InboundWorker._(this._isolate, this._results, this._hasSend);

  final Isolate _isolate;
  final ReceivePort _results;
  final bool _hasSend;
  SendPort? _commands;
  final _waiting = <Object>[];
  final _pendingSeals = <int, Completer<List<Uint8List>>>{};
  int _nextSealId = 0;
  bool _closed = false;

  /// Starts a worker that carries on [cipher]'s receiving direction and, when
  /// [sendCipher] is provided, its sending direction as well.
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
    final results = ReceivePort();
    final isolate = await Isolate.spawn(_main, (
      results.sendPort,
      recvKey,
      recvNonce,
      sendExported?.$1,
      sendExported?.$2,
    ), debugName: 'baya-noise');
    final worker = InboundWorker._(isolate, results, sendExported != null);
    results.listen((Object? result) {
      if (worker._closed) return;
      switch (result) {
        case final SendPort port:
          worker._commands = port;
          for (final command in worker._waiting) {
            port.send(command);
          }
          worker._waiting.clear();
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
    return worker;
  }

  void _post(Object command) {
    final port = _commands;
    if (port == null) {
      _waiting.add(command);
    } else {
      port.send(command);
    }
  }

  /// A frame off the socket.
  void add(List<int> frame) {
    if (_closed) return;
    final bytes = frame is Uint8List ? frame : Uint8List.fromList(frame);
    _post(TransferableTypedData.fromList([bytes]));
  }

  /// Encodes and encrypts [message] off the UI isolate, preserving nonce order.
  Future<List<Uint8List>> sealJson(Json message) {
    if (_closed) return Future.error(StateError('The socket closed.'));
    if (!_hasSend) {
      return Future.error(StateError('Outbound cipher was not initialized.'));
    }
    final id = ++_nextSealId;
    final completer = Completer<List<Uint8List>>();
    _pendingSeals[id] = completer;
    _post(('seal_json', id, message));
    return completer.future;
  }

  /// Encrypts a file/terminal data frame off the UI isolate, preserving nonce
  /// order.
  Future<Uint8List> sealFileData(
    int stream,
    int offset,
    List<int> bytes,
  ) async {
    if (_closed) throw StateError('The socket closed.');
    if (!_hasSend) {
      throw StateError('Outbound cipher was not initialized.');
    }
    final id = ++_nextSealId;
    final completer = Completer<List<Uint8List>>();
    _pendingSeals[id] = completer;
    final raw = bytes is Uint8List ? bytes : Uint8List.fromList(bytes);
    _post((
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
    _waiting.clear();
    for (final completer in _pendingSeals.values) {
      if (!completer.isCompleted) {
        completer.completeError(StateError('The socket closed.'));
      }
    }
    _pendingSeals.clear();
    _results.close();
    _isolate.kill(priority: Isolate.immediate);
  }
}

void _main((SendPort, List<int>, int, List<int>?, int?) setup) {
  final (out, recvKey, recvNonce, sendKey, sendNonce) = setup;
  final recvCipher = CipherState.resume(recvKey, recvNonce);
  final sendCipher = sendKey != null && sendNonce != null
      ? CipherState.resume(sendKey, sendNonce)
      : null;
  final reader = MessageReader();
  final commands = ReceivePort();
  out.send(commands.sendPort);
  // Counters must stay in step per direction: one frame at a time, in order.
  var recvChain = Future<void>.value();
  var sendChain = Future<void>.value();
  var recvFailed = false;
  var sendFailed = false;
  commands.listen((Object? raw) {
    if (raw is TransferableTypedData) {
      final frame = raw.materialize().asUint8List();
      recvChain = recvChain.then((_) async {
        if (recvFailed) return;
        try {
          final message = await reader.read(recvCipher, frame);
          switch (message) {
            case null:
              return;
            case DataFrame(:final stream, :final offset, :final bytes):
              out.send((
                stream,
                offset,
                TransferableTypedData.fromList([bytes]),
              ));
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
      return;
    }
    if (sendCipher == null) return;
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
