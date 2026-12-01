import 'dart:typed_data';

import 'package:app/data/transport/stun.dart';
import 'package:flutter_test/flutter_test.dart';

Uint8List _fakeStunResponse(Uint8List txId, List<int> ipOctets, int port) {
  final ipNum =
      ((ipOctets[0] << 24) |
          (ipOctets[1] << 16) |
          (ipOctets[2] << 8) |
          ipOctets[3]) ^
      stunMagicCookie;
  final xPort = port ^ (stunMagicCookie >> 16);
  final resp = Uint8List(32);
  final view = ByteData.sublistView(resp);
  view.setUint16(0, 0x0101);
  view.setUint16(2, 12);
  view.setUint32(4, stunMagicCookie);
  resp.setRange(8, 20, txId);
  view.setUint16(20, 0x0020);
  view.setUint16(22, 8);
  resp[24] = 0;
  resp[25] = 0x01;
  view.setUint16(26, xPort);
  view.setUint32(28, ipNum & 0xffffffff);
  return resp;
}

void main() {
  test('builds and parses RFC 5389 STUN XOR-MAPPED-ADDRESS responses', () {
    final (:packet, :txId) = buildStunBindingRequest();
    expect(packet.length, 20);
    expect(ByteData.sublistView(packet).getUint32(4), stunMagicCookie);

    final resp = _fakeStunResponse(txId, [203, 0, 113, 9], 54321);
    expect(
      parseStunBindingResponse(resp, txId),
      const PublicUdpEndpoint(address: '203.0.113.9', port: 54321),
    );
    expect(
      parseStunBindingResponse(resp, Uint8List.fromList(List.filled(12, 0xaa))),
      isNull,
    );
  });
}
