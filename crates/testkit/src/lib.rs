//! In-memory implementations of every port in `core-ports`, used by unit
//! tests and the in-memory end-to-end tests. Only ever a dev-dependency.
//!
//! Everything is runtime-agnostic (`futures` only) and deterministic: time
//! moves only through [`ManualClock::advance`] and randomness comes from a
//! seeded [`SeqRng`].

#![expect(
    clippy::unused_async_trait_impl,
    reason = "in-memory fakes complete synchronously but implement async port methods"
)]

pub mod acp;
mod clock;
pub mod contract;
mod duplex;
mod ipc;
mod rng;
mod screen;
mod store;
mod term;
mod transport;

pub use clock::ManualClock;
pub use duplex::{MemDuplex, duplex_pair};
pub use ipc::{MemListener, MemWorkerIpc};
pub use rng::SeqRng;
pub use screen::{FAKE_SCREEN_PORT, FAKE_SCREEN_SIZE, FakeScreenBackend, ScreenCall};
pub use store::{MemBlobStore, MemEventStore, MemIndexStore};
pub use term::{FakeTerminalRuntime, FakeVtEngine, PROFILE as TERM_PROFILE, RunFault};
pub use transport::{MemLinkSink, MemLinkSource, MemLinkStream, MemTransport};

/// A session ID no other made in this process has, as a client names the
/// session it creates.
#[must_use]
pub fn new_session() -> core_schema::ids::SessionId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut random = [0; 10];
    random[2..].copy_from_slice(&n.to_be_bytes());
    random[0] = 0xc0;
    core_schema::ids::SessionId::from_v7(1_800_000_000_000, random)
}
