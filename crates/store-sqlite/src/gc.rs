use std::collections::BTreeSet;
use std::time::Duration;

use core_ports::{BlobStore, PortError};
use core_schema::ids::BlobHash;

use crate::events::{Access, SqliteEventStore, read_all};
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

/// cockpitd's two-phase blob GC (design §3). Mark: every blob any session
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
        for persisted in read_all(&store).await? {
            marked.extend(persisted.event.blob_hashes());
        }
    }
    Ok(blobs.sweep(marked, grace).await?)
}
