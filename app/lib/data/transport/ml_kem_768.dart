// Pure-Dart FIPS 203 ML-KEM-768 (Module-Lattice-Based Key-Encapsulation
// Mechanism) with self-contained FIPS 202 Keccak-f[1600] (SHA3-256, SHA3-512,
// SHAKE128, SHAKE256).
//
// Interoperates byte-for-byte with Node.js 24/26 native `node:crypto`
// `ml-kem-768` (`generateKeyPairSync`, `encapsulate`, `decapsulate`) for
// Baya's hybrid post-quantum `Noise_IKpq` handshake.

import 'dart:math';
import 'dart:typed_data';

const int mlKem768PublicKeyLength = 1184;
const int mlKem768SecretKeyLength = 2400;
const int mlKem768CiphertextLength = 1088;
const int mlKem768SharedSecretLength = 32;

const int _n = 256;
const int _q = 3329;
const int _k = 3;
const int _du = 10;
const int _dv = 4;

/// A FIPS 203 ML-KEM-768 key pair (`encapsulationKey` = 1184B, `decapsulationKey` = 2400B).
class MlKem768KeyPair {
  const MlKem768KeyPair({
    required this.encapsulationKey,
    required this.decapsulationKey,
  });

  final Uint8List encapsulationKey;
  final Uint8List decapsulationKey;
}

/// Result of ML-KEM-768 encapsulation (`ciphertext` = 1088B, `sharedSecret` = 32B).
class MlKem768Encapsulation {
  const MlKem768Encapsulation({
    required this.ciphertext,
    required this.sharedSecret,
  });

  final Uint8List ciphertext;
  final Uint8List sharedSecret;
}

/// Generates a fresh ML-KEM-768 key pair using [Random.secure] (or optional
/// deterministic 32-byte [d] and [z] seeds for KAT verification).
MlKem768KeyPair mlKem768KeyGen({Uint8List? d, Uint8List? z}) {
  final rng = Random.secure();
  final seedD =
      d ?? Uint8List.fromList(List.generate(32, (_) => rng.nextInt(256)));
  final seedZ =
      z ?? Uint8List.fromList(List.generate(32, (_) => rng.nextInt(256)));
  if (seedD.length != 32 || seedZ.length != 32) {
    throw ArgumentError('ML-KEM-768 seeds must be 32 bytes.');
  }
  final (ekPke, dkPke) = _kpkeKeyGen(seedD);
  final hEk = _sha3_256(ekPke);
  final dk = Uint8List(mlKem768SecretKeyLength);
  dk.setRange(0, dkPke.length, dkPke);
  dk.setRange(dkPke.length, dkPke.length + ekPke.length, ekPke);
  dk.setRange(
    dkPke.length + ekPke.length,
    dkPke.length + ekPke.length + 32,
    hEk,
  );
  dk.setRange(dkPke.length + ekPke.length + 32, mlKem768SecretKeyLength, seedZ);
  return MlKem768KeyPair(encapsulationKey: ekPke, decapsulationKey: dk);
}

/// FIPS 203 Algorithm 20: ML-KEM.Encaps(ek).
MlKem768Encapsulation mlKem768Encapsulate(Uint8List ek, {Uint8List? m}) {
  if (ek.length != mlKem768PublicKeyLength) {
    throw ArgumentError('Invalid ML-KEM-768 encapsulation key length.');
  }
  // Input validation (FIPS 203 §7.2): ensure every decoded 12-bit coeff < q.
  for (var i = 0; i < _k; i++) {
    final slice = ek.sublist(i * 384, (i + 1) * 384);
    final poly = _byteDecode12(slice);
    for (var j = 0; j < _n; j++) {
      if (poly[j] >= _q) {
        throw ArgumentError(
          'Invalid ML-KEM-768 encapsulation key coefficient.',
        );
      }
    }
  }
  final rng = Random.secure();
  final msg =
      m ?? Uint8List.fromList(List.generate(32, (_) => rng.nextInt(256)));
  if (msg.length != 32) throw ArgumentError('Seed m must be 32 bytes.');
  final gIn = Uint8List(64)
    ..setRange(0, 32, msg)
    ..setRange(32, 64, _sha3_256(ek));
  final gOut = _sha3_512(gIn);
  final shared = Uint8List.fromList(gOut.sublist(0, 32));
  final r = Uint8List.fromList(gOut.sublist(32, 64));
  final ct = _kpkeEncrypt(ek, msg, r);
  return MlKem768Encapsulation(ciphertext: ct, sharedSecret: shared);
}

