// BayaQUIC v2: Encrypted multi-stream UDP transport over Noise_IKpq + 0-RTT tickets.
//
// Mirror of host/src/transport/quic_server.ts:
//   - Stream 0: Urgent interactive control & terminal input
//   - Stream 1: Chat JSON-RPC (deflateRaw compressed when >= 512 B)
//   - Stream 100+: Independent per-terminal / per-file binary DataFrame streams
//   - BBR-style BDP congestion control + PLPMTUD + 0-RTT ticket resumption

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:app/acp/json_rpc.dart';
import 'package:app/data/transport/congestion.dart';
import 'package:app/data/transport/host_socket_base.dart';
import 'package:app/data/transport/ml_kem_768.dart';
import 'package:app/data/transport/noise.dart';
import 'package:app/data/transport/quic_tickets.dart';
import 'package:app/data/transport/stun.dart';
import 'package:app/data/transport/udp_relay.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';

part 'quic_handshake.dart';
part 'quic_packet.dart';

const _mtuProbeMagic = 0x4d545550; // "MTUP"
const _mtuProbeIntervalMs = 8000;
const _mtuProbeBackoffMs = 30000;

/// Multi-stream UDP/QUIC [HostSocket] encrypted with `Noise_IKpq` / 0-RTT tickets.
class QuicHostSocket implements HostSocket {
  QuicHostSocket._(
    this._udp,
    this._remoteAddress,
    this._remotePort,
    this._connId,
    this._sendKey,
    this._recvKey,
    this._postQuantum,
    this._endpoint,
    this._relayRoomId,
    this._hostKey,
    this._zeroRtt,
  ) {
    _clock.start();
    _lastActivityMs = _nowMs;
    _lastPingMs = _lastActivityMs;
    _lastMtuProbeMs = _lastActivityMs - (_mtuProbeIntervalMs - 2000);
    _tickTimer = Timer.periodic(
      const Duration(milliseconds: 60),
      (_) => _tick(),
    );
  }

  final Stopwatch _clock = Stopwatch();
  int get _nowMs => _clock.elapsedMilliseconds;

  RawDatagramSocket _udp;
  final InternetAddress _remoteAddress;
  final int _remotePort;
  final int _connId;
  final SecretKey _sendKey;
  final SecretKey _recvKey;
  final bool _postQuantum;
  final String _endpoint;
  final Uint8List? _relayRoomId;
  final String _hostKey;
  final bool _zeroRtt;
  bool _migratingPath = false;

  void _sendUdpPacket(Uint8List packet) {
    if (_isClosed) return;
    final wire = _relayRoomId != null
        ? wrapRelayData(_relayRoomId, packet)
        : packet;
    _udp.send(wire, _remoteAddress, _remotePort);
  }

  final _messages = StreamController<Json>.broadcast();
  final _data = StreamController<DataFrame>.broadcast();
  final _closed = Completer<SocketClosed>();

  final _streamSendSeq = <int, int>{};
  final _unacked = <String, _UnackedChunk>{};
  final _recvStreams = <int, _RecvStream>{};
  int _recvBufferedBytes = 0;
  final _replayWindow = ReplayWindow();
  final _pendingAcks = <String, ({int sid, int seq})>{};
  Timer? _ackTimer;
  final _windowWaiters = <Completer<void>>[];
  final _congestion = CongestionWindow();
  final _mtuProbe = MtuProbe();
  late int _lastMtuProbeMs;
  int _mtuProbeCooldownMs = _mtuProbeIntervalMs;
  ({int mtu, int sentAtMs})? _inflightMtuProbe;
  final _pacer = Pacer();
  final _loss = LossTracker();
  int _inFlight = 0;
  int _nextPacketNum = 1;
  int _rttMs = 60;
  late int _lastActivityMs;
  late int _lastPingMs;
  Timer? _tickTimer;
  StreamSubscription<RawSocketEvent>? _sub;
  bool _isClosed = false;

  @override
  bool get postQuantum => _postQuantum;

  @override
  bool get compressed => true;

