//! postcard encoding for every type in [`WIRE_ROOTS`](crate::WIRE_ROOTS).
//! Decoding is exact: a frame with bytes left over is an error, never
//! silently accepted.

use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("malformed postcard frame: {0}")]
    Malformed(String),
    #[error("{0} bytes after the end of the frame")]
    TrailingBytes(usize),
}

/// # Panics
/// Only if `value`'s `Serialize` impl fails, which derived impls never do.
#[must_use]
pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("derived Serialize impls are infallible")
}

/// # Errors
/// The bytes are not exactly one `T`.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CodecError> {
    let (value, rest) =
        postcard::take_from_bytes(bytes).map_err(|e| CodecError::Malformed(e.to_string()))?;
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(CodecError::TrailingBytes(rest.len()))
    }
}