/// FIPS 203 Algorithm 21: ML-KEM.Decaps(dk, c).
Uint8List mlKem768Decapsulate(Uint8List dk, Uint8List ciphertext) {
  if (dk.length != mlKem768SecretKeyLength) {
    throw ArgumentError('Invalid ML-KEM-768 decapsulation key length.');
  }
  if (ciphertext.length != mlKem768CiphertextLength) {
    throw ArgumentError('Invalid ML-KEM-768 ciphertext length.');
  }
  const dkPkeLen = 384 * _k;
  final dkPke = dk.sublist(0, dkPkeLen);
  final ekPke = dk.sublist(dkPkeLen, dkPkeLen + mlKem768PublicKeyLength);
  final hEk = dk.sublist(
    dkPkeLen + mlKem768PublicKeyLength,
    dkPkeLen + mlKem768PublicKeyLength + 32,
  );
  final z = dk.sublist(
    dkPkeLen + mlKem768PublicKeyLength + 32,
    mlKem768SecretKeyLength,
  );

  final mPrime = _kpkeDecrypt(dkPke, ciphertext);
  final gIn = Uint8List(64)
    ..setRange(0, 32, mPrime)
    ..setRange(32, 64, hEk);
  final gOut = _sha3_512(gIn);
  final kPrime = gOut.sublist(0, 32);
  final rPrime = Uint8List.fromList(gOut.sublist(32, 64));

  final jIn = Uint8List(32 + ciphertext.length)
    ..setRange(0, 32, z)
    ..setRange(32, 32 + ciphertext.length, ciphertext);
  final kBar = _shake256(jIn, 32);
  final cPrime = _kpkeEncrypt(ekPke, mPrime, rPrime);

  // Constant-time comparison between ciphertext and re-encrypted cPrime.
  var diff = 0;
  for (var i = 0; i < ciphertext.length; i++) {
    diff |= ciphertext[i] ^ cPrime[i];
  }
  final mask = ((diff | -diff) >> 31) & 0xFF; // 0x00 if equal, 0xFF if diff
  final out = Uint8List(32);
  for (var i = 0; i < 32; i++) {
    out[i] = (kPrime[i] & ~mask) | (kBar[i] & mask);
  }
  return out;
}

// ── K-PKE (FIPS 203 Algorithms 13, 14, 15) ───────────────────────────────────

(Uint8List, Uint8List) _kpkeKeyGen(Uint8List d) {
  final gIn = Uint8List(33)
    ..setRange(0, 32, d)
    ..[32] = _k;
  final gOut = _sha3_512(gIn);
  final rho = gOut.sublist(0, 32);
  final sigma = gOut.sublist(32, 64);

  final aHat = List.generate(
    _k,
    (i) => List.generate(_k, (j) => _sampleNtt(rho, j, i)),
  );
  var nonce = 0;
  final sHat = List.generate(
    _k,
    (_) => _ntt(_samplePolyCbd2(_prf2(sigma, nonce++))),
  );
  final eHat = List.generate(
    _k,
    (_) => _ntt(_samplePolyCbd2(_prf2(sigma, nonce++))),
  );

  final tHat = List.generate(_k, (i) {
    final acc = Int32List(_n);
    for (var j = 0; j < _k; j++) {
      _polyAddAssign(acc, _multiplyNtts(aHat[i][j], sHat[j]));
    }
    _polyAddAssign(acc, eHat[i]);
    return acc;
  });

  final ek = Uint8List(mlKem768PublicKeyLength);
  for (var i = 0; i < _k; i++) {
    ek.setRange(i * 384, (i + 1) * 384, _byteEncode12(tHat[i]));
  }
  ek.setRange(384 * _k, mlKem768PublicKeyLength, rho);

  final dk = Uint8List(384 * _k);
  for (var i = 0; i < _k; i++) {
    dk.setRange(i * 384, (i + 1) * 384, _byteEncode12(sHat[i]));
  }
  return (ek, dk);
}

