//! Between a host and the push relay (design §6).
//!
//! The host dials and both sides send a frozen Hello carrying
//! [`PUSH_SCHEMA_HASH`]; the relay answers a Reject when the hashes differ.
//! Then, on that one connection, the host sends a [`SealedPush`] frame and
//! the relay answers one [`PushOutcome`] frame, one push after another. The
//! relay never learns who a push is for beyond its token, and cannot read
//! it.
//!
//! The protocol has its own hash, so changing what hosts and clients say
//! to each other never breaks the handshake with a deployed relay.

use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};

pub const PUSH_ROOTS: &[&NamedType] = &[SealedPush::SCHEMA, PushOutcome::SCHEMA];

#[allow(
    long_running_const_eval,
    reason = "a bounded walk of the schema tree, not a loop"
)]
pub static PUSH_SCHEMA_HASH: [u8; 32] = crate::schema_hash::hash_roots(PUSH_ROOTS);

/// How a push is delivered: `High` shows a notification at once, `Normal`
/// may wait for the device to wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum PushPriority {
    High,
    Normal,
}

/// What became of a push.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum PushOutcome {
    /// The push service took it.
    Delivered,
    /// The push service no longer knows the token (FCM `UNREGISTERED`):
    /// the registration is dead.
    TokenInvalidated,
    /// It was not delivered, and why; the host may try again later.
    Failed(String),
}

/// One push, sealed for its device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SealedPush {
    /// The device's push-service token.
    pub token: String,
    pub priority: PushPriority,
    /// How long the push service may hold it, in seconds.
    pub ttl_secs: u32,
    /// Which of the device's push keys it is sealed to.
    pub kid: [u8; 8],
    /// HPKE: encapsulated key, then ciphertext.
    pub ct: Vec<u8>,
}
