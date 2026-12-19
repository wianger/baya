//! Wire and event types, the frozen handshake, and the compile-time
//! `WIRE_HASH` (design §1, §P1).
//!
//! Pure data: no I/O, no clock, no randomness. Anything time-based or random
//! is produced by the caller and passed in.

pub mod bound;
pub mod bulk;
pub mod cleanup;
pub mod codec;
pub mod collab;
pub mod control;
pub mod event;
pub mod frozen;
pub mod hex;
pub mod ids;
pub mod live;
pub mod net;
pub mod prompt;
pub mod run;
pub mod schema_hash;
pub mod sha256;
pub mod term;
pub mod worker;

/// Hash of every type that crosses the network inside a postcard session,
/// in a fixed order; peers whose hashes differ refuse each other in the
/// Hello. Adding a channel means adding its roots here. A `static`:
/// evaluated once, here, not in every crate that uses it.
#[allow(
    long_running_const_eval,
    reason = "the control channel's tree is larger than rustc's default step budget; \
              the walk is linear in it and always ends"
)]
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

/// Hash of what a host keeps in its `records.db` (its parallel runs and
/// deleted sessions' shell cleanups): a file of another shape is refused,
/// as a session log is.
pub static RECORDS_HASH: [u8; 32] = schema_hash!(run::Run, cleanup::KeptCleanup);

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
