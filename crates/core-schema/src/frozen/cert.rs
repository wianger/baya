//! Certificates. Two fixed layouts:
//!
//! `AdminCert` (188 bytes), signed by the Root key:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKA1` |
//! | 16 | cert ID (non-zero) |
//! | 8 | issued at, Unix ms, big endian |
//! | 32 | node key: the Admin device's iroh/transport Ed25519 key |
//! | 32 | signing key: the Admin's hardware-backed Ed25519 key |
//! | 32 | label, UTF-8, zero padded |
//! | 64 | Ed25519 signature by the Root over all preceding bytes |
//!
//! `DeviceCert` (173 bytes), signed by an Admin's signing key:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKD1` |
//! | 16 | cert ID (non-zero) |
//! | 16 | issuer: the signing `AdminCert`'s ID |
//! | 1 | role: 2 host, 3 client |
//! | 8 | issued at, Unix ms, big endian |
//! | 32 | device key: the device's iroh/transport Ed25519 key |
//! | 32 | label, UTF-8, zero padded |
//! | 64 | Ed25519 signature by the issuer over all preceding bytes |
//!
//! Neither expires: trust is withdrawn only through the CRL.

use super::{FrozenError, Reader, text};
use crate::ids::{CertId, UnixMillis};

pub const ADMIN_CERT_MAGIC: [u8; 4] = *b"CKA1";
pub const DEVICE_CERT_MAGIC: [u8; 4] = *b"CKD1";
pub const ADMIN_CERT_LEN: usize = 4 + 16 + 8 + 32 + 32 + LABEL_LEN + 64;
pub const DEVICE_CERT_LEN: usize = 4 + 16 + 16 + 1 + 8 + 32 + LABEL_LEN + 64;
pub const LABEL_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

/// A human-readable device name: at most 32 bytes of UTF-8 without control
/// characters, stored zero padded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label(String);

impl Label {
    /// # Errors
    /// The label is longer than 32 bytes or contains control characters
    /// (including NUL, which is the padding byte).
    pub fn new(label: &str) -> Result<Self, FrozenError> {
        if label.len() > LABEL_LEN {
            return Err(FrozenError::TooLong {
                what: "label",
                len: label.len(),
                max: LABEL_LEN,
            });
        }
        text("label", label.as_bytes()).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let mut padded = [0; LABEL_LEN];
        padded[..self.0.len()].copy_from_slice(self.0.as_bytes());
        out.extend_from_slice(&padded);
    }

    fn decode(raw: [u8; LABEL_LEN]) -> Result<Self, FrozenError> {
        let len = raw.iter().position(|b| *b == 0).unwrap_or(LABEL_LEN);
        // Canonical padding: everything after the first zero is zero.
        if raw[len..].iter().any(|b| *b != 0) {
            return Err(FrozenError::InvalidText("label"));
        }
        text("label", &raw[..len]).map(Self)
    }
}

fn cert_id(r: &mut Reader<'_>) -> Result<CertId, FrozenError> {
    let id = CertId(r.array()?);
    if id == CertId::ROOT {
        Err(FrozenError::ZeroCertId)
    } else {
        Ok(id)
    }
}