  @override
  bool get isQuic => true;

  @override
  bool get isZeroRtt => _zeroRtt;

  @override
  bool get isRelayed => _relayRoomId != null;

  @override
  String get activeEndpoint => _endpoint;

  /// Current path MTU confirmed by RFC 8899 PLPMTUD probing.
  int get currentMtu => _mtuProbe.mtu;

  /// Stable BayaQUIC connection identifier preserved across path migration.
  int get connId => _connId;

  /// Local UDP port currently bound to this QUIC connection.
  int get localPort => _udp.port;

  /// Sends one padded `PKT_PING` sized to the next PLPMTUD ladder step.
  bool probeMtuNow() {
    if (_isClosed || _inflightMtuProbe != null) return false;
    final probeMtu = _mtuProbe.nextProbeMtu();
    if (probeMtu == null) return false;
    final overhead = _relayRoomId != null ? 49 : 32;
    final payloadLen = max(14, probeMtu - overhead);
    final payload = Uint8List(payloadLen);
    final now = _nowMs;
    final view = ByteData.sublistView(payload);
    view.setInt64(0, now);
    view.setUint32(8, _mtuProbeMagic);
    view.setUint16(12, probeMtu);
    _inflightMtuProbe = (mtu: probeMtu, sentAtMs: now);
    _lastMtuProbeMs = now;
    final header = buildQuicHeader(
      type: _pktPing,
      connId: _connId,
      packetNum: _nextPacketNum++,
      streamId: 0,
      streamSeq: 0,
      flags: 0,
    );
    unawaited(
      sealQuicPacket(_sendKey, header, payload).then((sealed) {
        if (!_isClosed) _sendUdpPacket(sealed);
      }),
    );
    return true;
  }

