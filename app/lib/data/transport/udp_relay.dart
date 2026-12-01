// Zero-trust, stateless BayaQUIC UDP relay envelope (mirror of
// host/src/transport/udp_relay.ts) for Symmetric NAT fallback.
//
// The relay server sees only an opaque 16-byte roomId and opaque Noise_IKpq
// encrypted BayaQUIC datagrams.

import 'dart:convert';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';

const int pktRelayRegister = 0x0b;
const int pktRelayAck = 0x0c;
const int pktRelayData = 0x0d;

const int relayRoomLen = 16;
const int relayEnvelopeLen = 1 + relayRoomLen; // 17 bytes

/// Derives the 16-byte opaque rendezvous room ID from a host's 32-byte
/// Ed25519 public key: `SHA-256("baya-relay-v1:" || hostEpk)[0..16]`.
Future<Uint8List> deriveRelayRoomId(List<int> hostEd25519PublicKey) async {
  final prefix = utf8.encode('baya-relay-v1:');
  final input = Uint8List(prefix.length + hostEd25519PublicKey.length)
    ..setAll(0, prefix)
    ..setAll(prefix.length, hostEd25519PublicKey);
  final digest = await Sha256().hash(input);
  return Uint8List.fromList(digest.bytes.sublist(0, relayRoomLen));
}

Uint8List buildRelayRegister(Uint8List roomId) {
  if (roomId.length != relayRoomLen) {
    throw RangeError.value(roomId.length, 'roomId', 'must be 16 bytes');
  }
  final out = Uint8List(relayEnvelopeLen);
  out[0] = pktRelayRegister;
  out.setAll(1, roomId);
  return out;
}

Uint8List wrapRelayData(Uint8List roomId, Uint8List innerPacket) {
  if (roomId.length != relayRoomLen) {
    throw RangeError.value(roomId.length, 'roomId', 'must be 16 bytes');
  }
  final out = Uint8List(relayEnvelopeLen + innerPacket.length);
  out[0] = pktRelayData;
  out.setAll(1, roomId);
  out.setAll(relayEnvelopeLen, innerPacket);
  return out;
}

({Uint8List roomId, Uint8List inner})? unwrapRelayData(Uint8List datagram) {
  if (datagram.length <= relayEnvelopeLen || datagram[0] != pktRelayData) {
    return null;
  }
  return (
    roomId: Uint8List.sublistView(datagram, 1, relayEnvelopeLen),
    inner: Uint8List.sublistView(datagram, relayEnvelopeLen),
  );
}
