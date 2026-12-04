//! postcard encoding for every type [`SCHEMA_HASH`](crate::SCHEMA_HASH) covers.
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
    #[error("frame of {0} bytes exceeds MAX_FRAME_LEN")]
    FrameTooLong(usize),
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

/// Largest frame on any stream or IPC connection: 8 MiB.
pub const MAX_FRAME_LEN: usize = 8 << 20;

/// Frames are `[length u32 BE][payload]`. Returns the payload length a
/// header announces.
///
/// # Errors
/// The length exceeds [`MAX_FRAME_LEN`].
pub fn frame_len(header: [u8; 4]) -> Result<usize, CodecError> {
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLong(len));
    }
    Ok(len)
}

/// The header of a frame carrying `len` bytes.
///
/// # Errors
/// `len` exceeds [`MAX_FRAME_LEN`].
pub fn frame_header(len: usize) -> Result<[u8; 4], CodecError> {
    if len > MAX_FRAME_LEN {
        return Err(CodecError::FrameTooLong(len));
    }
    #[expect(clippy::cast_possible_truncation, reason = "MAX_FRAME_LEN fits in u32")]
    Ok((len as u32).to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_headers_are_bounded() {
        assert_eq!(frame_header(5).unwrap(), [0, 0, 0, 5]);
        assert_eq!(
            frame_len(frame_header(MAX_FRAME_LEN).unwrap()).unwrap(),
            MAX_FRAME_LEN
        );
        assert_eq!(
            frame_header(MAX_FRAME_LEN + 1),
            Err(CodecError::FrameTooLong(MAX_FRAME_LEN + 1))
        );
        assert_eq!(
            frame_len([0, 0x80, 0, 1]),
            Err(CodecError::FrameTooLong(0x80_0001))
        );
        // A frame header never starts like a frozen magic.
        assert_eq!(frame_header(MAX_FRAME_LEN).unwrap()[0], 0);
    }
}
