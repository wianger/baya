// Minimal zero-dependency RFC 5389 STUN client for BayaQUIC NAT traversal.
//
// Mirror of host/src/transport/stun.ts: discovers the phone's public reflexive
// IPv4:port on the same UDP socket used for BayaQUIC so Host and Phone can
// execute simultaneous UDP hole punching without a VPN.

import 'dart:async';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

const int stunMagicCookie = 0x2112a442;
const int _stunBindingRequest = 0x0001;
const int _stunBindingSuccess = 0x0101;
const int _attrMappedAddress = 0x0001;
const int _attrXorMappedAddress = 0x0020;

const List<({String host, int port})> defaultStunServers = [
  (host: 'stun.cloudflare.com', port: 3478),
  (host: 'stun.l.google.com', port: 19302),
];

class PublicUdpEndpoint {
  const PublicUdpEndpoint({required this.address, required this.port});

  final String address;
  final int port;

  @override
  bool operator ==(Object other) =>
      other is PublicUdpEndpoint &&
      other.address == address &&
      other.port == port;

  @override
  int get hashCode => Object.hash(address, port);

  @override
  String toString() => '$address:$port';
}

/// Builds a 20-byte RFC 5389 STUN Binding Request with a 12-byte transaction ID.
({Uint8List packet, Uint8List txId}) buildStunBindingRequest([
  Uint8List? txId,
]) {
  final id =
      txId ??
      Uint8List.fromList(
        List<int>.generate(12, (_) => Random.secure().nextInt(256)),
      );
  if (id.length != 12) {
    throw ArgumentError('STUN transaction ID must be 12 bytes.');
  }
  final packet = Uint8List(20);
  final view = ByteData.sublistView(packet);
  view.setUint16(0, _stunBindingRequest);
  view.setUint16(2, 0);
  view.setUint32(4, stunMagicCookie);
  packet.setRange(8, 20, id);
  return (packet: packet, txId: id);
}

/// True when [msg] has RFC 5389 Binding Success type and magic cookie.
bool isStunBindingResponse(Uint8List msg) {
  if (msg.length < 20) return false;
  final view = ByteData.sublistView(msg);
  return view.getUint16(0) == _stunBindingSuccess &&
      view.getUint32(4) == stunMagicCookie;
}

/// Extracts IPv4 `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS` fallback) from a
/// STUN Binding Success Response, optionally validating [expectedTxId].
PublicUdpEndpoint? parseStunBindingResponse(
  Uint8List msg, [
  Uint8List? expectedTxId,
]) {
  if (!isStunBindingResponse(msg)) return null;
  if (expectedTxId != null) {
    if (expectedTxId.length != 12) return null;
    for (var i = 0; i < 12; i++) {
      if (msg[8 + i] != expectedTxId[i]) return null;
    }
  }
  final view = ByteData.sublistView(msg);
  final msgLen = view.getUint16(2);
  final end = min(msg.length, 20 + msgLen);

  PublicUdpEndpoint? fallback;
  var offset = 20;
  while (offset + 4 <= end) {
    final attrType = view.getUint16(offset);
    final attrLen = view.getUint16(offset + 2);
    final valStart = offset + 4;
    if (valStart + attrLen > end) break;

    if (attrType == _attrXorMappedAddress &&
        attrLen >= 8 &&
        msg[valStart + 1] == 0x01) {
      final port = view.getUint16(valStart + 2) ^ (stunMagicCookie >> 16);
      final ip = view.getUint32(valStart + 4) ^ stunMagicCookie;
      final address =
          '${(ip >> 24) & 0xff}.${(ip >> 16) & 0xff}.${(ip >> 8) & 0xff}.${ip & 0xff}';
      if (port > 0 && port <= 65535) {
        return PublicUdpEndpoint(address: address, port: port);
      }
    } else if (attrType == _attrMappedAddress &&
        attrLen >= 8 &&
        msg[valStart + 1] == 0x01) {
      final port = view.getUint16(valStart + 2);
      final ip = view.getUint32(valStart + 4);
      final address =
          '${(ip >> 24) & 0xff}.${(ip >> 16) & 0xff}.${(ip >> 8) & 0xff}.${ip & 0xff}';
      if (port > 0 && port <= 65535) {
        fallback = PublicUdpEndpoint(address: address, port: port);
      }
    }
    offset = valStart + ((attrLen + 3) & ~3);
  }
  return fallback;
}

/// Discovers this device's public reflexive IPv4:port on [udp] via STUN.
/// Leaves [udp] open so the caller can immediately punch and handshake on it.
Future<PublicUdpEndpoint?> discoverPublicUdpEndpoint(
  RawDatagramSocket udp, {
  List<({String host, int port})> servers = defaultStunServers,
  Duration timeout = const Duration(seconds: 2),
}) async {
  for (final server in servers) {
    InternetAddress target;
    try {
      final resolved = await InternetAddress.lookup(
        server.host,
        type: InternetAddressType.IPv4,
      );
      if (resolved.isEmpty) continue;
      target = resolved.first;
    } catch (_) {
      continue;
    }
    final (:packet, :txId) = buildStunBindingRequest();
    final completer = Completer<PublicUdpEndpoint?>();
    late final StreamSubscription<RawSocketEvent> sub;
    sub = udp.listen((event) {
      if (event != RawSocketEvent.read) return;
      while (true) {
        final dg = udp.receive();
        if (dg == null) break;
        final parsed = parseStunBindingResponse(dg.data, txId);
        if (parsed != null && !completer.isCompleted) {
          completer.complete(parsed);
        }
      }
    });
    try {
      udp.send(packet, target, server.port);
      final found = await completer.future.timeout(
        timeout,
        onTimeout: () => null,
      );
      if (found != null) return found;
    } finally {
      await sub.cancel();
    }
  }
  return null;
}