  /// True RFC 9000 in-place QUIC connection migration: binds a fresh UDP
  /// socket on the new network interface while preserving [_connId], AEAD
  /// keys, stream sequences, and unacked chunks, then completes mutual
  /// `PATH_CHALLENGE` / `PATH_RESPONSE` validation before cutting over.
  @override
  Future<bool> migratePath() async {
    if (_isClosed || _migratingPath) return false;
    _migratingPath = true;
    RawDatagramSocket? newUdp;
    StreamSubscription<RawSocketEvent>? probeSub;
    Timer? retryTimer;
    try {
      newUdp = await RawDatagramSocket.bind(InternetAddress.anyIPv4, 0);
      final clientToken = Uint8List(8);
      final rng = Random.secure();
      for (var i = 0; i < 8; i++) {
        clientToken[i] = rng.nextInt(256);
      }

      void sendOnNew(Uint8List packet) {
        final wire = _relayRoomId != null
            ? wrapRelayData(_relayRoomId, packet)
            : packet;
        newUdp?.send(wire, _remoteAddress, _remotePort);
      }

      Future<void> sendClientChallenge() async {
        if (_isClosed) return;
        if (_relayRoomId != null) {
          newUdp?.send(
            buildRelayRegister(_relayRoomId),
            _remoteAddress,
            _remotePort,
          );
        }
        final header = buildQuicHeader(
          type: _pktPathChallenge,
          connId: _connId,
          packetNum: _nextPacketNum++,
          streamId: 0,
          streamSeq: 0,
          flags: 0,
        );
        final sealed = await sealQuicPacket(_sendKey, header, clientToken);
        sendOnNew(sealed);
      }

      final validated = Completer<bool>();
      final queuedDatagrams = <Uint8List>[];
      probeSub = newUdp.listen((event) {
        if (event != RawSocketEvent.read) return;
        while (true) {
          final dg = newUdp?.receive();
          if (dg == null) break;
          Uint8List raw = dg.data;
          if (_relayRoomId != null) {
            final unwrapped = unwrapRelayData(raw);
            if (unwrapped == null ||
                !listEquals(unwrapped.roomId, _relayRoomId)) {
              continue;
            }
            raw = unwrapped.inner;
          }
          unawaited(() async {
            if (_isClosed || validated.isCompleted) {
              queuedDatagrams.add(raw);
              return;
            }
            try {
              final opened = await openQuicPacket(_recvKey, raw);
              final type = opened.header[0];
              if (type == _pktPathChallenge && opened.plaintext.length == 8) {
                final packetNum = ByteData.sublistView(opened.header)
                    .getUint32(5);
                if (!_replayWindow.accept(packetNum)) return;
                // Respond to host's path challenge on the new UDP socket, then
                // immediately re-send our own challenge so host echoes it on
                // the committed new path.
                final respHeader = buildQuicHeader(
                  type: _pktPathResponse,
                  connId: _connId,
                  packetNum: _nextPacketNum++,
                  streamId: 0,
                  streamSeq: 0,
                  flags: 0,
                );
                sendOnNew(
                  await sealQuicPacket(_sendKey, respHeader, opened.plaintext),
                );
                await sendClientChallenge();
              } else if (type == _pktPathResponse &&
                  opened.plaintext.length == 8 &&
                  listEquals(opened.plaintext, clientToken)) {
                final packetNum = ByteData.sublistView(opened.header)
                    .getUint32(5);
                if (!_replayWindow.accept(packetNum)) return;
                if (!validated.isCompleted) validated.complete(true);
              } else {
                queuedDatagrams.add(raw);
              }
            } catch (_) {
              // Ignore malformed or spoofed datagrams during path validation.
            }
          }());
        }
      });

      await sendClientChallenge();
      retryTimer = Timer(
        const Duration(milliseconds: 350),
        () => unawaited(sendClientChallenge()),
      );

      final ok = await validated.future.timeout(
        const Duration(milliseconds: 1500),
        onTimeout: () => false,
      );
      retryTimer.cancel();
      if (!ok || _isClosed) {
        await probeSub.cancel();
        newUdp.close();
        return false;
      }

      // Atomic cutover: bind the validated socket and retire the old one.
      final oldUdp = _udp;
      final oldSub = _sub;
      await probeSub.cancel();
      _udp = newUdp;
      final boundUdp = newUdp;
      _sub = boundUdp.listen((event) {
        if (event != RawSocketEvent.read) return;
        while (true) {
          final dg = boundUdp.receive();
          if (dg == null) break;
          Uint8List raw = dg.data;
          if (_relayRoomId != null) {
            final unwrapped = unwrapRelayData(raw);
            if (unwrapped == null ||
                !listEquals(unwrapped.roomId, _relayRoomId)) {
              continue;
            }
            raw = unwrapped.inner;
          }
          unawaited(_onDatagram(raw));
        }
      });
      unawaited(oldSub?.cancel());
      try {
        oldUdp.close();
      } catch (_) {}

      _lastActivityMs = _nowMs;
      _mtuProbe.reset();
      _inflightMtuProbe = null;
      _mtuProbeCooldownMs = _mtuProbeIntervalMs;
      _lastMtuProbeMs = _nowMs - (_mtuProbeIntervalMs - 2000);

      for (final dg in queuedDatagrams) {
        unawaited(_onDatagram(dg));
      }
      // Flush pending ACKs and re-deliver unacked control/RPC packets immediately.
      unawaited(_flushAcks());
      for (final item in _unacked.values.toList()) {
        if (item.streamId <= 1) {
          item.sentAtMs = _nowMs;
          final header = buildQuicHeader(
            type: _pktStream,
            connId: _connId,
            packetNum: _nextPacketNum++,
            streamId: item.streamId,
            streamSeq: item.streamSeq,
            flags: item.flags,
          );
          unawaited(
            sealQuicPacket(_sendKey, header, item.payload).then((sealed) {
              if (!_isClosed) _sendUdpPacket(sealed);
            }),
          );
        }
      }
      return true;
    } catch (_) {
      retryTimer?.cancel();
      await probeSub?.cancel();
      try {
        newUdp?.close();
      } catch (_) {}
      return false;
    } finally {
      _migratingPath = false;
    }
  }

  @override
  Stream<Json> get messages => _messages.stream;

