//! Wire and event types, the frozen handshake, and the compile-time
//! `SCHEMA_HASH` (design §1, §P1).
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
pub mod push;
pub mod schema_hash;
pub mod sha256;
pub mod term;
pub mod worker;

/// Hash of every type that crosses a process or network boundary inside
/// a postcard session, in a fixed order; peers whose hashes differ refuse
/// each other. Adding a channel means adding its roots here. A `static`:
/// evaluated once, here, not in every crate that uses it.
pub static SCHEMA_HASH: [u8; 32] = schema_hash!(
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
    control::PushMessage,
);

/// [`SCHEMA_HASH`] as lowercase hex.
#[must_use]
pub fn schema_hash_hex() -> String {
    hex::hex(&SCHEMA_HASH)
}
