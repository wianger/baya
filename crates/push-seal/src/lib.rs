//! End-to-end sealed pushes (design §6). A host seals each
//! [`PushMessage`] to the push key a device registered; only that device
//! can open it. The push service and the relay see `kid` and ciphertext.
//!
//! The ciphertext is the HPKE encapsulated key (32 bytes) followed by the
//! sealed postcard bytes of the message; the info string binds it to this
//! use and the `kid` is the additional data.

pub mod hpke;

use core_schema::codec;
use core_schema::control::PushMessage;

pub use hpke::{HpkeError, public_key};

/// HPKE `info`: what the key is used for, and the format version.
const INFO: &[u8] = b"cockpit-push-v1";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error("too short to hold a push")]
    Short,
    #[error(transparent)]
    Hpke(#[from] HpkeError),
    #[error("the plaintext is not a push: {0}")]
    Decode(String),
}

/// Seals `message` for the device whose push key is `push_key`.
/// `ephemeral` must be fresh randomness, never reused.
///
/// # Errors
/// `push_key` is of small order.
pub fn seal(
    message: &PushMessage,
    push_key: &[u8; 32],
    kid: &[u8; 8],
    ephemeral: &[u8; 32],
) -> Result<Vec<u8>, HpkeError> {
    let (enc, ct) = hpke::seal(push_key, ephemeral, INFO, kid, &codec::encode(message))?;
    Ok([&enc[..], &ct].concat())
}

/// Opens a push with the device's push secret.
///
/// # Errors
/// Not a push sealed to this key under `kid`.
pub fn open(secret: &[u8; 32], kid: &[u8; 8], ct: &[u8]) -> Result<PushMessage, OpenError> {
    let (enc, sealed) = ct.split_first_chunk::<32>().ok_or(OpenError::Short)?;
    let plain = hpke::open(secret, enc, INFO, kid, sealed)?;
    codec::decode(&plain).map_err(|e| OpenError::Decode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::{DeviceId, RequestId};

    #[test]
    fn a_push_opens_only_for_its_key_and_kid() {
        let secret = [3; 32];
        let message = PushMessage::Cancel {
            host: DeviceId::from_static("d1"),
            request_id: RequestId([2; 16]),
        };
        let ct = seal(&message, &public_key(&secret), b"kid-0001", &[9; 32]).unwrap();
        assert_eq!(open(&secret, b"kid-0001", &ct), Ok(message));
        assert_eq!(
            open(&secret, b"kid-0002", &ct),
            Err(OpenError::Hpke(HpkeError::Open))
        );
        assert_eq!(
            open(&[4; 32], b"kid-0001", &ct),
            Err(OpenError::Hpke(HpkeError::Open))
        );
        assert_eq!(open(&secret, b"kid-0001", &ct[..20]), Err(OpenError::Short));
    }
}