  @override
  Stream<DataFrame> get data => _data.stream;

  @override
  Future<SocketClosed> get closed => _closed.future;

  /// Discovers our public reflexive IPv4:port via STUN, invokes [signalPunch]
  /// over any active signaling channel so the host simultaneously punches its
  /// NAT toward us, and completes BayaQUIC directly on that bound UDP socket.
  static Future<QuicHostSocket?> connectWithPunch({
    required Future<String?> Function(PublicUdpEndpoint localPublic)
    signalPunch,
    required String hostKey,
    required SimpleKeyPair identity,
  }) async {
    final udp = await RawDatagramSocket.bind(InternetAddress.anyIPv4, 0);
    try {
      final localPublic = await discoverPublicUdpEndpoint(udp);
      if (localPublic == null) {
        udp.close();
        return null;
      }
      final remoteEndpoint = await signalPunch(localPublic);
      if (remoteEndpoint == null || !remoteEndpoint.startsWith('quic://')) {
        udp.close();
        return null;
      }
      return await connect(
        endpoint: remoteEndpoint,
        hostKey: hostKey,
        identity: identity,
        boundUdp: udp,
        punch: true,
      );
    } catch (_) {
      try {
        udp.close();
      } catch (_) {}
      return null;
    }
  }

  /// Connects through a zero-trust stateless Baya UDP relay (`baya relay`) when
  /// both peers sit behind Symmetric NATs and UDP hole punching cannot succeed.
  static Future<QuicHostSocket> connectViaRelay({
    required String relayEndpoint,
    required String hostKey,
    required SimpleKeyPair identity,
  }) async {
    final normalized = relayEndpoint.contains('://')
        ? relayEndpoint
        : 'baya-relay://$relayEndpoint';
    final uri = Uri.parse(normalized);
    final port = uri.hasPort ? uri.port : 7482;
    if (uri.host.isEmpty || port <= 0 || port > 65535) {
      throw ArgumentError('Invalid Baya relay endpoint: $relayEndpoint');
    }
    final roomId = await deriveRelayRoomId(decodeKey(hostKey));
    return connect(
      endpoint: 'quic://${uri.host}:$port',
      hostKey: hostKey,
      identity: identity,
      relayRoomId: roomId,
    );
  }

  static Future<QuicHostSocket> connect({
    required String endpoint,
    required String hostKey,
    required SimpleKeyPair identity,
    RawDatagramSocket? boundUdp,
    bool punch = false,
    Uint8List? relayRoomId,
  }) => _connectQuic(
    endpoint: endpoint,
    hostKey: hostKey,
    identity: identity,
    boundUdp: boundUdp,
    punch: punch,
    relayRoomId: relayRoomId,
  );

  int _nextSeq(int streamId) {
    final seq = _streamSendSeq[streamId] ?? 0;
    _streamSendSeq[streamId] = (seq + 1) & 0xffffffff;
    return seq;
  }

  final _streamSendTail = <int, Future<void>>{};

  Future<void> _enqueueStreamSend(
    int streamId,
    Uint8List raw,
    bool isDataFrame,
  ) {
    final prev = _streamSendTail[streamId] ?? Future<void>.value();
    final next = prev.then(
      (_) => _sendStreamMessage(streamId, raw, isDataFrame),
      onError: (_) => _sendStreamMessage(streamId, raw, isDataFrame),
    );
    _streamSendTail[streamId] = next;
    return next;
  }

  @override
  void send(Json message) {
    if (_isClosed) return;
    final raw = Uint8List.fromList(utf8.encode(jsonEncode(message)));
    final method = message['method'];
    final urgent =
        (method is String && _urgentQuicMethods.contains(method)) ||
        raw.length < 4096;
    unawaited(_enqueueStreamSend(urgent ? 0 : 1, raw, false));
  }

