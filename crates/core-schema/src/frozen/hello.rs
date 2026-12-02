//! The outer handshake frame. Frozen forever: it is how two builds with
//! different schemas still understand each other well enough to say so.
//!
//! Hello:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKPT` |
//! | 32 | `SCHEMA_HASH` of the sender |
//! | 2 | build version length, big endian, at most [`MAX_BUILD_VERSION_LEN`] |
//! | n | build version, UTF-8, no control characters |
//! | 1 | chain length: 1 (Admin) or 2 (Host or Client) |
//! | 2 + n | certificate 1, length prefixed (big endian), at most [`MAX_CERT_LEN`] |
//! | 2 + n | certificate 2 when the chain length is 2 |
//!
//! Certificates stay opaque here: a peer with another schema may also use
//! other certificate formats, and the version check must still work. Parse
//! them with [`Hello::chain`] only after the schema hashes matched.
//!
//! Reject, sent before closing when the schema hashes differ:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `CKPX` |
//! | 1 | reason: 1 version mismatch |
//! | 2 + n | the sender's build version, as in Hello |

use super::cert::{AdminCert, DeviceCert};
use super::{FrozenError, Reader, text};

pub const HELLO_MAGIC: [u8; 4] = *b"CKPT";
pub const REJECT_MAGIC: [u8; 4] = *b"CKPX";
pub const MAX_BUILD_VERSION_LEN: usize = 128;
pub const MAX_CERT_LEN: usize = 1024;
/// Upper bound of an encoded Hello, for receive buffers.
pub const MAX_HELLO_LEN: usize = 4 + 32 + 2 + MAX_BUILD_VERSION_LEN + 1 + 2 * (2 + MAX_CERT_LEN);

/// Result of decoding a frame from a buffer that may not hold all of it yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Partial<T> {
    /// More bytes are needed; nothing seen so far is invalid.
    Incomplete,
    /// The frame and the number of bytes it occupied.
    Complete(T, usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub schema_hash: [u8; 32],
    pub build_version: BuildVersion,
    /// One or two opaque certificates.
    pub certs: CertSlots,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertSlots {
    One(Vec<u8>),
    Two(Vec<u8>, Vec<u8>),
}

/// The certificate chain a peer presents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chain {
    /// An Admin device: its `AdminCert` is also its leaf.
    Admin(AdminCert),
    /// A host or client: the issuing `AdminCert`, then its own `DeviceCert`.
    Device(AdminCert, DeviceCert),
}

impl Chain {
    #[must_use]
    pub fn to_slots(&self) -> CertSlots {
        match self {
            Self::Admin(admin) => CertSlots::One(admin.encode()),
            Self::Device(admin, device) => CertSlots::Two(admin.encode(), device.encode()),
        }
    }
}

/// A build version string: at most 128 bytes, printable UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildVersion(String);

impl BuildVersion {
    /// # Errors
    /// Too long or not printable.
    pub fn new(version: &str) -> Result<Self, FrozenError> {
        if version.len() > MAX_BUILD_VERSION_LEN {
            return Err(FrozenError::TooLong {
                what: "build version",
                len: version.len(),
                max: MAX_BUILD_VERSION_LEN,
            });
        }
        text("build version", version.as_bytes()).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let len = u16::try_from(self.0.len()).expect("bounded by MAX_BUILD_VERSION_LEN");
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(self.0.as_bytes());
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, FrozenError> {
        let len = usize::from(r.u16()?);
        if len > MAX_BUILD_VERSION_LEN {
            return Err(FrozenError::TooLong {
                what: "build version",
                len,
                max: MAX_BUILD_VERSION_LEN,
            });
        }
        text("build version", r.take(len)?).map(Self)
    }
}

fn encode_cert(cert: &[u8], out: &mut Vec<u8>) {
    assert!(
        cert.len() <= MAX_CERT_LEN,
        "certificate exceeds MAX_CERT_LEN"
    );
    let len = u16::try_from(cert.len()).expect("bounded by MAX_CERT_LEN");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(cert);
}

fn decode_cert(r: &mut Reader<'_>) -> Result<Vec<u8>, FrozenError> {
    let len = usize::from(r.u16()?);
    if len > MAX_CERT_LEN {
        return Err(FrozenError::TooLong {
            what: "certificate",
            len,
            max: MAX_CERT_LEN,
        });
    }
    Ok(r.take(len)?.to_vec())
}

/// Turns a decode run into [`Partial`]: running out of input means "wait for
/// more", any other error is final.
fn partial<T>(
    bytes: &[u8],
    decode: impl FnOnce(&mut Reader<'_>) -> Result<T, FrozenError>,
) -> Result<Partial<T>, FrozenError> {
    let mut r = Reader::new(bytes);
    match decode(&mut r) {
        Ok(value) => Ok(Partial::Complete(value, bytes.len() - r.remaining())),
        Err(FrozenError::Truncated) => Ok(Partial::Incomplete),
        Err(e) => Err(e),
    }
}

impl Hello {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAX_HELLO_LEN);
        out.extend_from_slice(&HELLO_MAGIC);
        out.extend_from_slice(&self.schema_hash);
        self.build_version.encode(&mut out);
        match &self.certs {
            CertSlots::One(cert) => {
                out.push(1);
                encode_cert(cert, &mut out);
            }
            CertSlots::Two(first, second) => {
                out.push(2);
                encode_cert(first, &mut out);
                encode_cert(second, &mut out);
            }
        }
        out
    }

