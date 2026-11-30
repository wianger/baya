import 'dart:typed_data';

import 'package:app/data/transport/ml_kem_768.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test(
    'ML-KEM-768 KeyGen -> Encaps -> Decaps recovers identical 32-byte secret',
    () {
      final kp = mlKem768KeyGen();
      expect(kp.encapsulationKey.length, mlKem768PublicKeyLength);
      expect(kp.decapsulationKey.length, mlKem768SecretKeyLength);

      final enc = mlKem768Encapsulate(kp.encapsulationKey);
      expect(enc.ciphertext.length, mlKem768CiphertextLength);
      expect(enc.sharedSecret.length, mlKem768SharedSecretLength);

      final dec = mlKem768Decapsulate(kp.decapsulationKey, enc.ciphertext);
      expect(dec, enc.sharedSecret);
    },
  );

  test(
    'ML-KEM-768 Decaps performs implicit rejection on tampered ciphertext',
    () {
      final kp = mlKem768KeyGen();
      final enc = mlKem768Encapsulate(kp.encapsulationKey);
      final tampered = Uint8List.fromList(enc.ciphertext);
      tampered[0] ^= 0x01;

      final rejected = mlKem768Decapsulate(kp.decapsulationKey, tampered);
      expect(rejected.length, mlKem768SharedSecretLength);
      expect(rejected, isNot(equals(enc.sharedSecret)));
    },
  );
}