  @override
  Future<void> sendData(int stream, int offset, List<int> bytes) async {
    if (_isClosed) throw StateError('The QUIC socket closed.');
    final streamId = 100 + (stream % 60000);
    if (bytes.isEmpty) {
      await _waitForWindow(12);
      await _pace(12);
      final combined = Uint8List(12);
      final view = ByteData.sublistView(combined);
      view.setUint32(0, stream & 0xffffffff);
      view.setUint64(4, offset);
      await _enqueueStreamSend(streamId, combined, true);
      return;
    }
    for (var sent = 0; sent < bytes.length; sent += _sendPiece) {
      final end = min(bytes.length, sent + _sendPiece);
      final piece = bytes.sublist(sent, end);
      await _waitForWindow(piece.length + 12);
      await _pace(piece.length + 12);
      final combined = Uint8List(12 + piece.length);
      final view = ByteData.sublistView(combined);
      view.setUint32(0, stream & 0xffffffff);
      view.setUint64(4, offset + sent);
      combined.setRange(12, combined.length, piece);
      await _enqueueStreamSend(streamId, combined, true);
    }
  }

  Future<void> _pace(int bytes) async {
    while (!_isClosed) {
      final windowRate =
          (min(_sendWindow, _congestion.bytes) < 64 * 1024
              ? 64 * 1024
              : min(_sendWindow, _congestion.bytes)) /
          (max(2, _rttMs) / 1000);
      final rate = max(_congestion.pacingRateBytesPerSec(), windowRate.round());
      final wait = _pacer.delay(bytes, rate);
      if (wait == 0) {
        _pacer.spend(bytes, rate);
        return;
      }
      await Future<void>.delayed(
        Duration(milliseconds: wait < 1 ? 1 : (wait > 20 ? 20 : wait)),
      );
    }
    throw StateError('The QUIC socket closed.');
  }

  Future<void> _fastRetransmit(int streamId) async {
    final high = _loss.acked(streamId);
    var resent = false;
    for (final entry in _unacked.entries.toList()) {
      final item = entry.value;
      if (item.streamId != streamId || item.streamSeq >= high) continue;
      if (item.retries >= 12) {
        _unacked.remove(entry.key);
        unawaited(close());
        return;
      }
      item.retries++;
      item.sentAtMs = _nowMs;
      resent = true;
      final header = buildQuicHeader(
        type: _pktStream,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: item.streamId,
        streamSeq: item.streamSeq,
        flags: item.flags,
      );
      final sealed = await sealQuicPacket(_sendKey, header, item.payload);
      if (!_isClosed) _sendUdpPacket(sealed);
    }
    if (resent) {
      _congestion.onLoss();
      _mtuProbe.onLoss();
    }
  }

  Future<void> _waitForWindow(int bytes) async {
    while (!_isClosed &&
        _inFlight + bytes > min(_sendWindow, _congestion.bytes)) {
      final waiter = Completer<void>();
      _windowWaiters.add(waiter);
      try {
        await waiter.future.timeout(const Duration(seconds: 30));
      } on TimeoutException {
        _windowWaiters.remove(waiter);
        _congestion.onTimeout();
        throw StateError('The host stopped acknowledging file data.');
      }
    }
    if (_isClosed) throw StateError('The QUIC socket closed.');
  }

  void _wakeWindow() {
    final waiters = List<Completer<void>>.of(_windowWaiters);
    _windowWaiters.clear();
    for (final waiter in waiters) {
      if (!waiter.isCompleted) waiter.complete();
    }
  }