    /// Decodes a Hello from the start of `bytes`.
    ///
    /// # Errors
    /// The bytes received so far cannot be the start of a valid Hello.
    pub fn decode_partial(bytes: &[u8]) -> Result<Partial<Self>, FrozenError> {
        partial(bytes, |r| {
            r.magic(HELLO_MAGIC)?;
            let schema_hash = r.array()?;
            let build_version = BuildVersion::decode(r)?;
            let certs = match r.u8()? {
                1 => CertSlots::One(decode_cert(r)?),
                2 => CertSlots::Two(decode_cert(r)?, decode_cert(r)?),
                other => {
                    return Err(FrozenError::UnknownValue {
                        what: "chain length",
                        value: other.into(),
                    });
                }
            };
            Ok(Self {
                schema_hash,
                build_version,
                certs,
            })
        })
    }

    /// Parses the certificate slots. Call only after the schema hashes
    /// matched; signatures are not checked here.
    ///
    /// # Errors
    /// A slot does not hold the expected certificate format.
    pub fn chain(&self) -> Result<Chain, FrozenError> {
        Ok(match &self.certs {
            CertSlots::One(admin) => Chain::Admin(AdminCert::decode(admin)?),
            CertSlots::Two(admin, device) => {
                Chain::Device(AdminCert::decode(admin)?, DeviceCert::decode(device)?)
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    VersionMismatch = 1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    pub reason: RejectReason,
    pub build_version: BuildVersion,
}

impl Reject {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 1 + 2 + MAX_BUILD_VERSION_LEN);
        out.extend_from_slice(&REJECT_MAGIC);
        out.push(self.reason as u8);
        self.build_version.encode(&mut out);
        out
    }

    /// # Errors
    /// The bytes received so far cannot be the start of a valid Reject.
    pub fn decode_partial(bytes: &[u8]) -> Result<Partial<Self>, FrozenError> {
        partial(bytes, |r| {
            r.magic(REJECT_MAGIC)?;
            let reason = match r.u8()? {
                1 => RejectReason::VersionMismatch,
                other => {
                    return Err(FrozenError::UnknownValue {
                        what: "reject reason",
                        value: other.into(),
                    });
                }
            };
            Ok(Self {
                reason,
                build_version: BuildVersion::decode(r)?,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(certs: CertSlots) -> Hello {
        Hello {
            schema_hash: [9; 32],
            build_version: BuildVersion::new("0.1.0+abc").unwrap(),
            certs,
        }
    }

    #[test]
    fn decodes_incrementally() {
        let frame = hello(CertSlots::Two(vec![1; 188], vec![2; 173])).encode();
        let mut stream = frame.clone();
        stream.extend_from_slice(b"next frame");
        for cut in 0..frame.len() {
            assert_eq!(
                Hello::decode_partial(&frame[..cut]),
                Ok(Partial::Incomplete),
                "cut {cut}"
            );
        }
        assert_eq!(
            Hello::decode_partial(&stream),
            Ok(Partial::Complete(
                hello(CertSlots::Two(vec![1; 188], vec![2; 173])),
                frame.len()
            ))
        );
    }

    #[test]
    fn fails_fast_on_invalid_prefixes() {
        assert!(matches!(
            Hello::decode_partial(b"CKPX"),
            Err(FrozenError::BadMagic { .. })
        ));
        let mut bad_chain = hello(CertSlots::One(vec![1; 188])).encode();
        bad_chain[4 + 32 + 2 + 9] = 3;
        assert_eq!(
            Hello::decode_partial(&bad_chain),
            Err(FrozenError::UnknownValue {
                what: "chain length",
                value: 3
            })
        );
        let mut long_version = Vec::from(HELLO_MAGIC);
        long_version.extend_from_slice(&[0; 32]);
        long_version.extend_from_slice(&129u16.to_be_bytes());
        assert!(matches!(
            Hello::decode_partial(&long_version),
            Err(FrozenError::TooLong { .. })
        ));
    }

    #[test]
    fn chain_requires_the_right_formats() {
        let opaque = hello(CertSlots::One(vec![0; 188]));
        assert!(matches!(opaque.chain(), Err(FrozenError::BadMagic { .. })));
    }

    #[test]
    fn reject_round_trip() {
        let reject = Reject {
            reason: RejectReason::VersionMismatch,
            build_version: BuildVersion::new("9.9.9").unwrap(),
        };
        let bytes = reject.encode();
        assert_eq!(
            Reject::decode_partial(&bytes),
            Ok(Partial::Complete(reject, bytes.len()))
        );
        assert!(BuildVersion::new("bad\nversion").is_err());
    }
}
