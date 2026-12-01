import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:app/data/transport/host_socket.dart';
import 'package:app/data/transport/ml_kem_768.dart';
import 'package:app/data/transport/noise.dart';
import 'package:flutter_test/flutter_test.dart';

List<int> _hex(String value) => [
  for (var i = 0; i < value.length; i += 2)
    int.parse(value.substring(i, i + 2), radix: 16),
];

String _toHex(List<int> bytes) =>
    bytes.map((b) => b.toRadixString(16).padLeft(2, '0')).join();

Map<String, dynamic> _contract(String name) =>
    jsonDecode(File('../.orchestration/contracts/$name').readAsStringSync())
        as Map<String, dynamic>;

void main() {
  test('matches the cacophony IK vector: handshake and transport', () async {
    final v = _contract('noise_ik_vector.json');
    final initiator = await NoiseInitiator.create(
      prologue: _hex(v['init_prologue'] as String),
      staticKey: await x25519KeyPair(_hex(v['init_static'] as String)),
      remoteStatic: _hex(v['init_remote_static'] as String),
      ephemeral: await x25519KeyPair(_hex(v['init_ephemeral'] as String)),
    );
    final messages = (v['messages'] as List).cast<Map<String, dynamic>>();
    final first = await initiator.writeMessage(
      _hex(messages[0]['payload'] as String),
    );
    expect(_toHex(first), messages[0]['ciphertext']);
    final (payload, session) = await initiator.readMessage(
      _hex(messages[1]['ciphertext'] as String),
    );
    expect(_toHex(payload), messages[1]['payload']);
    expect(_toHex(session.handshakeHash), v['handshake_hash']);
    // The initiator sends the even transport messages, receives the odd ones.
    for (var i = 2; i < messages.length; i++) {
      final m = messages[i];
      if (i.isEven) {
        expect(
          _toHex(
            await session.send.encrypt(const [], _hex(m['payload'] as String)),
          ),
          m['ciphertext'],
        );
      } else {
        expect(
          _toHex(
            await session.receive.decrypt(
              const [],
              _hex(m['ciphertext'] as String),
            ),
          ),
          m['payload'],
        );
      }
    }
  });

  test('reproduces the Baya handshake the host expects', () async {
    final v = _contract('noise_baya_vector.json');
    final seed = base64.decode(v['phone_ed25519_seed'] as String);
    expect(
      base64.encode(
        x25519PublicFromEd25519(
          base64.decode(v['host_ed25519_public'] as String),
        ),
      ),
      v['host_x25519_public'],
    );
    final initiator = await NoiseInitiator.create(
      prologue: noisePrologue,
      staticKey: await x25519KeyPair(await x25519FromEd25519Seed(seed)),
      remoteStatic: x25519PublicFromEd25519(
        base64.decode(v['host_ed25519_public'] as String),
      ),
      ephemeral: await x25519KeyPair(
        base64.decode(v['phone_ephemeral'] as String),
      ),
    );
    final hello = await initiator.writeMessage(
      utf8.encode(v['hello'] as String),
    );
    expect(base64.encode(hello), v['message1']);
    final (_, session) = await initiator.readMessage(
      base64.decode(v['message2'] as String),
    );
    expect(base64.encode(session.handshakeHash), v['handshake_hash']);
    final frames = await sealMessage(
      session.send,
      utf8.encode(v['request'] as String),
    );
    expect(base64.encode(frames.single), v['request_frame']);
    final reader = MessageReader();
    final reply = await reader.read(
      session.receive,
      base64.decode(v['response_frame'] as String),
    );
    expect(utf8.decode(reply! as List<int>), v['response']);
    // A data frame the host sealed next: the same layout on both sides.
    final frame = await reader.read(
      session.receive,
      base64.decode(v['data_frame'] as String),
    ) as DataFrame;
    expect(frame.stream, v['data_stream']);
    expect(frame.offset, v['data_offset']);
    expect(frame.bytes, base64.decode(v['data_bytes'] as String));
  });

  test('large messages are split into pieces and reassembled', () async {
    final a = CipherState()..initialize(List.filled(32, 1));
    final b = CipherState()..initialize(List.filled(32, 1));
    final big = List.filled(maxPiece * 2 + 5, 9);
    final frames = await sealMessage(a, big, compress: false);
    expect(frames, hasLength(3));
    final reader = MessageReader();
    expect(await reader.read(b, frames[0]), isNull);
    expect(await reader.read(b, frames[1]), isNull);
    expect(await reader.read(b, frames[2]), big);
  });

  test('a tampered or replayed frame is rejected', () async {
    final a = CipherState()..initialize(List.filled(32, 2));
    final b = CipherState()..initialize(List.filled(32, 2));
    final frame = (await sealMessage(a, [1, 2, 3])).single;
    final tampered = [...frame]..[3] ^= 1;
    await expectLater(
      MessageReader().read(b, tampered),
      throwsA(isA<NoiseException>()),
    );
    final c = CipherState()..initialize(List.filled(32, 2));
    await MessageReader().read(c, frame);
    await expectLater(
      MessageReader().read(c, frame),
      throwsA(isA<NoiseException>()),
    );
  });

  test(
    'matches cross-language Node 26 Noise_IKpq + FIPS 203 ML-KEM-768 vector',
    () async {
      final v = _contract('noise_ikpq_vector.json');
      final d = Uint8List.fromList(
        base64.decode(v['ml_kem_768_seed_d'] as String),
      );
      final z = Uint8List.fromList(
        base64.decode(v['ml_kem_768_seed_z'] as String),
      );
      final kp = mlKem768KeyGen(d: d, z: z);
      expect(base64.encode(kp.encapsulationKey), v['ml_kem_768_ek']);

      final ct = Uint8List.fromList(
        base64.decode(v['ml_kem_768_ct'] as String),
      );
      final ss = mlKem768Decapsulate(kp.decapsulationKey, ct);
      expect(base64.encode(ss), v['ml_kem_768_ss']);

      // FIPS 203 implicit rejection: a tampered ciphertext produces a different
      // deterministic 32-byte key without throwing.
      final badCt = Uint8List.fromList(ct)..[0] ^= 0xff;
      final rejected = mlKem768Decapsulate(kp.decapsulationKey, badCt);
      expect(rejected, hasLength(32));
      expect(base64.encode(rejected), isNot(v['ml_kem_768_ss']));
      expect(
        mlKem768Decapsulate(kp.decapsulationKey, badCt),
        orderedEquals(rejected),
      );

      // Full Noise_IKpq handshake matches Node 26 transcript and ciphertext.
      final initiator = await NoiseInitiator.create(
        prologue: ascii.encode(v['prologue'] as String),
        staticKey: await x25519KeyPair(
          await x25519FromEd25519Seed(
            base64.decode(v['phone_ed25519_seed'] as String),
          ),
        ),
        remoteStatic: base64.decode(v['host_x25519_public'] as String),
        ephemeral: await x25519KeyPair(
          base64.decode(v['phone_ephemeral'] as String),
        ),
      );
      final msg1 = await initiator.writeMessage(
        utf8.encode(jsonEncode({'pqEk': v['ml_kem_768_ek']})),
      );
      expect(base64.encode(msg1), v['message1']);
      final (_, session) = await initiator.readMessage(
        base64.decode(v['message2'] as String),
        decapsulatePq: (replyBytes) {
          final parsed =
              jsonDecode(utf8.decode(replyBytes)) as Map<String, dynamic>;
          return mlKem768Decapsulate(
            kp.decapsulationKey,
            Uint8List.fromList(base64.decode(parsed['pqCt'] as String)),
          );
        },
      );
      expect(session.postQuantum, isTrue);
      expect(base64.encode(session.handshakeHash), v['handshake_hash']);
      final sealed = await session.send.encrypt(
        const [],
        base64.decode(v['sample_plaintext'] as String),
      );
      expect(base64.encode(sealed), v['sample_ciphertext_i2r']);
    },
  );
}