  Future<void> _sendStreamMessage(
    int streamId,
    Uint8List raw,
    bool isDataFrame,
  ) async {
    if (_isClosed) return;
    var body = raw;
    var baseFlags = isDataFrame ? _flagDataFrame : 0;
    if (raw.length >= _compressThreshold) {
      final deflated = Uint8List.fromList(_quicDeflate.convert(raw));
      if (deflated.length + 12 < raw.length) {
        body = deflated;
        baseFlags |= _flagCompressed;
      }
    }
    final maxPayload = _mtuProbe.maxPayload;
    var offset = 0;
    do {
      final end = min(body.length, offset + maxPayload);
      final slice = Uint8List.fromList(body.sublist(offset, end));
      offset = end;
      final fin = offset >= body.length;
      final flags = baseFlags | (fin ? _flagFin : 0);
      final seq = _nextSeq(streamId);
      final key = '$streamId:$seq';
      final now = _nowMs;
      _unacked[key] = _UnackedChunk(
        streamId: streamId,
        streamSeq: seq,
        flags: flags,
        payload: slice,
        sentAtMs: now,
      );
      _inFlight += slice.length;
      final header = buildQuicHeader(
        type: _pktStream,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: streamId,
        streamSeq: seq,
        flags: flags,
      );
      final sealed = await sealQuicPacket(_sendKey, header, slice);
      if (_isClosed) return;
      _sendUdpPacket(sealed);
    } while (offset < body.length);
  }

  Future<void> _onDatagram(Uint8List datagram) async {
    if (_isClosed) return;
    final Uint8List header;
    final Uint8List plaintext;
    try {
      final opened = await openQuicPacket(_recvKey, datagram);
      header = opened.header;
      plaintext = opened.plaintext;
    } catch (_) {
      return;
    }
    final view = ByteData.sublistView(header);
    final packetNum = view.getUint32(5);
    if (!_replayWindow.accept(packetNum)) return;
    final now = _nowMs;
    _lastActivityMs = now;

    final type = header[0];
    if (type == _pktStream) {
      final streamId = view.getUint16(9);
      final streamSeq = view.getUint32(11);
      final flags = header[15];
      if (_handleStreamChunk(streamId, streamSeq, flags, plaintext)) {
        _queueAck(streamId, streamSeq);
      }
    } else if (type == _pktAck) {
      if (plaintext.length >= 2) {
        final pv = ByteData.sublistView(plaintext);
        final count = pv.getUint16(0);
        for (var i = 0; i < count && 2 + (i + 1) * 6 <= plaintext.length; i++) {
          final sid = pv.getUint16(2 + i * 6);
          final seq = pv.getUint32(4 + i * 6);
          if (_loss.onAck(sid, seq)) unawaited(_fastRetransmit(sid));
          final item = _unacked.remove('$sid:$seq');
          if (item != null) {
            int? sampleRtt;
            if (item.retries == 0) {
              sampleRtt = max(1, now - item.sentAtMs);
              _rttMs = ((_rttMs * 3 + sampleRtt) / 4).round();
            }
            _inFlight = max(0, _inFlight - item.bytes);
            _congestion.onAck(item.bytes, rttMs: sampleRtt, nowMs: now);
            _wakeWindow();
          }
        }
      }
    } else if (type == pktSessionTicket) {
      final ticket = decodeTicketPayload(plaintext);
      if (ticket != null) {
        QuicTicketCache.put(_hostKey, ticket);
      }
    } else if (type == _pktPing) {
      final pongHeader = buildQuicHeader(
        type: _pktPong,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: 0,
        streamSeq: 0,
        flags: 0,
      );
      final sealed = await sealQuicPacket(_sendKey, pongHeader, plaintext);
      if (!_isClosed) _sendUdpPacket(sealed);
    } else if (type == _pktPong) {
      if (plaintext.length >= 8) {
        final pv = ByteData.sublistView(plaintext);
        final sentAt = pv.getInt64(0);
        final sample = max(1, now - sentAt);
        if (sample < 30000) {
          _rttMs = ((_rttMs * 3 + sample) / 4).round();
        }
        if (_inflightMtuProbe != null &&
            plaintext.length >= 14 &&
            pv.getUint32(8) == _mtuProbeMagic &&
            pv.getUint16(12) == _inflightMtuProbe!.mtu) {
          _inflightMtuProbe = null;
          _mtuProbeCooldownMs = _mtuProbeIntervalMs;
          _mtuProbe.onProbeAcked();
        }
      }
    } else if (type == _pktPathChallenge) {
      if (plaintext.length == 8) {
        final respHeader = buildQuicHeader(
          type: _pktPathResponse,
          connId: _connId,
          packetNum: _nextPacketNum++,
          streamId: 0,
          streamSeq: 0,
          flags: 0,
        );
        final sealed = await sealQuicPacket(_sendKey, respHeader, plaintext);
        if (!_isClosed) _sendUdpPacket(sealed);
      }
    } else if (type == _pktClose) {
      int? code;
      String? reason;
      if (plaintext.length >= 2) {
        code = ByteData.sublistView(plaintext).getUint16(0);
        if (plaintext.length > 2) {
          reason = utf8.decode(plaintext.sublist(2), allowMalformed: true);
        }
      }
      _finish(SocketClosed(code, reason));
    }
  }

