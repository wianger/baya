//! Certificate revocation list: a grow-only set of individually signed
//! entries.
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKR1` |
//! | 4 | entry count, big endian, at most [`MAX_ENTRIES`] |
//! | 104 × count | entries, strictly ascending by (cert ID, issuer) |
//!
//! Entry:
//!
//! | bytes | field |
//! |---|---|
//! | 16 | revoked cert ID (non-zero) |
//! | 16 | issuer: [`CertId::ROOT`] for the Root, else the issuing `AdminCert` ID |
//! | 8 | revoked at, Unix ms, big endian |
//! | 64 | Ed25519 signature over [`Revocation::signed_bytes`] |
//!
//! Because every entry carries its own signature, merging is a set union and
//! no list can roll a revocation back.

use super::{FrozenError, Reader};
use crate::ids::{CertId, UnixMillis};

pub const CRL_MAGIC: [u8; 4] = *b"CKR1";
/// Prefix of the bytes signed for one entry.
pub const REVOCATION_MAGIC: [u8; 4] = *b"CKRE";
pub const ENTRY_LEN: usize = 16 + 16 + 8 + 64;
pub const MAX_ENTRIES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revocation {
    pub cert_id: CertId,
    pub issuer: CertId,
    pub revoked_at: UnixMillis,
    pub signature: [u8; 64],
}

impl Revocation {
    /// `CKRE ‖ cert ID ‖ issuer ‖ revoked at`.
    #[must_use]
    pub fn signed_bytes(&self) -> [u8; 44] {
        let mut out = [0; 44];
        out[..4].copy_from_slice(&REVOCATION_MAGIC);
        out[4..20].copy_from_slice(&self.cert_id.0);
        out[20..36].copy_from_slice(&self.issuer.0);
        out[36..].copy_from_slice(&self.revoked_at.0.to_be_bytes());
        out
    }

    fn order_key(&self) -> (CertId, CertId) {
        (self.cert_id, self.issuer)
    }
}

/// Entries kept sorted and unique by (cert ID, issuer).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Crl {
    entries: Vec<Revocation>,
}

impl Crl {
    #[must_use]
    pub fn entries(&self) -> &[Revocation] {
        &self.entries
    }

    /// Every entry naming `cert_id`, whoever signed it. Whether one of them
    /// revokes the certificate depends on who may revoke it, which the
    /// caller decides.
    #[must_use]
    pub fn entries_for(&self, cert_id: CertId) -> &[Revocation] {
        let start = self.entries.partition_point(|e| e.cert_id < cert_id);
        let end = self.entries.partition_point(|e| e.cert_id <= cert_id);
        &self.entries[start..end]
    }

    /// Adds `entry` unless the same (cert ID, issuer) is already present.
    /// The caller must have verified its signature. Returns whether it was
    /// new.
    ///
    /// # Errors
    /// The list is full, or the entry revokes the reserved Root ID.
    pub fn insert(&mut self, entry: Revocation) -> Result<bool, FrozenError> {
        if entry.cert_id == CertId::ROOT {
            return Err(FrozenError::ZeroCertId);
        }
        match self
            .entries
            .binary_search_by_key(&entry.order_key(), Revocation::order_key)
        {
            Ok(_) => Ok(false),
            Err(_) if self.entries.len() == MAX_ENTRIES => Err(FrozenError::TooLong {
                what: "CRL",
                len: MAX_ENTRIES + 1,
                max: MAX_ENTRIES,
            }),
            Err(at) => {
                self.entries.insert(at, entry);
                Ok(true)
            }
        }
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.entries.len() * ENTRY_LEN);
        out.extend_from_slice(&CRL_MAGIC);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "insert and decode cap the list at MAX_ENTRIES"
        )]
        let count = self.entries.len() as u32;
        out.extend_from_slice(&count.to_be_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.signed_bytes()[4..]);
            out.extend_from_slice(&e.signature);
        }
        out
    }

    /// # Errors
    /// Any deviation from the layout above, including unsorted or duplicate
    /// entries.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrozenError> {
        let mut r = Reader::new(bytes);
        r.magic(CRL_MAGIC)?;
        let count = r.u32()? as usize;
        if count > MAX_ENTRIES {
            return Err(FrozenError::TooLong {
                what: "CRL",
                len: count,
                max: MAX_ENTRIES,
            });
        }
        if r.remaining() != count * ENTRY_LEN {
            return Err(FrozenError::BadLength {
                what: "CRL body",
                len: r.remaining(),
                expected: count * ENTRY_LEN,
            });
        }
        let mut entries: Vec<Revocation> = Vec::with_capacity(count);
        for _ in 0..count {
            let cert_id = CertId(r.array()?);
            if cert_id == CertId::ROOT {
                return Err(FrozenError::ZeroCertId);
            }
            let entry = Revocation {
                cert_id,
                issuer: CertId(r.array()?),
                revoked_at: UnixMillis(r.u64()?),
                signature: r.array()?,
            };
            if entries
                .last()
                .is_some_and(|prev| prev.order_key() >= entry.order_key())
            {
                return Err(FrozenError::Unsorted);
            }
            entries.push(entry);
        }
        r.finish()?;
        Ok(Self { entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u8, issuer: u8) -> Revocation {
        Revocation {
            cert_id: CertId([id; 16]),
            issuer: CertId([issuer; 16]),
            revoked_at: UnixMillis(42),
            signature: [id; 64],
        }
    }

    #[test]
    fn insert_keeps_order_and_ignores_duplicates() {
        let mut crl = Crl::default();
        assert!(crl.insert(entry(3, 1)).unwrap());
        assert!(crl.insert(entry(1, 0)).unwrap());
        assert!(crl.insert(entry(3, 0)).unwrap());
        assert!(!crl.insert(entry(1, 0)).unwrap());
        let order: Vec<_> = crl
            .entries()
            .iter()
            .map(|e| (e.cert_id.0[0], e.issuer.0[0]))
            .collect();
        assert_eq!(order, [(1, 0), (3, 0), (3, 1)]);
        assert_eq!(crl.entries_for(CertId([3; 16])).len(), 2);
        assert_eq!(crl.entries_for(CertId([2; 16])), []);
        assert_eq!(Crl::decode(&crl.encode()).unwrap(), crl);
        assert_eq!(crl.insert(entry(0, 1)), Err(FrozenError::ZeroCertId));
    }

    #[test]
    fn decode_rejects_unsorted_and_bad_lengths() {
        let mut crl = Crl::default();
        crl.insert(entry(1, 0)).unwrap();
        crl.insert(entry(2, 0)).unwrap();
        let mut bytes = crl.encode();
        let (first, second) = bytes[8..].split_at_mut(ENTRY_LEN);
        first.swap_with_slice(second);
        assert_eq!(Crl::decode(&bytes), Err(FrozenError::Unsorted));

        let good = crl.encode();
        assert!(matches!(
            Crl::decode(&good[..good.len() - 1]),
            Err(FrozenError::BadLength { .. })
        ));
        let mut extra = good.clone();
        extra.push(0);
        assert!(matches!(
            Crl::decode(&extra),
            Err(FrozenError::BadLength { .. })
        ));
    }
}