Uint8List _kpkeEncrypt(Uint8List ek, Uint8List m, Uint8List r) {
  final tHat = List.generate(
    _k,
    (i) => _byteDecode12(ek.sublist(i * 384, (i + 1) * 384)),
  );
  final rho = ek.sublist(384 * _k, mlKem768PublicKeyLength);

  // Transposed matrix A^T[i][j] = SampleNTT(XOF(rho, i, j)).
  final aTHat = List.generate(
    _k,
    (i) => List.generate(_k, (j) => _sampleNtt(rho, i, j)),
  );
  var nonce = 0;
  final yHat = List.generate(
    _k,
    (_) => _ntt(_samplePolyCbd2(_prf2(r, nonce++))),
  );
  final e1 = List.generate(_k, (_) => _samplePolyCbd2(_prf2(r, nonce++)));
  final e2 = _samplePolyCbd2(_prf2(r, nonce++));

  final u = List.generate(_k, (i) {
    final acc = Int32List(_n);
    for (var j = 0; j < _k; j++) {
      _polyAddAssign(acc, _multiplyNtts(aTHat[i][j], yHat[j]));
    }
    final inv = _invNtt(acc);
    _polyAddAssign(inv, e1[i]);
    return inv;
  });

  final mu = Int32List(_n);
  for (var i = 0; i < _n; i++) {
    final bit = (m[i >> 3] >> (i & 7)) & 1;
    mu[i] = bit == 1 ? ((_q + 1) >> 1) : 0; // Decompress_1(bit) = 1665
  }

  final vAcc = Int32List(_n);
  for (var i = 0; i < _k; i++) {
    _polyAddAssign(vAcc, _multiplyNtts(tHat[i], yHat[i]));
  }
  final v = _invNtt(vAcc);
  _polyAddAssign(v, e2);
  _polyAddAssign(v, mu);

  final out = Uint8List(mlKem768CiphertextLength);
  for (var i = 0; i < _k; i++) {
    final c = Int32List(_n);
    for (var j = 0; j < _n; j++) {
      c[j] = _compress(u[i][j], _du);
    }
    out.setRange(i * 320, (i + 1) * 320, _byteEncode(c, _du));
  }
  final cv = Int32List(_n);
  for (var j = 0; j < _n; j++) {
    cv[j] = _compress(v[j], _dv);
  }
  out.setRange(320 * _k, mlKem768CiphertextLength, _byteEncode(cv, _dv));
  return out;
}

Uint8List _kpkeDecrypt(Uint8List dkPke, Uint8List ct) {
  final u = List.generate(_k, (i) {
    final dec = _byteDecode(ct.sublist(i * 320, (i + 1) * 320), _du);
    for (var j = 0; j < _n; j++) {
      dec[j] = _decompress(dec[j], _du);
    }
    return dec;
  });
  final v = _byteDecode(ct.sublist(320 * _k, mlKem768CiphertextLength), _dv);
  for (var j = 0; j < _n; j++) {
    v[j] = _decompress(v[j], _dv);
  }
  final sHat = List.generate(
    _k,
    (i) => _byteDecode12(dkPke.sublist(i * 384, (i + 1) * 384)),
  );

  final acc = Int32List(_n);
  for (var i = 0; i < _k; i++) {
    _polyAddAssign(acc, _multiplyNtts(sHat[i], _ntt(u[i])));
  }
  final sTu = _invNtt(acc);

  final m = Uint8List(32);
  for (var i = 0; i < _n; i++) {
    var w = v[i] - sTu[i];
    if (w < 0) w += _q;
    final bit = _compress(w, 1);
    if (bit == 1) m[i >> 3] |= 1 << (i & 7);
  }
  return m;
}

