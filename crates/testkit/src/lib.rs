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
pub use term::{FakeTerminalRuntime, FakeVtEngine, PROFILE as TERM_PROFILE};
pub use transport::{MemLinkSink, MemLinkSource, MemLinkStream, MemTransport};
