part of 'quic_socket.dart';

const int _handshakeChunk = 1150;
const int _headerLen = 16;
const int _tagLen = 16;
const int _compressThreshold = 512;
const int _maxMessageBytes = 32 * 1024 * 1024;
const int _maxRecvBufferedChunksPerStream = 512;
const int _maxRecvBufferedBytesTotal = 4 * 1024 * 1024;

/// Bytes sent but not yet acknowledged before file data waits (backpressure).
const int _sendWindow = 4 * 1024 * 1024;

/// A data frame larger than this is split so one call cannot overrun the window.
const int _sendPiece = 16 * 1024;
const Duration _handshakeTimeout = Duration(seconds: 4);
const Duration _zeroRttTimeout = Duration(milliseconds: 900);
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