// ── NTT & Polynomial Arithmetic (FIPS 203 §4.3) ──────────────────────────────

final Int32List _zetas = _buildZetas();
final Int32List _gammas = _buildGammas();

int _bitRev7(int x) {
  var r = 0;
  for (var i = 0; i < 7; i++) {
    r = (r << 1) | ((x >> i) & 1);
  }
  return r;
}

int _powMod(int base, int exp) {
  var res = 1;
  var b = base % _q;
  var e = exp;
  while (e > 0) {
    if ((e & 1) == 1) res = (res * b) % _q;
    b = (b * b) % _q;
    e >>= 1;
  }
  return res;
}

Int32List _buildZetas() {
  final out = Int32List(128);
  for (var i = 0; i < 128; i++) {
    out[i] = _powMod(17, _bitRev7(i));
  }
  return out;
}

Int32List _buildGammas() {
  final out = Int32List(128);
  for (var i = 0; i < 128; i++) {
    out[i] = _powMod(17, 2 * _bitRev7(i) + 1);
  }
  return out;
}

Int32List _ntt(Int32List input) {
  final f = Int32List.fromList(input);
  var i = 1;
  for (var len = 128; len >= 2; len >>= 1) {
    for (var start = 0; start < _n; start += 2 * len) {
      final zeta = _zetas[i++];
      for (var j = start; j < start + len; j++) {
        final t = (zeta * f[j + len]) % _q;
        var a = f[j] - t;
        if (a < 0) a += _q;
        var b = f[j] + t;
        if (b >= _q) b -= _q;
        f[j + len] = a;
        f[j] = b;
      }
    }
  }
  return f;
}

Int32List _invNtt(Int32List input) {
  final f = Int32List.fromList(input);
  var i = 127;
  for (var len = 2; len <= 128; len <<= 1) {
    for (var start = 0; start < _n; start += 2 * len) {
      final zeta = _zetas[i--];
      for (var j = start; j < start + len; j++) {
        final t = f[j];
        var sum = t + f[j + len];
        if (sum >= _q) sum -= _q;
        f[j] = sum;
        var diff = f[j + len] - t;
        if (diff < 0) diff += _q;
        f[j + len] = (zeta * diff) % _q;
      }
    }
  }
  // 128^-1 mod 3329 = 3303.
  for (var j = 0; j < _n; j++) {
    f[j] = (f[j] * 3303) % _q;
  }
  return f;
}

Int32List _multiplyNtts(Int32List f, Int32List g) {
  final h = Int32List(_n);
  for (var i = 0; i < 128; i++) {
    final a0 = f[2 * i];
    final a1 = f[2 * i + 1];
    final b0 = g[2 * i];
    final b1 = g[2 * i + 1];
    final gamma = _gammas[i];
    h[2 * i] = (a0 * b0 + ((a1 * b1) % _q) * gamma) % _q;
    h[2 * i + 1] = (a0 * b1 + a1 * b0) % _q;
  }
  return h;
}

void _polyAddAssign(Int32List a, Int32List b) {
  for (var i = 0; i < _n; i++) {
    var s = a[i] + b[i];
    if (s >= _q) s -= _q;
    a[i] = s;
  }
}

int _compress(int x, int d) {
  final mask = (1 << d) - 1;
  return (((x << d) + (_q >> 1)) ~/ _q) & mask;
}

