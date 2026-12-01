import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

import 'package:cryptography/cryptography.dart';

const int pktSessionTicket = 0x0e;
const int pktHandshake0Rtt = 0x0f;
const int pktHandshake0RttResp = 0x10;

const int quicTicketIdLen = 16;
const int quicTicketPskLen = 32;
const int quicTicketPayloadLen = quicTicketIdLen + quicTicketPskLen + 8;

final Uint8List _zeroRttInfo = utf8.encode('baya-0rtt-v1');
final _aead = Chacha20.poly1305Aead();
final _hkdf = Hkdf(hmac: Hmac.sha256(), outputLength: 64);

/// Cached single-use 0-RTT session ticket issued by a Baya Host.
class QuicSessionTicket {
  const QuicSessionTicket({
    required this.id,
    required this.psk,
    required this.expiresAtMs,
  });

  final Uint8List id;
  final Uint8List psk;
  final int expiresAtMs;

  bool isValidAt(int nowMs) => expiresAtMs > nowMs + 5000;
}

/// In-memory per-host cache of the latest single-use 0-RTT resumption ticket.
abstract final class QuicTicketCache {
  static final _tickets = <String, QuicSessionTicket>{};

  static void put(String hostKey, QuicSessionTicket ticket) {
    _tickets[hostKey] = ticket;
  }

  /// Takes (consumes) the ticket for [hostKey] if valid, ensuring single-use.
  static QuicSessionTicket? take(String hostKey, [int? nowMs]) {
    final t = _tickets.remove(hostKey);
    if (t == null) return null;
    final now = nowMs ?? DateTime.now().millisecondsSinceEpoch;
    return t.isValidAt(now) ? t : null;
  }

  static void clear() => _tickets.clear();
}

QuicSessionTicket? decodeTicketPayload(Uint8List payload) {
  if (payload.length != quicTicketPayloadLen) return null;
  final id = Uint8List.fromList(payload.sublist(0, quicTicketIdLen));
  final psk = Uint8List.fromList(
    payload.sublist(quicTicketIdLen, quicTicketIdLen + quicTicketPskLen),
  );
  final bd = ByteData.sublistView(payload);
  final hi = bd.getUint32(quicTicketIdLen + quicTicketPskLen);
  final lo = bd.getUint32(quicTicketIdLen + quicTicketPskLen + 4);
  final expiresAtMs = (hi * 0x100000000) + lo;
  return QuicSessionTicket(id: id, psk: psk, expiresAtMs: expiresAtMs);
}

Uint8List _randomBytes(int length) {
  final rng = Random.secure();
  final out = Uint8List(length);
  for (var i = 0; i < length; i++) {
    out[i] = rng.nextInt(256);
  }
  return out;
}

/// Builds a `PKT_HANDSHAKE_0RTT` datagram (97 bytes) matching Host's `verifyZeroRttInit`.
Future<({Uint8List packet, Uint8List clientNonce})> buildZeroRttInit({
  required int connId,
  required QuicSessionTicket ticket,
  required Uint8List phonePubKey,
}) async {
  final nonce = _randomBytes(12);
  final clientNonce = _randomBytes(16);
  final header = Uint8List(33);
  final hbd = ByteData.sublistView(header);
  header[0] = pktHandshake0Rtt;
  hbd.setUint32(1, connId & 0xffffffff);
  header.setRange(5, 21, ticket.id);
  header.setRange(21, 33, nonce);

  final plain = Uint8List(48);
  plain.setRange(0, 32, phonePubKey);
  plain.setRange(32, 48, clientNonce);

  final box = await _aead.encrypt(
    plain,
    secretKey: SecretKey(ticket.psk),
    nonce: nonce,
    aad: header,
  );
  final packet = Uint8List(header.length + box.cipherText.length + 16);
  packet.setRange(0, header.length, header);
  packet.setRange(
    header.length,
    header.length + box.cipherText.length,
    box.cipherText,
  );
  packet.setRange(packet.length - 16, packet.length, box.mac.bytes);
  return (packet: packet, clientNonce: clientNonce);
}

/// Verifies `PKT_HANDSHAKE_0RTT_RESP` (49 bytes) and returns `serverNonce` (16B).
Future<Uint8List?> openZeroRttResp({
  required int connId,
  required Uint8List psk,
  required Uint8List datagram,
}) async {
  if (datagram.length != 49 || datagram[0] != pktHandshake0RttResp) return null;
  final bd = ByteData.sublistView(datagram);
  if (bd.getUint32(1) != (connId & 0xffffffff)) return null;
  final header = Uint8List.sublistView(datagram, 0, 17);
  final nonce = Uint8List.sublistView(datagram, 5, 17);

  try {
    final ct = Uint8List.sublistView(datagram, 17, 33);
    final tag = Uint8List.sublistView(datagram, 33, 49);
    final plain = await _aead.decrypt(
      SecretBox(ct, nonce: nonce, mac: Mac(tag)),
      secretKey: SecretKey(psk),
      aad: header,
    );
    return plain.length == 16 ? Uint8List.fromList(plain) : null;
  } catch (_) {
    return null;
  }
}

/// Derives directional keys matching Host's `deriveZeroRttKeys`:
/// `serverSendKey` = `clientRecvKey` (bytes 0..32), `serverRecvKey` = `clientSendKey` (32..64).
Future<({Uint8List sendKey, Uint8List recvKey})> deriveZeroRttClientKeys({
  required Uint8List psk,
  required Uint8List clientNonce,
  required Uint8List serverNonce,
}) async {
  final salt = Uint8List(32);
  salt.setRange(0, 16, clientNonce);
  salt.setRange(16, 32, serverNonce);
  final out = await _hkdf.deriveKey(
    secretKey: SecretKey(psk),
    nonce: salt,
    info: _zeroRttInfo,
  );
  final bytes = Uint8List.fromList(await out.extractBytes());
  return (
    recvKey: Uint8List.fromList(bytes.sublist(0, 32)),
    sendKey: Uint8List.fromList(bytes.sublist(32, 64)),
  );
}
