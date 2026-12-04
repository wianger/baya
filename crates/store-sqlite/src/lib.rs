//! Host storage (design §3).
//!
//! - [`SqliteEventStore`]: one SQLite file per session, written only by that
//!   session's acp-worker and read by everyone else.
//! - [`SqliteIndexStore`]: cockpitd's derived index with trigram FTS5,
//!   rebuilt from the session files by [`reconcile`].
//! - [`HostPush`]: cockpitd's authoritative `host_push.db`, never rebuilt.
//! - [`PhoneHosts`], [`Mirror`], [`PushDedup`]: the phone's `hosts.db`,
//!   `mirror.db` and `push_dedup.db`.
//! - [`FileBlobStore`]: zstd-compressed, content-addressed blob files with a
//!   race-free sweep, driven by [`collect_garbage`].
//! - [`WriteBatcher`]: the worker's 250 ms / 4 KiB micro-batching of
//!   streamed message upserts.
//!
//! Every connection runs on its own thread; the async port methods hand
//! work to it, so no async runtime is required. Writes use `BEGIN IMMEDIATE`
//! and every connection waits up to 3 s for locks, so concurrent writers and
//! readers never surface `SQLITE_BUSY`.

mod batch;
mod blobs;
mod db;
mod events;
mod gc;
mod index;
mod layout;
mod lineage;
mod phone;
mod push;
mod reconcile;

pub use batch::{MAX_BATCH_BYTES, MAX_BATCH_DELAY, WriteBatcher};
pub use blobs::{FileBlobStore, decode_verified};
pub use events::{Access, SESSION_DB_VERSION, SqliteEventStore, read_all};
pub use gc::{GcError, collect_garbage};
pub use index::{INDEX_DB_VERSION, SqliteIndexStore};
pub use layout::{Mismatch, OpenError, Stale, StaleStore, StoreRoot};
pub use phone::{
    HOSTS_DB_VERSION, MIRROR_DB_VERSION, Mirror, PUSH_DEDUP_DB_VERSION, PhoneHosts, PushDedup,
    PushKey,
};
pub use push::{HOST_PUSH_DB_VERSION, HostPush, PushRegistration};
pub use reconcile::{
    ReconcileError, ReconcileReport, index_entry, indexed_texts, rebuild_session, reconcile,
};