fn exact_len(what: &'static str, bytes: &[u8], expected: usize) -> Result<(), FrozenError> {
    if bytes.len() == expected {
        Ok(())
    } else {
        Err(FrozenError::BadLength {
            what,
            len: bytes.len(),
            expected,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminCert {
    pub cert_id: CertId,
    pub issued_at: UnixMillis,
    pub node_key: [u8; 32],
    pub signing_key: [u8; 32],
    pub label: Label,
    pub signature: [u8; SIGNATURE_LEN],
}

impl AdminCert {
    /// The bytes the Root signs.
    #[must_use]
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ADMIN_CERT_LEN);
        out.extend_from_slice(&ADMIN_CERT_MAGIC);
        out.extend_from_slice(&self.cert_id.0);
        out.extend_from_slice(&self.issued_at.0.to_be_bytes());
        out.extend_from_slice(&self.node_key);
        out.extend_from_slice(&self.signing_key);
        self.label.encode(&mut out);
        out
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.signed_bytes();
        out.extend_from_slice(&self.signature);
        out
    }

    /// # Errors
    /// Any deviation from the layout above.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrozenError> {
        exact_len("AdminCert", bytes, ADMIN_CERT_LEN)?;
        let mut r = Reader::new(bytes);
        r.magic(ADMIN_CERT_MAGIC)?;
        let cert = Self {
            cert_id: cert_id(&mut r)?,
            issued_at: UnixMillis(r.u64()?),
            node_key: r.array()?,
            signing_key: r.array()?,
            label: Label::decode(r.array()?)?,
            signature: r.array()?,
        };
        r.finish()?;
        Ok(cert)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRole {
    Host = 2,
    Client = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCert {
    pub cert_id: CertId,
    pub issuer: CertId,
    pub role: DeviceRole,
    pub issued_at: UnixMillis,
    pub device_key: [u8; 32],
    pub label: Label,
    pub signature: [u8; SIGNATURE_LEN],
}

impl DeviceCert {
    /// The bytes the issuing Admin signs.
    #[must_use]
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(DEVICE_CERT_LEN);
        out.extend_from_slice(&DEVICE_CERT_MAGIC);
        out.extend_from_slice(&self.cert_id.0);
        out.extend_from_slice(&self.issuer.0);
        out.push(self.role as u8);
        out.extend_from_slice(&self.issued_at.0.to_be_bytes());
        out.extend_from_slice(&self.device_key);
        self.label.encode(&mut out);
        out
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.signed_bytes();
        out.extend_from_slice(&self.signature);
        out
    }

    /// # Errors
    /// Any deviation from the layout above.
    pub fn decode(bytes: &[u8]) -> Result<Self, FrozenError> {
        exact_len("DeviceCert", bytes, DEVICE_CERT_LEN)?;
        let mut r = Reader::new(bytes);
        r.magic(DEVICE_CERT_MAGIC)?;
        let cert = Self {
            cert_id: cert_id(&mut r)?,
            issuer: cert_id(&mut r)?,
            role: match r.u8()? {
                2 => DeviceRole::Host,
                3 => DeviceRole::Client,
                other => {
                    return Err(FrozenError::UnknownValue {
                        what: "device role",
                        value: other.into(),
                    });
                }
            },
            issued_at: UnixMillis(r.u64()?),
            device_key: r.array()?,
            label: Label::decode(r.array()?)?,
            signature: r.array()?,
        };
        r.finish()?;
        Ok(cert)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admin() -> AdminCert {
        AdminCert {
            cert_id: CertId([1; 16]),
            issued_at: UnixMillis(1_700_000_000_000),
            node_key: [2; 32],
            signing_key: [3; 32],
            label: Label::new("Pixel 10a").unwrap(),
            signature: [4; 64],
        }
    }

    fn device() -> DeviceCert {
        DeviceCert {
            cert_id: CertId([5; 16]),
            issuer: CertId([1; 16]),
            role: DeviceRole::Host,
            issued_at: UnixMillis(1_700_000_000_001),
            device_key: [6; 32],
            label: Label::new("工作站").unwrap(),
            signature: [7; 64],
        }
    }

    #[test]
    fn round_trip_at_fixed_length() {
        let a = admin().encode();
        assert_eq!(a.len(), ADMIN_CERT_LEN);
        assert_eq!(AdminCert::decode(&a).unwrap(), admin());
        let d = device().encode();
        assert_eq!(d.len(), DEVICE_CERT_LEN);
        assert_eq!(DeviceCert::decode(&d).unwrap(), device());
    }

    #[test]
    fn rejects_malformed_input() {
        let a = admin().encode();
        assert!(matches!(
            AdminCert::decode(&a[..a.len() - 1]),
            Err(FrozenError::BadLength { .. })
        ));
        assert!(matches!(
            DeviceCert::decode(&a),
            Err(FrozenError::BadLength { .. })
        ));

        let mut wrong_magic = device().encode();
        wrong_magic[3] = b'2';
        assert!(matches!(
            DeviceCert::decode(&wrong_magic),
            Err(FrozenError::BadMagic { .. })
        ));

        let mut bad_role = device().encode();
        bad_role[36] = 1;
        assert_eq!(
            DeviceCert::decode(&bad_role),
            Err(FrozenError::UnknownValue {
                what: "device role",
                value: 1
            })
        );

        let mut zero_id = admin();
        zero_id.cert_id = CertId::ROOT;
        assert_eq!(
            AdminCert::decode(&zero_id.encode()),
            Err(FrozenError::ZeroCertId)
        );

        let mut garbage_after_padding = admin().encode();
        garbage_after_padding[4 + 16 + 8 + 64 + 31] = b'x';
        assert_eq!(
            AdminCert::decode(&garbage_after_padding),
            Err(FrozenError::InvalidText("label"))
        );
    }

    #[test]
    fn labels_are_bounded_and_printable() {
        assert!(Label::new(&"x".repeat(32)).is_ok());
        assert!(matches!(
            Label::new(&"x".repeat(33)),
            Err(FrozenError::TooLong { .. })
        ));
        assert!(Label::new("a\0b").is_err());
        assert!(Label::new("tab\there").is_err());
    }
}