int _decompress(int y, int d) => (y * _q + (1 << (d - 1))) >> d;

// ── Sampling & Bit Packing (FIPS 203 §4.2) ───────────────────────────────────

Int32List _sampleNtt(Uint8List rho, int b1, int b2) {
  final seed = Uint8List(34)
    ..setRange(0, 32, rho)
    ..[32] = b1
    ..[33] = b2;
  // 5 blocks of SHAKE128 (840 bytes) is plenty for > 99.999999% of polynomials;
  // fall back to 1680 bytes if ever needed.
  var stream = _shake128(seed, 840);
  final a = Int32List(_n);
  var i = 0;
  var j = 0;
  while (j < _n) {
    if (i + 3 > stream.length) {
      stream = _shake128(seed, stream.length * 2);
    }
    final d1 = stream[i] | ((stream[i + 1] & 0x0F) << 8);
    final d2 = (stream[i + 1] >> 4) | (stream[i + 2] << 4);
    i += 3;
    if (d1 < _q) a[j++] = d1;
    if (d2 < _q && j < _n) a[j++] = d2;
  }
  return a;
}

Int32List _samplePolyCbd2(Uint8List bytes) {
  final f = Int32List(_n);
  for (var i = 0; i < _n; i++) {
    final bitOffset = 4 * i;
    final byte = bytes[bitOffset >> 3];
    final nibble = (bitOffset & 4) == 0 ? (byte & 0x0F) : (byte >> 4);
    final x = (nibble & 1) + ((nibble >> 1) & 1);
    final y = ((nibble >> 2) & 1) + ((nibble >> 3) & 1);
    var v = x - y;
    if (v < 0) v += _q;
    f[i] = v;
  }
  return f;
}

Uint8List _prf2(Uint8List sigma, int b) {
  final input = Uint8List(33)
    ..setRange(0, 32, sigma)
    ..[32] = b & 0xFF;
  return _shake256(input, 128);
}

Uint8List _byteEncode12(Int32List f) {
  final out = Uint8List(384);
  for (var i = 0; i < 128; i++) {
    final a = f[2 * i] % _q;
    final b = f[2 * i + 1] % _q;
    out[3 * i] = a & 0xFF;
    out[3 * i + 1] = ((a >> 8) & 0x0F) | ((b & 0x0F) << 4);
    out[3 * i + 2] = (b >> 4) & 0xFF;
  }
  return out;
}

Int32List _byteDecode12(Uint8List b) {
  final out = Int32List(_n);
  for (var i = 0; i < 128; i++) {
    out[2 * i] = b[3 * i] | ((b[3 * i + 1] & 0x0F) << 8);
    out[2 * i + 1] = (b[3 * i + 1] >> 4) | (b[3 * i + 2] << 4);
  }
  return out;
}

Uint8List _byteEncode(Int32List f, int d) {
  final out = Uint8List(32 * d);
  var bitPos = 0;
  for (var i = 0; i < _n; i++) {
    var val = f[i];
    for (var j = 0; j < d; j++) {
      if ((val & 1) == 1) {
        out[bitPos >> 3] |= 1 << (bitPos & 7);
      }
      val >>= 1;
      bitPos++;
    }
  }
  return out;
}

Int32List _byteDecode(Uint8List b, int d) {
  final out = Int32List(_n);
  var bitPos = 0;
  for (var i = 0; i < _n; i++) {
    var val = 0;
    for (var j = 0; j < d; j++) {
      final bit = (b[bitPos >> 3] >> (bitPos & 7)) & 1;
      val |= bit << j;
      bitPos++;
    }
    out[i] = val;
  }
  return out;
}

// ── FIPS 202 Keccak-f[1600] (64-bit lanes on Dart VM) ────────────────────────

