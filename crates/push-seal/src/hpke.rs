//! HPKE (RFC 9180), base mode, single shot, for exactly one suite:
//! DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, `ChaCha20Poly1305`. Built on the
//! workspace's own primitives so no second copy of a hash or curve enters
//! the dependency tree; checked against the RFC's test vectors (A.2).

use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use curve25519_dalek::montgomery::MontgomeryPoint;
use sha2::{Digest as _, Sha256};

const KEM_ID: [u8; 2] = 0x0020u16.to_be_bytes();
const KDF_ID: [u8; 2] = 0x0001u16.to_be_bytes();
const AEAD_ID: [u8; 2] = 0x0003u16.to_be_bytes();
const MODE_BASE: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HpkeError {
    /// The Diffie-Hellman output is all zeros: a small-order public key.
    #[error("the public key is of small order")]
    SmallOrder,
    /// The ciphertext does not open: wrong key, or altered.
    #[error("the ciphertext does not open")]
    Open,
}

/// Which suite a label belongs to.
enum Suite {
    Kem,
    Hpke,
}

impl Suite {
    fn id(&self) -> Vec<u8> {
        match self {
            Self::Kem => [b"KEM".as_slice(), &KEM_ID].concat(),
            Self::Hpke => [b"HPKE".as_slice(), &KEM_ID, &KDF_ID, &AEAD_ID].concat(),
        }
    }
}

const BLOCK: usize = 64;

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn labeled_extract(suite: &Suite, salt: &[u8], label: &[u8], ikm: &[u8]) -> [u8; 32] {
    hmac(salt, &[b"HPKE-v1", &suite.id(), label, ikm])
}

/// HKDF-Expand to `len` bytes; `len` is at most 32 here, one block.
fn labeled_expand(suite: &Suite, prk: &[u8; 32], label: &[u8], info: &[u8], len: u16) -> Vec<u8> {
    debug_assert!(len <= 32, "one HKDF block is enough for every use here");
    let labeled = [&len.to_be_bytes()[..], b"HPKE-v1", &suite.id(), label, info].concat();
    hmac(prk, &[&labeled, &[1]])[..usize::from(len)].to_vec()
}

fn to32(bytes: &[u8]) -> [u8; 32] {
    bytes.try_into().expect("expanded to 32 bytes")
}

/// The public key of an X25519 secret key.
#[must_use]
pub fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    MontgomeryPoint::mul_base_clamped(*secret).to_bytes()
}

/// `DeriveKeyPair` (RFC 9180 §7.1.3): a key pair from input keying
/// material.
#[must_use]
pub fn derive_key_pair(ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let prk = labeled_extract(&Suite::Kem, b"", b"dkp_prk", ikm);
    let secret = to32(&labeled_expand(&Suite::Kem, &prk, b"sk", b"", 32));
    (secret, public_key(&secret))
}

fn dh(secret: &[u8; 32], public: &[u8; 32]) -> Result<[u8; 32], HpkeError> {
    let shared = MontgomeryPoint(*public).mul_clamped(*secret).to_bytes();
    if shared == [0; 32] {
        return Err(HpkeError::SmallOrder);
    }
    Ok(shared)
}

fn shared_secret(dh: &[u8; 32], enc: &[u8; 32], recipient: &[u8; 32]) -> [u8; 32] {
    let prk = labeled_extract(&Suite::Kem, b"", b"eae_prk", dh);
    let context = [&enc[..], &recipient[..]].concat();
    to32(&labeled_expand(
        &Suite::Kem,
        &prk,
        b"shared_secret",
        &context,
        32,
    ))
}

/// The AEAD key and base nonce of the base-mode key schedule.
fn key_schedule(shared: &[u8; 32], info: &[u8]) -> ([u8; 32], [u8; 12]) {
    let suite = Suite::Hpke;
    let psk_id_hash = labeled_extract(&suite, b"", b"psk_id_hash", b"");
    let info_hash = labeled_extract(&suite, b"", b"info_hash", info);
    let context = [&[MODE_BASE][..], &psk_id_hash, &info_hash].concat();
    let secret = labeled_extract(&suite, shared, b"secret", b"");
    let key = to32(&labeled_expand(&suite, &secret, b"key", &context, 32));
    let nonce = labeled_expand(&suite, &secret, b"base_nonce", &context, 12)
        .try_into()
        .expect("expanded to 12 bytes");
    (key, nonce)
}