  void _queueAck(int streamId, int streamSeq) {
    _pendingAcks['$streamId:$streamSeq'] = (sid: streamId, seq: streamSeq);
    if (streamId == 0 || _pendingAcks.length >= _ackBatchImmediate) {
      unawaited(_flushAcks());
      return;
    }
    _ackTimer ??= Timer(_ackDelay, () {
      _ackTimer = null;
      unawaited(_flushAcks());
    });
  }

  Future<void> _flushAcks() async {
    _ackTimer?.cancel();
    _ackTimer = null;
    if (_isClosed || _pendingAcks.isEmpty) {
      _pendingAcks.clear();
      return;
    }
    final entries = _pendingAcks.values.toList(growable: false);
    _pendingAcks.clear();
    for (var offset = 0; offset < entries.length; offset += _ackMaxPerPacket) {
      final end = min(entries.length, offset + _ackMaxPerPacket);
      final count = end - offset;
      final body = Uint8List(2 + count * 6);
      final view = ByteData.sublistView(body);
      view.setUint16(0, count);
      for (var i = 0; i < count; i++) {
        final item = entries[offset + i];
        view.setUint16(2 + i * 6, item.sid & 0xffff);
        view.setUint32(4 + i * 6, item.seq & 0xffffffff);
      }
      final header = buildQuicHeader(
        type: _pktAck,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: 0,
        streamSeq: 0,
        flags: 0,
      );
      final sealed = await sealQuicPacket(_sendKey, header, body);
      if (!_isClosed) _sendUdpPacket(sealed);
    }
  }

  bool _handleStreamChunk(int streamId, int seq, int flags, Uint8List payload) {
    final st = _recvStreams.putIfAbsent(streamId, _RecvStream.new);
    if (seq < st.nextSeq) return true;
    if (st.buffered.containsKey(seq)) return true;
    if (seq != st.nextSeq &&
        (st.buffered.length >= _maxRecvBufferedChunksPerStream ||
            _recvBufferedBytes + payload.length > _maxRecvBufferedBytesTotal)) {
      return false;
    }
    st.buffered[seq] = (flags: flags, payload: payload);
    _recvBufferedBytes += payload.length;
    while (st.buffered.containsKey(st.nextSeq)) {
      final entry = st.buffered.remove(st.nextSeq)!;
      _recvBufferedBytes = max(0, _recvBufferedBytes - entry.payload.length);
      st.nextSeq = (st.nextSeq + 1) & 0xffffffff;
      if (st.pieces.isEmpty) st.msgFlags = entry.flags;
      st.pieces.add(entry.payload);
      if (st.pieces.length > _maxMessageBytes) {
        unawaited(close());
        return true;
      }
      if ((entry.flags & _flagFin) != 0) {
        final joined = st.pieces.takeBytes();
        final msgFlags = st.msgFlags | entry.flags;
        st.msgFlags = 0;
        _deliverMessage(joined, msgFlags);
      }
    }
    return true;
  }

