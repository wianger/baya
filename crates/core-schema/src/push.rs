//! Between a host and the push relay (design §6): ALPN [`PUSH_ALPN`].
//!
//! The host dials and sends a frozen Hello carrying [`PUSH_SCHEMA_HASH`]
//! and its certificate chain, then finishes its side of the stream. The
//! relay answers a Reject when the hashes differ, closes the connection
//! when the chain does not verify as a host's, and otherwise finishes its
//! side without a byte: accepted. The relay is not in the Trust Ring; the
//! host knows it by its node key.
//!
//! Then each request has a stream of its own: the host sends one
//! [`PushRequest`], the relay answers one [`PushReply`], both postcard
//! frames. The relay never learns who a push is for beyond its token, and
//! cannot read it.
//!
//! The protocol has its own hash, so changing what hosts and clients say
//! to each other never breaks the handshake with a deployed relay.

use postcard_schema::Schema;
use postcard_schema::schema::NamedType;
use serde::{Deserialize, Serialize};

/// ALPN of a host's connection to the push relay.
pub const PUSH_ALPN: &[u8] = b"cockpit-push";

pub const PUSH_ROOTS: &[&NamedType] = &[PushRequest::SCHEMA, PushReply::SCHEMA];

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum PushOutcome {
    /// The push service took it.
    Delivered,
    /// The push service no longer knows the token (FCM `UNREGISTERED`):
    /// the registration is dead.
    TokenInvalidated,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PushRequest {
    Send(SealedPush),
    /// The host's CRL, frozen format, with the `AdminCert`s needed to
    /// check it: the relay refuses hosts it revokes.
    Crl {
        crl: Vec<u8>,
        issuers: Vec<Vec<u8>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PushReply {
    Sent(PushOutcome),
    /// The CRL is merged.
    Merged,
    Refused(String),
}
