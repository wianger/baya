part of 'quic_socket.dart';

/// Attempts a 0-RTT ticket resumption on [udp]; returns null if rejected or
/// timed out so the caller seamlessly falls back to a full 1-RTT Noise_IKpq handshake.
Future<QuicHostSocket?> _tryZeroRttConnect({
  required RawDatagramSocket udp,
  required InternetAddress remoteAddr,
  required int remotePort,
  required String endpoint,
  required String hostKey,
  required Uint8List phonePubKey,
  required QuicSessionTicket ticket,
  required Uint8List? relayRoomId,
}) async {
  final rng = Random.secure();
  final connId = (rng.nextInt(0x7fffffff) << 1) | 1;
  final init = await buildZeroRttInit(
    connId: connId,
    ticket: ticket,
    phonePubKey: phonePubKey,
  );

  final respCompleter = Completer<Uint8List?>();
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
            ByteData.sublistView(msg).getUint32(1) == connId) {
          if (msg[0] == pktHandshake0RttResp) {
            respCompleter.complete(Uint8List.fromList(msg));
          } else if (msg[0] == _pktClose) {
            respCompleter.complete(null);
          }
        } else if (respCompleter.isCompleted) {
          earlyDatagrams.add(Uint8List.fromList(msg));
        }
      }
    },
    onError: (_) {
      if (!respCompleter.isCompleted) respCompleter.complete(null);
      readySocket?._finish(const SocketClosed(null, 'udp error'));
    },
    onDone: () {
      if (!respCompleter.isCompleted) respCompleter.complete(null);
      readySocket?._finish(const SocketClosed(null, 'udp closed'));
    },
  );

  void send0Rtt() {
    if (relayRoomId != null) {
      udp.send(buildRelayRegister(relayRoomId), remoteAddr, remotePort);
    }
    final wire = relayRoomId != null
        ? wrapRelayData(relayRoomId, init.packet)
        : init.packet;
    udp.send(wire, remoteAddr, remotePort);
  }

  send0Rtt();
  final retry = Timer.periodic(const Duration(milliseconds: 220), (_) {
    if (!respCompleter.isCompleted) send0Rtt();
  });

  try {
    final respBytes = await respCompleter.future.timeout(
      _zeroRttTimeout,
      onTimeout: () => null,
    );
    retry.cancel();
    if (respBytes == null) {
      await sub.cancel();
      return null;
    }
    final serverNonce = await openZeroRttResp(
      connId: connId,
      psk: ticket.psk,
      datagram: respBytes,
    );
    if (serverNonce == null) {
      await sub.cancel();
      return null;
    }
    final keys = await deriveZeroRttClientKeys(
      psk: ticket.psk,
      clientNonce: init.clientNonce,
      serverNonce: serverNonce,
    );
    final sock = QuicHostSocket._(
      udp,
      remoteAddr,
      remotePort,
      connId,
      SecretKey(keys.sendKey),
      SecretKey(keys.recvKey),
      true,
      relayRoomId != null
          ? endpoint.replaceFirst('quic://', 'baya-relay://')
          : endpoint,
      relayRoomId,
      hostKey,
      true,
    );
    sock._sub = sub;
    readySocket = sock;
    for (final dg in earlyDatagrams) {
      unawaited(sock._onDatagram(dg));
    }
    return sock;
  } catch (_) {
    retry.cancel();
    await sub.cancel();
    return null;
  }
}

Future<QuicHostSocket> _connectQuic({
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

  final edPublic = Uint8List.fromList(
    (await identity.extractPublicKey()).bytes,
  );

  // Fast-path: attempt single-use 0-RTT session ticket resumption if cached.
  final cachedTicket = QuicTicketCache.take(hostKey);
  if (cachedTicket != null) {
    final resumed = await _tryZeroRttConnect(
      udp: udp,
      remoteAddr: remoteAddr,
      remotePort: remotePort,
      endpoint: endpoint,
      hostKey: hostKey,
      phonePubKey: edPublic,
      ticket: cachedTicket,
      relayRoomId: relayRoomId,
    );
    if (resumed != null) return resumed;
  }

  final connId = (rng.nextInt(0x7fffffff) << 1) | 1;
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
      final wire = relayRoomId != null ? wrapRelayData(relayRoomId, pkt) : pkt;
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
      hostKey,
      false,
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
