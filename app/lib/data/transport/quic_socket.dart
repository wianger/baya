// BayaQUIC v1: Encrypted multi-stream UDP transport over Noise_IKpq.
//
// Mirror of host/src/transport/quic_server.ts:
//   - Eliminates TCP head-of-line blocking across independent logical streams:
//       Stream 0: Urgent interactive control & terminal input
//       Stream 1: Chat JSON-RPC (deflateRaw compressed when >= 512 B)
//       Stream 100+: Independent per-terminal / per-file binary DataFrame streams
//   - 16-byte authenticated header as AEAD AAD + ChaCha20-Poly1305 with
//     `packetNum` as nonce -> independent out-of-order decryption, per-stream
//     selective ARQ retransmission, and QUIC-style connId migration.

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
import 'package:app/data/transport/stun.dart';
import 'package:app/data/transport/udp_relay.dart';
import 'package:cryptography/cryptography.dart';
import 'package:flutter/foundation.dart';

const int _quicMtu = 1200;
const int _handshakeChunk = 1150;
const int _headerLen = 16;
const int _tagLen = 16;
const int _maxPayload = _quicMtu - _headerLen - _tagLen; // 1168
const int _compressThreshold = 512;
const int _maxMessageBytes = 32 * 1024 * 1024;
const int _maxRecvBufferedChunksPerStream = 512;
const int _maxRecvBufferedBytesTotal = 4 * 1024 * 1024;

/// Bytes sent but not yet acknowledged before file data waits (backpressure).
const int _sendWindow = 512 * 1024;

/// A data frame larger than this is split so one call cannot overrun the window.
const int _sendPiece = 64 * 1024;
const Duration _handshakeTimeout = Duration(seconds: 4);
const Duration _handshakeRetransmit = Duration(milliseconds: 350);
const Duration _idleTimeout = Duration(seconds: 60);
const Duration _pingInterval = Duration(seconds: 18);

const int _pktHandshakeInit = 0x01;
const int _pktHandshakeResp = 0x02;
const int _pktStream = 0x03;
const int _pktAck = 0x04;
const int _pktPing = 0x05;
const int _pktPong = 0x06;
const int _pktClose = 0x07;
const int _pktPathChallenge = 0x08;
const int _pktPathResponse = 0x09;
const int _pktPunch = 0x0a;

const Duration _ackDelay = Duration(milliseconds: 3);
const int _ackBatchImmediate = 16;
const int _ackMaxPerPacket = 180;

const int _flagFin = 0x01;
const int _flagCompressed = 0x02;
const int _flagDataFrame = 0x04;

const _urgentQuicMethods = <String>{
  '_baya/terminal_input',
  '_baya/terminal_resize',
  '_baya/ping',
  'session/cancel',
  '_baya/answer',
};

final _quicAead = Chacha20.poly1305Aead();
final _quicDeflate = ZLibEncoder(raw: true, level: 3);
final _quicInflate = ZLibDecoder(raw: true);

/// Builds the 12-byte ChaCha20-Poly1305 nonce from a 32-bit [packetNum].
@visibleForTesting
Uint8List quicNonceFromPacketNum(int packetNum) {
  final n = Uint8List(12);
  ByteData.sublistView(n).setUint64(4, packetNum & 0xffffffff, Endian.little);
  return n;
}

/// Builds the 16-byte authenticated BayaQUIC packet header (used as AEAD AAD).
@visibleForTesting
Uint8List buildQuicHeader({
  required int type,
  required int connId,
  required int packetNum,
  required int streamId,
  required int streamSeq,
  required int flags,
}) {
  final h = Uint8List(_headerLen);
  final view = ByteData.sublistView(h);
  view.setUint8(0, type & 0xff);
  view.setUint32(1, connId & 0xffffffff);
  view.setUint32(5, packetNum & 0xffffffff);
  view.setUint16(9, streamId & 0xffff);
  view.setUint32(11, streamSeq & 0xffffffff);
  view.setUint8(15, flags & 0xff);
  return h;
}

