//! Formats frozen independently of the wire schema (design §P1): the Hello
//! and the Reject. Each has its own magic and a fixed byte layout, is
//! hand-encoded, and is outside `SCHEMA_HASH`; changing one means
//! introducing a new format with a new magic. Decoders are strict: a wrong
//! magic, an overlong field or text that is not printable is an error.

pub mod hello;

/// Decoding failure of a frozen format.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrozenError {
    #[error("input ends early")]
    Truncated,
    #[error("expected magic {expected:?}, found {found:?}")]
    BadMagic { expected: [u8; 4], found: [u8; 4] },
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

    pub(crate) fn magic(&mut self, expected: [u8; 4]) -> Result<(), FrozenError> {
        let found = self.array()?;
        if found == expected {
            Ok(())
        } else {
            Err(FrozenError::BadMagic { expected, found })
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
