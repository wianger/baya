//! Bulk (design §3, §4): history pages and blobs, one request after
//! another.
//!
//! - A page reads the session's log as a reader, at most the `limit` asked
//!   for and never much past [`PAGE_BYTES`]: at least one event, so a
//!   large one still goes.
//! - A blob is read whole, refused unless it hashes right and has the size
//!   its reference gives, and sent in [`CHUNK`]s.
//! - An upload is collected up to the size announced, which may not pass
//!   [`MAX_UPLOAD`], and stored; the client references it in its prompt.

use core_ports::{BlobStore, EventStore as _};
use core_schema::bulk::{BulkBody, BulkDown, BulkUp, CHUNK, MAX_PAGE, MAX_UPLOAD, PAGE_BYTES};
use core_schema::codec;
use core_schema::ids::{Seq, SessionId};
use store_sqlite::{Access, OpenError, SqliteEventStore, StoreRoot};

use super::{Pipe, send};

/// Serves a client's Bulk until it ends.
///
/// # Errors
/// The client broke the protocol: a frame that is not a [`BulkUp`], or a
/// chunk of no upload.
pub(super) async fn serve<B: BlobStore>(
    root: &StoreRoot,
    blobs: &B,
    mut pipe: Pipe,
) -> Result<(), String> {
    loop {
        let Some(up) = pipe.recv::<BulkUp>().await? else {
            return Ok(());
        };
        let answered = match up {
            BulkUp::Sync {
                id,
                session,
                after,
                limit,
            } => {
                let body = page(root, session, after, limit)
                    .await
                    .unwrap_or_else(BulkBody::Failed);
                send(&pipe.tx, &BulkDown { id, body }).await
            }
            BulkUp::Blob { id, hash, size } => match blobs.get(hash, size).await {
                Ok(bytes) => blob(&pipe, id, &bytes).await,
                Err(e) => {
                    let body = BulkBody::Failed(format!("the blob cannot be read: {e}"));
                    send(&pipe.tx, &BulkDown { id, body }).await
                }
            },
            BulkUp::Put { id, mime, size } => {
                let bytes = upload(&mut pipe, id, size).await?;
                let body = match blobs.put(bytes, mime).await {
                    Ok(stored) => BulkBody::Stored(stored.hash),
                    Err(e) => BulkBody::Failed(format!("the blob cannot be stored: {e}")),
                };
                send(&pipe.tx, &BulkDown { id, body }).await
            }
            BulkUp::PutChunk { id, .. } => {
                return Err(format!("a chunk of upload {id}, which never began"));
            }
        };
        if !answered {
            return Ok(());
        }
    }
}

/// The page of `session`'s log after `after`.
async fn page(
    root: &StoreRoot,
    session: SessionId,
    after: Seq,
    limit: u32,
) -> Result<BulkBody, String> {
    let store = match SqliteEventStore::open(root, session, Access::Reader) {
        Ok(store) => store,
        Err(OpenError::Missing(_)) => return Err("no such session".to_owned()),
        Err(e) => return Err(format!("its log cannot be opened: {e}")),
    };
    let limit = limit.clamp(1, MAX_PAGE);
    // One more than asked: whether more follow.
    let mut events = store
        .read_since(after, limit + 1)
        .await
        .map_err(|e| format!("its log cannot be read: {e}"))?;
    let mut more = events.len() > limit as usize;
    events.truncate(limit as usize);
    let mut bytes = 0;
    let fits = events
        .iter()
        .position(|e| {
            bytes += codec::encode(e).len();
            bytes > PAGE_BYTES
        })
        .map_or(events.len(), |i| i.max(1));
    if fits < events.len() {
        events.truncate(fits);
        more = true;
    }
    Ok(BulkBody::Page { events, more })
}

/// Sends a blob's bytes in chunks, then its end: false once the channel
/// ended.
async fn blob(pipe: &Pipe, id: u32, bytes: &[u8]) -> bool {
    for chunk in bytes.chunks(CHUNK) {
        let body = BulkBody::Chunk(chunk.to_vec());
        if !send(&pipe.tx, &BulkDown { id, body }).await {
            return false;
        }
    }
    send(
        &pipe.tx,
        &BulkDown {
            id,
            body: BulkBody::BlobEnd,
        },
    )
    .await
}

/// Collects upload `id` of `size` bytes from its chunks. Nothing but its
/// chunks may come meanwhile.
///
/// # Errors
/// The client broke the protocol, or the channel ended mid-upload.
async fn upload(pipe: &mut Pipe, id: u32, size: u64) -> Result<Vec<u8>, String> {
    if size > MAX_UPLOAD {
        return Err(format!("upload {id} of {size} bytes, past {MAX_UPLOAD}"));
    }
    let size = usize::try_from(size).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        match pipe.recv::<BulkUp>().await? {
            Some(BulkUp::PutChunk {
                id: of,
                bytes: chunk,
            }) if of == id => {
                if chunk.is_empty() || chunk.len() > CHUNK || bytes.len() + chunk.len() > size {
                    return Err(format!(
                        "upload {id}: a chunk of {} bytes at {} of {size}",
                        chunk.len(),
                        bytes.len()
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            Some(other) => return Err(format!("upload {id} interrupted by {other:?}")),
            None => return Err(format!("the channel ended during upload {id}")),
        }
    }
    Ok(bytes)
}
