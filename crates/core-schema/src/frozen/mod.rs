//! Formats frozen independently of the wire schema (design §P1). Each has its
//! own magic and a fixed byte layout, is hand-encoded, and is outside
//! `SCHEMA_HASH`; changing one means introducing a new format with a new
//! magic. Decoders are strict: wrong magic, wrong length, trailing bytes and
//! non-canonical values are all errors.
//!
//! Signatures are Ed25519 over [`signed bytes`](cert::AdminCert::signed_bytes),
//! which always start with the format's magic. Producing and checking them is
//! the caller's job; this layer has no cryptography.

pub mod backup;
pub mod cert;
pub mod crl;
pub mod hello;

/// Decoding failure of a frozen format.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrozenError {
    #[error("input ends early")]
    Truncated,
    #[error("{0} bytes after the end of the value")]
    TrailingBytes(usize),
    #[error("expected magic {expected:?}, found {found:?}")]
    BadMagic { expected: [u8; 4], found: [u8; 4] },
    #[error("{what} has length {len}, expected {expected}")]
    BadLength {
        what: &'static str,
        len: usize,
        expected: usize,
    },
    #[error("{what} is {len} bytes, at most {max} allowed")]
    TooLong {
        what: &'static str,
        len: usize,
        max: usize,
    },
    #[error("{0} is not valid text")]
    InvalidText(&'static str),
    #[error("unknown {what} {value}")]
    UnknownValue { what: &'static str, value: u32 },
    #[error("certificate ID is zero, which is reserved for the Root")]
    ZeroCertId,
    #[error("CRL entries are not strictly sorted")]
    Unsorted,
}

/// Bounded reader over a byte slice.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len()
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], FrozenError> {
        if self.bytes.len() < n {
            return Err(FrozenError::Truncated);
        }
        let (head, tail) = self.bytes.split_at(n);
        self.bytes = tail;
        Ok(head)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], FrozenError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, FrozenError> {
        Ok(self.array::<1>()?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, FrozenError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, FrozenError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, FrozenError> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub(crate) fn magic(&mut self, expected: [u8; 4]) -> Result<(), FrozenError> {
        let found = self.array()?;
        if found == expected {
            Ok(())
        } else {
            Err(FrozenError::BadMagic { expected, found })
        }
    }

    pub(crate) fn finish(self) -> Result<(), FrozenError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(FrozenError::TrailingBytes(self.bytes.len()))
        }
    }
}

/// Validates text shown to people: UTF-8, no control characters.
pub(crate) fn text(what: &'static str, bytes: &[u8]) -> Result<String, FrozenError> {
    let s = core::str::from_utf8(bytes).map_err(|_| FrozenError::InvalidText(what))?;
    if s.chars().any(char::is_control) {
        return Err(FrozenError::InvalidText(what));
    }
    Ok(s.to_owned())
}