/// Seals a single BayaQUIC datagram (`[16B header][ciphertext][16B Poly1305 tag]`).
@visibleForTesting
Future<Uint8List> sealQuicPacket(
  SecretKey key,
  Uint8List header,
  List<int> plaintext,
) async {
  final packetNum = ByteData.sublistView(header).getUint32(5);
  final box = await _quicAead.encrypt(
    plaintext,
    secretKey: key,
    nonce: quicNonceFromPacketNum(packetNum),
    aad: header,
  );
  final out = Uint8List(header.length + box.cipherText.length + _tagLen);
  out.setRange(0, header.length, header);
  out.setRange(
    header.length,
    header.length + box.cipherText.length,
    box.cipherText,
  );
  out.setRange(
    header.length + box.cipherText.length,
    out.length,
    box.mac.bytes,
  );
  return out;
}

/// Opens and authenticates a BayaQUIC datagram.
@visibleForTesting
Future<({Uint8List header, Uint8List plaintext})> openQuicPacket(
  SecretKey key,
  Uint8List datagram,
) async {
  if (datagram.length < _headerLen + _tagLen) {
    throw const NoiseException('Short QUIC packet.');
  }
  final header = Uint8List.sublistView(datagram, 0, _headerLen);
  final body = Uint8List.sublistView(
    datagram,
    _headerLen,
    datagram.length - _tagLen,
  );
  final tag = Uint8List.sublistView(datagram, datagram.length - _tagLen);
  final packetNum = ByteData.sublistView(header).getUint32(5);
  final box = SecretBox(
    body,
    nonce: quicNonceFromPacketNum(packetNum),
    mac: Mac(tag),
  );
  try {
    final pt = await _quicAead.decrypt(box, secretKey: key, aad: header);
    return (header: header, plaintext: Uint8List.fromList(pt));
  } on SecretBoxAuthenticationError {
    throw const NoiseException('QUIC packet authentication failed.');
  }
}

class _UnackedChunk {
  _UnackedChunk({
    required this.streamId,
    required this.streamSeq,
    required this.flags,
    required this.payload,
    required this.sentAtMs,
  });

  final int streamId;
  final int streamSeq;
  final int flags;
  final Uint8List payload;
  int get bytes => payload.length;
  int sentAtMs;
  int retries = 0;
}

class _RecvStream {
  int nextSeq = 0;
  final Map<int, ({int flags, Uint8List payload})> buffered = {};
  final BytesBuilder pieces = BytesBuilder(copy: false);
  int msgFlags = 0;
}