const List<int> _rc = [
  0x0000000000000001,
  0x0000000000008082,
  -0x7fffffffffff7f76, // 0x800000000000808a
  -0x7fffffff7fff8000, // 0x8000000080008000
  0x000000000000808b,
  0x0000000080000001,
  -0x7fffffff7fff7f7f, // 0x8000000080008081
  -0x7fffffffffff7ff7, // 0x8000000000008009
  0x000000000000008a,
  0x0000000000000088,
  0x0000000080008009,
  0x000000008000000a,
  0x000000008000808b,
  -0x7fffffffffffff75, // 0x800000000000008b
  -0x7fffffffffff7f77, // 0x8000000000008089
  -0x7fffffffffff7ffd, // 0x8000000000008003
  -0x7fffffffffff7ffe, // 0x8000000000008002
  -0x7fffffffffffff80, // 0x8000000000000080
  0x000000000000800a,
  -0x7fffffff7ffffff6, // 0x800000008000000a
  -0x7fffffff7fff7f7f, // 0x8000000080008081
  -0x7fffffffffff7f80, // 0x8000000000008080
  0x0000000080000001,
  -0x7fffffff7fff7ff8, // 0x8000000080008008
];

const List<int> _rot = [
  1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, //
  27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const List<int> _pi = [
  10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, //
  15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

int _rotl64(int x, int n) => (x << n) | (x >>> (64 - n));

void _keccakF1600(Int64List st) {
  final bc = Int64List(5);
  for (var round = 0; round < 24; round++) {
    // Theta
    for (var i = 0; i < 5; i++) {
      bc[i] = st[i] ^ st[i + 5] ^ st[i + 10] ^ st[i + 15] ^ st[i + 20];
    }
    for (var i = 0; i < 5; i++) {
      final t = bc[(i + 4) % 5] ^ _rotl64(bc[(i + 1) % 5], 1);
      for (var j = 0; j < 25; j += 5) {
        st[j + i] ^= t;
      }
    }
    // Rho + Pi
    var t = st[1];
    for (var i = 0; i < 24; i++) {
      final j = _pi[i];
      final tmp = st[j];
      st[j] = _rotl64(t, _rot[i]);
      t = tmp;
    }
    // Chi
    for (var j = 0; j < 25; j += 5) {
      for (var i = 0; i < 5; i++) {
        bc[i] = st[j + i];
      }
      for (var i = 0; i < 5; i++) {
        st[j + i] ^= (~bc[(i + 1) % 5]) & bc[(i + 2) % 5];
      }
    }
    // Iota
    st[0] ^= _rc[round];
  }
}

Uint8List _keccakSponge(
  Uint8List input,
  int rateBytes,
  int domainSep,
  int outLen,
) {
  final state = Int64List(25);
  final bytes = state.buffer.asUint8List();
  var offset = 0;
  while (offset + rateBytes <= input.length) {
    for (var i = 0; i < rateBytes; i++) {
      bytes[i] ^= input[offset + i];
    }
    _keccakF1600(state);
    offset += rateBytes;
  }
  final rem = input.length - offset;
  for (var i = 0; i < rem; i++) {
    bytes[i] ^= input[offset + i];
  }
  bytes[rem] ^= domainSep;
  bytes[rateBytes - 1] ^= 0x80;
  _keccakF1600(state);

  final out = Uint8List(outLen);
  var outOff = 0;
  while (outOff < outLen) {
    final take = min(rateBytes, outLen - outOff);
    out.setRange(outOff, outOff + take, bytes);
    outOff += take;
    if (outOff < outLen) _keccakF1600(state);
  }
  return out;
}

Uint8List _sha3_256(Uint8List input) => _keccakSponge(input, 136, 0x06, 32);
Uint8List _sha3_512(Uint8List input) => _keccakSponge(input, 72, 0x06, 64);
Uint8List _shake128(Uint8List input, int len) =>
    _keccakSponge(input, 168, 0x1F, len);
Uint8List _shake256(Uint8List input, int len) =>
    _keccakSponge(input, 136, 0x1F, len);
