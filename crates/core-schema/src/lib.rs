//! Wire and event types, frozen handshake and certificate formats, and the
//! compile-time `SCHEMA_HASH` (design §1, §P1).
//!
//! Pure data: no I/O, no clock, no randomness. Anything time-based or random
//! is produced by the caller and passed in.

pub mod codec;
pub mod collab;
pub mod control;
pub mod event;
pub mod frozen;
pub mod hex;
pub mod ids;
pub mod live;
pub mod net;
pub mod push;
pub mod schema_hash;
pub mod sha256;
pub mod term;
pub mod worker;

use postcard_schema::Schema;
use postcard_schema::schema::NamedType;

/// Every type that crosses a process or network boundary inside a postcard
/// session, in a fixed order. Adding a channel means adding its root here.
pub const WIRE_ROOTS: &[&NamedType] = &[
    net::Channel::SCHEMA,
    net::CloseReason::SCHEMA,
    net::EnrollTicket::SCHEMA,
    net::EnrollOffer::SCHEMA,
    net::EnrollReply::SCHEMA,
    live::LiveFrame::SCHEMA,
    term::TermFrame::SCHEMA,
    control::Control::SCHEMA,
    control::PushMessage::SCHEMA,
];

/// Hash of [`WIRE_ROOTS`]; peers whose hashes differ refuse each other.
/// A `static`: evaluated once, here, not in every crate that uses it.
#[allow(
    long_running_const_eval,
    reason = "a bounded walk of the schema tree, not a loop"
)]
pub static SCHEMA_HASH: [u8; 32] = schema_hash::hash_roots(WIRE_ROOTS);

/// [`SCHEMA_HASH`] as lowercase hex.
#[must_use]
pub fn schema_hash_hex() -> String {
    hex::hex(&SCHEMA_HASH)
}
