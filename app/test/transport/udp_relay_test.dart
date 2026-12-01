import 'dart:typed_data';

import 'package:app/data/transport/udp_relay.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'derives deterministic 16-byte roomId and wraps/unwraps relay datagrams',
    () async {
      final hostEpk = Uint8List.fromList(List<int>.generate(32, (i) => i));
      final roomA = await deriveRelayRoomId(hostEpk);
      final roomB = await deriveRelayRoomId(hostEpk);
      expect(roomA.length, relayRoomLen);
      expect(roomA, equals(roomB));

      final reg = buildRelayRegister(roomA);
      expect(reg.length, relayEnvelopeLen);
      expect(reg[0], pktRelayRegister);
      expect(reg.sublist(1), equals(roomA));

      final inner = Uint8List.fromList([0x03, 1, 2, 3, 4, 5]);
      final wrapped = wrapRelayData(roomA, inner);
      expect(wrapped[0], pktRelayData);
      final unwrapped = unwrapRelayData(wrapped);
      expect(unwrapped, isNotNull);
      expect(unwrapped!.roomId, equals(roomA));
      expect(unwrapped.inner, equals(inner));

      // Reject short or wrong-type packets.
      expect(unwrapRelayData(reg), isNull);
      expect(unwrapRelayData(Uint8List(relayEnvelopeLen)), isNull);
    },
  );
}
