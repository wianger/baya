//! Offline backup of the Root seed (133 bytes).
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKB1` |
//! | 4 | Argon2id memory, KiB, big endian: 262144 (256 MiB) |
//! | 4 | Argon2id iterations: 3 |
//! | 1 | Argon2id parallelism: 1 |
//! | 16 | Argon2id salt |
//! | 24 | XChaCha20-Poly1305 nonce |
//! | 32 | Root Ed25519 public key |
//! | 48 | ciphertext of the 32-byte Root seed plus the 16-byte tag |
//!
//! The key is Argon2id(passphrase, salt) with the parameters above; the AEAD's
//! associated data is every byte before the ciphertext ([`RootBackup::aad`]),
//! so the public key and parameters cannot be swapped. Only these exact
//! parameters are accepted.

use super::{FrozenError, Reader};

pub const BACKUP_MAGIC: [u8; 4] = *b"CKB1";
pub const BACKUP_LEN: usize = 4 + 4 + 4 + 1 + 16 + 24 + 32 + 48;
pub const ARGON2_MEMORY_KIB: u32 = 256 * 1024;
pub const ARGON2_ITERATIONS: u32 = 3;
pub const ARGON2_PARALLELISM: u8 = 1;
const AAD_LEN: usize = BACKUP_LEN - 48;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootBackup {
    pub salt: [u8; 16],
    pub nonce: [u8; 24],
    pub root_public_key: [u8; 32],
    pub ciphertext: [u8; 48],
}

impl RootBackup {
    /// Associated data for the AEAD: the header up to the ciphertext.
    #[must_use]
    pub fn aad(&self) -> [u8; AAD_LEN] {
        let mut out = [0; AAD_LEN];
        let mut at = 0;
        for part in [
            &BACKUP_MAGIC[..],
            &ARGON2_MEMORY_KIB.to_be_bytes(),
            &ARGON2_ITERATIONS.to_be_bytes(),
            &[ARGON2_PARALLELISM],
            &self.salt,
            &self.nonce,
            &self.root_public_key,
        ] {
            out[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        out
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(BACKUP_LEN);
        out.extend_from_slice(&self.aad());
        out.extend_from_slice(&self.ciphertext);
        out
    }

    /// # Errors
    /// Any deviation from the layout above, including other KDF parameters.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrozenError> {
        if bytes.len() != BACKUP_LEN {
            return Err(FrozenError::BadLength {
                what: "RootBackup",
                len: bytes.len(),
                expected: BACKUP_LEN,
            });
        }
        let mut r = Reader::new(bytes);
        r.magic(BACKUP_MAGIC)?;
        for (what, value, expected) in [
            ("Argon2id memory", r.u32()?, ARGON2_MEMORY_KIB),
            ("Argon2id iterations", r.u32()?, ARGON2_ITERATIONS),
            (
                "Argon2id parallelism",
                r.u8()?.into(),
                ARGON2_PARALLELISM.into(),
            ),
        ] {
            if value != expected {
                return Err(FrozenError::UnknownValue { what, value });
            }
        }
        let backup = Self {
            salt: r.array()?,
            nonce: r.array()?,
            root_public_key: r.array()?,
            ciphertext: r.array()?,
        };
        r.finish()?;
        Ok(backup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RootBackup {
        RootBackup {
            salt: [1; 16],
            nonce: [2; 24],
            root_public_key: [3; 32],
            ciphertext: [4; 48],
        }
    }

    #[test]
    fn round_trip_and_parameter_lock() {
        let bytes = sample().encode();
        assert_eq!(bytes.len(), BACKUP_LEN);
        assert_eq!(RootBackup::decode(&bytes).unwrap(), sample());
        assert_eq!(&bytes[..AAD_LEN], &sample().aad());

        let mut weaker = bytes.clone();
        weaker[4..8].copy_from_slice(&1024u32.to_be_bytes());
        assert_eq!(
            RootBackup::decode(&weaker),
            Err(FrozenError::UnknownValue {
                what: "Argon2id memory",
                value: 1024
            })
        );
        assert!(matches!(
            RootBackup::decode(&bytes[1..]),
            Err(FrozenError::BadLength { .. })
        ));
    }
}
