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
mod fcm;
mod ipc;
mod push;
mod rng;
mod screen;
mod store;
mod term;
mod transport;

pub use clock::ManualClock;
pub use duplex::{MemDuplex, duplex_pair};
pub use fcm::{FakeFcm, FcmState};
pub use ipc::{MemListener, MemWorkerIpc};
pub use push::MemPushSink;
pub use rng::SeqRng;
pub use screen::FakeScreenBackend;
pub use store::{MemBlobStore, MemEventStore, MemIndexStore};
pub use term::{FakeTerminalRuntime, FakeVtEngine};
pub use transport::{MemLinkSink, MemLinkSource, MemLinkStream, MemTransport};
