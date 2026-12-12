//! Wire and event types, the frozen handshake, and the compile-time
//! `WIRE_HASH` (design §1, §P1).
//!
//! Pure data: no I/O, no clock, no randomness. Anything time-based or random
//! is produced by the caller and passed in.

pub mod bulk;
pub mod codec;
pub mod collab;
pub mod control;
pub mod event;
pub mod frozen;
pub mod hex;
pub mod ids;
pub mod live;
pub mod net;
pub mod schema_hash;
pub mod sha256;
pub mod term;
pub mod worker;

/// Hash of every type that crosses the network inside a postcard session,
/// in a fixed order; peers whose hashes differ refuse each other in the
/// Hello. Adding a channel means adding its roots here. A `static`:
/// evaluated once, here, not in every crate that uses it.
pub static WIRE_HASH: [u8; 32] = schema_hash!(
    net::ChannelBind,
    net::PrimaryReady,
    net::CloseReason,
    control::Control,
    live::LiveUp,
    live::LiveDown,
    term::TermUp,
    term::TermDown,
    bulk::BulkUp,
    bulk::BulkDown,
);

/// Hash of what the stores keep: the events and their keys. A host's
/// session logs and the phone's mirror are tied to it, not to the wire, so
/// a change that touches only control, live, terminal or bulk messages
/// keeps every history; one that touches a stored event does not.
pub static EVENTS_HASH: [u8; 32] = schema_hash!(event::EventKey, event::Persisted);

/// [`WIRE_HASH`] as lowercase hex.
#[must_use]
pub fn wire_hash_hex() -> String {
    hex::hex(&WIRE_HASH)
}

/// [`EVENTS_HASH`] as lowercase hex.
#[must_use]
pub fn events_hash_hex() -> String {
    hex::hex(&EVENTS_HASH)
}