/// Seals `plaintext` to `recipient` with the ephemeral key `ephemeral`
/// (fresh randomness, one per message); the encapsulated key and the
/// ciphertext.
///
/// # Errors
/// `recipient` is of small order.
///
/// # Panics
/// Never: `ChaCha20Poly1305` refuses only plaintexts near 256 GiB.
pub fn seal(
    recipient: &[u8; 32],
    ephemeral: &[u8; 32],
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<([u8; 32], Vec<u8>), HpkeError> {
    let enc = public_key(ephemeral);
    let shared = shared_secret(&dh(ephemeral, recipient)?, &enc, recipient);
    let (key, nonce) = key_schedule(&shared, info);
    let ct = ChaCha20Poly1305::new(&key.into())
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("a ChaCha20Poly1305 plaintext this small always seals");
    Ok((enc, ct))
}

/// Opens what [`seal`] sealed to the public key of `secret`.
///
/// # Errors
/// `enc` is of small order, or the ciphertext does not open.
pub fn open(
    secret: &[u8; 32],
    enc: &[u8; 32],
    info: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, HpkeError> {
    let recipient = public_key(secret);
    let shared = shared_secret(&dh(secret, enc)?, enc, &recipient);
    let (key, nonce) = key_schedule(&shared, info);
    ChaCha20Poly1305::new(&key.into())
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| HpkeError::Open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(text: &str) -> Vec<u8> {
        let text: String = text.split_whitespace().collect();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn unhex32(text: &str) -> [u8; 32] {
        unhex(text).try_into().unwrap()
    }

    // RFC 9180, A.2.1: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256,
    // ChaCha20Poly1305, base mode.
    const INFO: &str = "4f6465206f6e2061204772656369616e2055726e";
    const IKM_E: &str = "909a9b35d3dc4713a5e72a4da274b55d3d3821a37e5d099e74a647db583a904b";
    const PK_EM: &str = "1afa08d3dec047a643885163f1180476fa7ddb54c6a8029ea33f95796bf2ac4a";
    const SK_EM: &str = "f4ec9b33b792c372c1d2c2063507b684ef925b8c75a42dbcbf57d63ccd381600";
    const IKM_R: &str = "1ac01f181fdf9f352797655161c58b75c656a6cc2716dcb66372da835542e1df";
    const PK_RM: &str = "4310ee97d88cc1f088a5576c77ab0cf5c3ac797f3d95139c6c84b5429c59662a";
    const SK_RM: &str = "8057991eef8f1f1af18f4a9491d16a1ce333f695d4db8e38da75975c4478e0fb";
    const SHARED: &str = "0bbe78490412b4bbea4812666f7916932b828bba79942424abb65244930d69a7";
    const KEY: &str = "ad2744de8e17f4ebba575b3f5f5a8fa1f69c2a07f6e7500bc60ca6e3e3ec1c91";
    const NONCE: &str = "5c4d98150661b848853b547f";
    const PT: &str = "4265617574792069732074727574682c20747275746820626561757479";
    const AAD: &str = "436f756e742d30";
    const CT: &str = "1c5250d8034ec2b784ba2cfd69dbdb8af406cfe3ff938e131f0def8c8b60b4db
                      21993c62ce81883d2dd1b51a28";

    #[test]
    fn key_pairs_derive_as_the_rfc_says() {
        assert_eq!(
            derive_key_pair(&unhex(IKM_E)),
            (unhex32(SK_EM), unhex32(PK_EM))
        );
        assert_eq!(
            derive_key_pair(&unhex(IKM_R)),
            (unhex32(SK_RM), unhex32(PK_RM))
        );
    }

    #[test]
    fn the_key_schedule_matches_the_rfc() {
        let shared = shared_secret(
            &dh(&unhex32(SK_EM), &unhex32(PK_RM)).unwrap(),
            &unhex32(PK_EM),
            &unhex32(PK_RM),
        );
        assert_eq!(shared, unhex32(SHARED));
        let (key, nonce) = key_schedule(&shared, &unhex(INFO));
        assert_eq!(key, unhex32(KEY));
        assert_eq!(nonce.to_vec(), unhex(NONCE));
    }

    #[test]
    fn the_first_message_seals_and_opens_as_the_rfc_says() {
        let (enc, ct) = seal(
            &unhex32(PK_RM),
            &unhex32(SK_EM),
            &unhex(INFO),
            &unhex(AAD),
            &unhex(PT),
        )
        .unwrap();
        assert_eq!(enc, unhex32(PK_EM));
        assert_eq!(ct, unhex(CT));
        let pt = open(&unhex32(SK_RM), &enc, &unhex(INFO), &unhex(AAD), &ct).unwrap();
        assert_eq!(pt, unhex(PT));
    }

    #[test]
    fn tampering_and_small_order_keys_are_refused() {
        let (enc, mut ct) = seal(&unhex32(PK_RM), &[7; 32], b"info", b"aad", b"hi").unwrap();
        let sk = unhex32(SK_RM);
        assert_eq!(open(&sk, &enc, b"info", b"aad", &ct).unwrap(), b"hi");
        assert_eq!(
            open(&sk, &enc, b"info", b"other", &ct),
            Err(HpkeError::Open)
        );
        assert_eq!(open(&sk, &enc, b"other", b"aad", &ct), Err(HpkeError::Open));
        ct[0] ^= 1;
        assert_eq!(open(&sk, &enc, b"info", b"aad", &ct), Err(HpkeError::Open));
        // The identity point: every product is zero.
        assert_eq!(
            seal(&[0; 32], &[7; 32], b"", b"", b"x"),
            Err(HpkeError::SmallOrder)
        );
        assert_eq!(
            open(&sk, &[0; 32], b"", b"", &[0; 17]),
            Err(HpkeError::SmallOrder)
        );
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2: key "Jefe".
        assert_eq!(
            hmac(b"Jefe", &[b"what do ya want ", b"for nothing?"]).to_vec(),
            unhex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
        // Test case 6: a key longer than the block.
        assert_eq!(
            hmac(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )
            .to_vec(),
            unhex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
        );
    }
}
