use std::collections::BTreeSet;
use std::time::Duration;

use core_ports::{BlobStore, EventStore as _, PortError};
use core_schema::ids::{BlobHash, Seq};

use crate::events::{Access, SqliteEventStore};
use crate::layout::{OpenError, StoreRoot};

#[derive(Debug, thiserror::Error)]
pub enum GcError {
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error("{0}")]
    Port(#[from] PortError),
    #[error("listing sessions: {0}")]
    List(#[from] std::io::Error),
}

/// collied's two-phase blob GC (design §3). Mark: every blob any session
/// log references. Sweep: delete the rest that are older than `grace`
/// (15 minutes in production), which covers a worker that has stored a blob
/// and not yet written its reference. A log that cannot be read aborts the
/// run before anything is deleted: incomplete marks must never sweep.
///
/// # Errors
/// A log could not be read, or the sweep failed.
pub async fn collect_garbage<B: BlobStore>(
    root: &StoreRoot,
    blobs: &B,
    grace: Duration,
) -> Result<u32, GcError> {
    let mut marked = BTreeSet::<BlobHash>::new();
    for id in root.session_ids()? {
        let store = match SqliteEventStore::open(root, id, Access::Reader) {
            Ok(store) => store,
            // A deleted session references nothing.
            Err(OpenError::Missing(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        // A page at a time: only the hashes are kept.
        let mut after = Seq(0);
        loop {
            let page = store.read_since(after, 1024, 4 << 20).await?;
            for persisted in &page.events {
                marked.extend(persisted.event.blob_hashes());
            }
            match page.events.last() {
                Some(last) if page.more => after = last.updated_seq,
                _ => break,
            }
        }
    }
    Ok(blobs.sweep(marked, grace).await?)
}