/// Multi-stream UDP/QUIC [HostSocket] encrypted with `Noise_IKpq`.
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
  ) {
    _clock.start();
    _lastActivityMs = _nowMs;
    _lastPingMs = _lastActivityMs;
    _tickTimer = Timer.periodic(
      const Duration(milliseconds: 60),
      (_) => _tick(),
    );
  }

  final Stopwatch _clock = Stopwatch();
  int get _nowMs => _clock.elapsedMilliseconds;

  final RawDatagramSocket _udp;
  final InternetAddress _remoteAddress;
  final int _remotePort;
  final int _connId;
  final SecretKey _sendKey;
  final SecretKey _recvKey;
  final bool _postQuantum;
  final String _endpoint;
  final Uint8List? _relayRoomId;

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
  String get activeEndpoint => _endpoint;

  @override
  Stream<Json> get messages => _messages.stream;

  @override
  Stream<DataFrame> get data => _data.stream;

  @override
  Future<SocketClosed> get closed => _closed.future;

  /// Discovers our public reflexive IPv4:port via STUN, invokes [signalPunch]
  /// over any active signaling channel (e.g. `_baya/p2p_punch`) so the host
  /// simultaneously punches its NAT toward us, and completes BayaQUIC directly
  /// on that exact bound UDP socket.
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
  /// All traffic remains end-to-end `Noise_IKpq` + ChaCha20-Poly1305 encrypted.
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
    final roomId = await deriveRelayRoomId(base64.decode(hostKey));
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
  }) async {
    final uri = Uri.parse(endpoint);
    if (uri.scheme != 'quic' || uri.host.isEmpty || uri.port <= 0) {
      throw ArgumentError('Invalid BayaQUIC endpoint: $endpoint');
    }
    final addresses = await InternetAddress.lookup(
      uri.host,
      type: InternetAddressType.IPv4,
    );
    if (addresses.isEmpty) {
      throw SocketException('Could not resolve ${uri.host}');
    }
    final remoteAddr = addresses.first;
    final remotePort = uri.port;

    final udp =
        boundUdp ?? await RawDatagramSocket.bind(InternetAddress.anyIPv4, 0);
    final rng = Random.secure();
    if (relayRoomId != null) {
      udp.send(buildRelayRegister(relayRoomId), remoteAddr, remotePort);
    }
    if (punch) {
      final pkt = Uint8List(16)..[0] = _pktPunch;
      for (var i = 1; i < pkt.length; i++) {
        pkt[i] = rng.nextInt(256);
      }
      for (var i = 0; i < 3; i++) {
        udp.send(pkt, remoteAddr, remotePort);
      }
    }
    final connId = (rng.nextInt(0x7fffffff) << 1) | 1;

    final edPublic = (await identity.extractPublicKey()).bytes;
    final pqKeys = mlKem768KeyGen();
    final initiator = await NoiseInitiator.create(
      prologue: noisePrologue,
      staticKey: await x25519KeyPair(
        await x25519FromEd25519Seed(await identity.extractPrivateKeyBytes()),
      ),
      remoteStatic: x25519PublicFromEd25519(decodeKey(hostKey)),
    );
    final hello = await initiator.writeMessage(
      utf8.encode(
        jsonEncode({
          'ed25519': base64.encode(edPublic),
          'pqEk': base64.encode(pqKeys.encapsulationKey),
          'compress': 'deflate',
          'transport': 'quic',
        }),
      ),
    );

    final totalChunks = max(
      1,
      (hello.length + _handshakeChunk - 1) ~/ _handshakeChunk,
    );
    final initPackets = <Uint8List>[];
    for (var i = 0; i < totalChunks; i++) {
      final start = i * _handshakeChunk;
      final end = min(hello.length, start + _handshakeChunk);
      final pkt = Uint8List(7 + (end - start));
      final view = ByteData.sublistView(pkt);
      view.setUint8(0, _pktHandshakeInit);
      view.setUint32(1, connId);
      view.setUint8(5, i);
      view.setUint8(6, totalChunks);
      pkt.setRange(7, pkt.length, hello, start);
      initPackets.add(pkt);
    }

    final respCompleter = Completer<Uint8List>();
    final respChunks = <int, Uint8List>{};
    int? respTotal;
    final earlyDatagrams = <Uint8List>[];
    QuicHostSocket? readySocket;

    final sub = udp.listen(
      (event) {
        if (event != RawSocketEvent.read) return;
        while (true) {
          final dg = udp.receive();
          if (dg == null) break;
          var msg = dg.data;
          if (relayRoomId != null) {
            if (msg.isNotEmpty && msg[0] == pktRelayAck) continue;
            final unwrapped = unwrapRelayData(msg);
            if (unwrapped == null) continue;
            msg = unwrapped.inner;
          }
          if (readySocket != null) {
            unawaited(readySocket._onDatagram(msg));
            continue;
          }
          if (!respCompleter.isCompleted &&
              msg.length >= 7 &&
              msg[0] == _pktHandshakeResp &&
              ByteData.sublistView(msg).getUint32(1) == connId) {
            final idx = msg[5];
            final total = msg[6];
            if (total > 0 && total <= 8 && idx < total) {
              respTotal = total;
              respChunks[idx] = Uint8List.fromList(msg.sublist(7));
              if (respChunks.length == respTotal) {
                final joined = BytesBuilder(copy: false);
                for (var i = 0; i < respTotal!; i++) {
                  joined.add(respChunks[i]!);
                }
                respCompleter.complete(joined.takeBytes());
              }
            }
          } else if (respCompleter.isCompleted) {
            earlyDatagrams.add(Uint8List.fromList(msg));
          }
        }
      },
      onError: (Object error) {
        if (!respCompleter.isCompleted) respCompleter.completeError(error);
        readySocket?._finish(const SocketClosed(null, 'udp error'));
      },
      onDone: () {
        if (!respCompleter.isCompleted) {
          respCompleter.completeError(
            const RpcClosed('UDP socket closed during handshake.'),
          );
        }
        readySocket?._finish(const SocketClosed(null, 'udp closed'));
      },
    );

    void sendInitBurst() {
      if (relayRoomId != null) {
        udp.send(buildRelayRegister(relayRoomId), remoteAddr, remotePort);
      }
      for (final pkt in initPackets) {
        final wire = relayRoomId != null
            ? wrapRelayData(relayRoomId, pkt)
            : pkt;
        udp.send(wire, remoteAddr, remotePort);
      }
    }

    sendInitBurst();
    final retryTimer = Timer.periodic(_handshakeRetransmit, (_) {
      if (!respCompleter.isCompleted) sendInitBurst();
    });

    try {
      final respBytes = await respCompleter.future.timeout(_handshakeTimeout);
      retryTimer.cancel();
      final (_, session) = await initiator.readMessage(
        respBytes,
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
      final sendExport = await session.send.export();
      final recvExport = await session.receive.export();
      if (sendExport == null || recvExport == null) {
        throw const NoiseException('Missing exported QUIC cipher keys.');
      }
      final sock = QuicHostSocket._(
        udp,
        remoteAddr,
        remotePort,
        connId,
        SecretKey(sendExport.$1),
        SecretKey(recvExport.$1),
        session.postQuantum,
        relayRoomId != null
            ? endpoint.replaceFirst('quic://', 'baya-relay://')
            : endpoint,
        relayRoomId,
      );
      sock._sub = sub;
      readySocket = sock;
      for (final dg in earlyDatagrams) {
        unawaited(sock._onDatagram(dg));
      }
      return sock;
    } catch (_) {
      retryTimer.cancel();
      await sub.cancel();
      udp.close();
      rethrow;
    }
  }

  int _nextSeq(int streamId) {
    final seq = _streamSendSeq[streamId] ?? 0;
    _streamSendSeq[streamId] = (seq + 1) & 0xffffffff;
    return seq;
  }

  final _streamSendTail = <int, Future<void>>{};

  /// Serializes multi-packet message encryption & transmission per stream so
  /// concurrent `send()` calls never interleave `streamSeq` or `FLAG_FIN`.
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

  /// Releases [bytes] at roughly the congestion window per RTT.
  Future<void> _pace(int bytes) async {
    while (!_isClosed) {
      final rate =
          (min(_sendWindow, _congestion.bytes) < 64 * 1024
              ? 64 * 1024
              : min(_sendWindow, _congestion.bytes)) /
          (max(2, _rttMs) / 1000);
      final wait = _pacer.delay(bytes, rate.round());
      if (wait == 0) {
        _pacer.spend(bytes, rate.round());
        return;
      }
      await Future<void>.delayed(
        Duration(milliseconds: wait < 1 ? 1 : (wait > 20 ? 20 : wait)),
      );
    }
    throw StateError('The QUIC socket closed.');
  }

  /// Resends the missing chunks on [streamId] detected by fast retransmit.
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
    if (resent) _congestion.onLoss();
  }

  /// Waits until this many more payload bytes fit in the window; ACKs wake it.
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
    var offset = 0;
    do {
      final end = min(body.length, offset + _maxPayload);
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
      return; // Invalid tag / stray packet: drop silently per QUIC RFC 9000.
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
            _inFlight = max(0, _inFlight - item.bytes);
            _congestion.onAck(item.bytes);
            _wakeWindow();
            if (item.retries == 0) {
              final sample = max(1, now - item.sentAtMs);
              _rttMs = ((_rttMs * 3 + sample) / 4).round();
            }
          }
        }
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
        final sentAt = ByteData.sublistView(plaintext).getInt64(0);
        final sample = max(1, now - sentAt);
        if (sample < 30000) {
          _rttMs = ((_rttMs * 3 + sample) / 4).round();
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
    } else if (type == _pktPathResponse) {
      // Peer acknowledged our path challenge (if any).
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
    if (lost) _congestion.onLoss();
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