  void _deliverMessage(Uint8List raw, int flags) {
    var body = raw;
    if ((flags & _flagCompressed) != 0) {
      try {
        body = Uint8List.fromList(_quicInflate.convert(raw));
        if (body.length > _maxMessageBytes) {
          unawaited(close());
          return;
        }
      } catch (e) {
        debugPrint('[quic] inflate failed: $e');
        unawaited(close());
        return;
      }
    }
    if ((flags & _flagDataFrame) != 0) {
      if (body.length < 12) return;
      final view = ByteData.sublistView(body);
      final stream = view.getUint32(0);
      final offset = view.getUint64(4);
      if (!_data.isClosed) {
        _data.add(DataFrame(stream, offset, Uint8List.sublistView(body, 12)));
      }
      return;
    }
    try {
      final decoded = jsonDecode(utf8.decode(body));
      if (decoded is Map<String, dynamic> && !_messages.isClosed) {
        _messages.add(decoded);
      }
    } catch (e) {
      debugPrint('[quic] json decode failed: $e');
      unawaited(close());
    }
  }

  void _tick() {
    if (_isClosed) return;
    final now = _nowMs;
    if (now - _lastActivityMs > _idleTimeout.inMilliseconds) {
      _finish(const SocketClosed(null, 'quic idle timeout'));
      return;
    }
    if (now - _lastPingMs >= _pingInterval.inMilliseconds) {
      _lastPingMs = now;
      final payload = Uint8List(8);
      ByteData.sublistView(payload).setInt64(0, now);
      final header = buildQuicHeader(
        type: _pktPing,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: 0,
        streamSeq: 0,
        flags: 0,
      );
      unawaited(
        sealQuicPacket(_sendKey, header, payload).then((sealed) {
          if (!_isClosed) _sendUdpPacket(sealed);
        }),
      );
    }
    final rto = (_rttMs * 2 + 40).clamp(120, 1200);
    var lost = false;
    for (final entry in _unacked.entries.toList()) {
      final item = entry.value;
      if (now - item.sentAtMs < rto) continue;
      if (item.retries >= 12) {
        _unacked.remove(entry.key);
        _finish(const SocketClosed(null, 'quic retransmit timeout'));
        return;
      }
      item.retries++;
      item.sentAtMs = now;
      lost = true;
      final header = buildQuicHeader(
        type: _pktStream,
        connId: _connId,
        packetNum: _nextPacketNum++,
        streamId: item.streamId,
        streamSeq: item.streamSeq,
        flags: item.flags,
      );
      unawaited(
        sealQuicPacket(_sendKey, header, item.payload).then((sealed) {
          if (!_isClosed) _sendUdpPacket(sealed);
        }),
      );
    }
    if (lost) {
      _congestion.onLoss();
      _mtuProbe.onLoss();
    }
    if (_inflightMtuProbe != null) {
      final probeTimeout = max(1500, _rttMs * 4);
      if (now - _inflightMtuProbe!.sentAtMs >= probeTimeout) {
        _inflightMtuProbe = null;
        _mtuProbeCooldownMs = _mtuProbeBackoffMs;
        _mtuProbe.onLoss();
      }
    } else if (now - _lastMtuProbeMs >= _mtuProbeCooldownMs) {
      probeMtuNow();
    }
  }

  void _finish(SocketClosed closed) {
    if (_isClosed) return;
    _isClosed = true;
    _wakeWindow();
    _tickTimer?.cancel();
    _ackTimer?.cancel();
    _ackTimer = null;
    _pendingAcks.clear();
    _unacked.clear();
    _recvStreams.clear();
    _recvBufferedBytes = 0;
    _clock.stop();
    unawaited(_sub?.cancel());
    try {
      _udp.close();
    } catch (_) {}
    if (!_closed.isCompleted) _closed.complete(closed);
    unawaited(_messages.close());
    unawaited(_data.close());
  }

  @override
  Future<void> close() async {
    if (!_isClosed) {
      try {
        final body = Uint8List(2);
        ByteData.sublistView(body).setUint16(0, 1000);
        final header = buildQuicHeader(
          type: _pktClose,
          connId: _connId,
          packetNum: _nextPacketNum++,
          streamId: 0,
          streamSeq: 0,
          flags: 0,
        );
        final sealed = await sealQuicPacket(_sendKey, header, body);
        _sendUdpPacket(sealed);
      } catch (_) {}
    }
    _finish(const SocketClosed(null, null));
  }
}
