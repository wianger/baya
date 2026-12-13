//! Bulk (design §3, §4, §5): history pages, terminal history and blobs.
//!
//! - A page reads the session's log as a reader, at most the `limit` asked
//!   for and never much past [`PAGE_BYTES`]: at least one event, so a
//!   large one still goes.
//! - A page of a terminal's history is its engine's, answered at once.
//! - A blob is read whole, refused unless it hashes right and has the size
//!   its reference gives, and sent in [`CHUNK`]s, taking turns with the
//!   other blobs on their way; requests that come meanwhile are answered
//!   between chunks. Past [`SENDING`] blobs on their way, the next ones
//!   wait their turn unread, while every other request is still answered.
//!   A cancelled blob, on its way or waiting, sends nothing more.
//! - A file's patch is read from the session's workspace, cut at
//!   [`MAX_PATCH`], and sent as a blob is, ending with its own end. It is
//!   read before anything else is answered: one file's diff between two
//!   fixed states is quick.
//! - An upload is collected up to the size announced, which may not pass
//!   [`MAX_UPLOAD`], and stored; the client references it in its prompt.

use std::collections::VecDeque;

use core_schema::ids::BlobHash;

use core_ports::{BlobStore, EventStore as _, TerminalRuntime};
use core_schema::bulk::{
    BulkBody, BulkDown, BulkUp, CHUNK, MAX_PAGE, MAX_PATCH, MAX_UPLOAD, PAGE_BYTES,
};
use core_schema::codec;
use core_schema::ids::{Seq, SessionId};
use store_sqlite::{Access, OpenError, SqliteEventStore, StoreRoot};
use tokio::sync::mpsc::error::TryRecvError;

use super::terms::Terms;
use super::{Pipe, send};

/// The most blobs on their way at once; past them, blobs wait.
const SENDING: usize = 4;

/// The most blobs waiting for their turn: more is a client gone wrong.
const WAITING: usize = 1024;

/// Serves a client's Bulk until it ends.
///
/// # Errors
/// The client broke the protocol: a frame that is not a [`BulkUp`], or a
/// chunk of no upload.
pub(super) async fn serve<B: BlobStore, R>(
    root: &StoreRoot,
    blobs: &B,
    terms: &Terms<R>,
    mut pipe: Pipe,
) -> Result<(), String>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    let mut sending: VecDeque<Sending> = VecDeque::new();
    let mut waiting_blobs: VecDeque<(u32, BlobHash, u64)> = VecDeque::new();
    loop {
        if !start_waiting(blobs, &pipe, &mut sending, &mut waiting_blobs).await {
            return Ok(());
        }
        // While blobs go out, a request is taken only if one is waiting.
        let waiting = if sending.is_empty() {
            Some(pipe.rx.recv().await)
        } else {
            match pipe.rx.try_recv() {
                Ok(frame) => Some(Some(frame)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(None),
            }
        };
        let frame = match waiting {
            Some(Some(frame)) => frame,
            Some(None) => return Ok(()),
            None => {
                if next_chunk(&pipe, &mut sending).await {
                    continue;
                }
                return Ok(());
            }
        };
        let up = codec::decode::<BulkUp>(&frame).map_err(|e| e.to_string())?;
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
            BulkUp::Blob { id, hash, size } => {
                if waiting_blobs.len() >= WAITING {
                    return Err(format!("more than {WAITING} blobs asked for at once"));
                }
                waiting_blobs.push_back((id, hash, size));
                true
            }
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
            BulkUp::Rows {
                id,
                term,
                generation,
                from,
                count,
            } => {
                let body = match terms.rows(term, generation, from, count).await {
                    Ok(rows) => BulkBody::Rows(rows),
                    Err(refused) => BulkBody::RowsRefused(refused),
                };
                send(&pipe.tx, &BulkDown { id, body }).await
            }
            BulkUp::Patch {
                id,
                session,
                at,
                path,
                from,
            } => match patch(root, session, at, path, from).await {
                Ok(patch) => {
                    sending.push_back(Sending::patch(id, patch));
                    true
                }
                Err(why) => {
                    let body = BulkBody::Failed(why);
                    send(&pipe.tx, &BulkDown { id, body }).await
                }
            },
            BulkUp::Cancel { id } => {
                sending.retain(|blob| blob.id != id);
                waiting_blobs.retain(|(waiting, ..)| *waiting != id);
                true
            }
        };
        if !answered {
            return Ok(());
        }
    }
}

/// Starts blobs waiting as soon as fewer are on their way: false once the
/// channel ended.
async fn start_waiting<B: BlobStore>(
    blobs: &B,
    pipe: &Pipe,
    sending: &mut VecDeque<Sending>,
    waiting: &mut VecDeque<(u32, BlobHash, u64)>,
) -> bool {
    while sending.len() < SENDING
        && let Some((id, hash, size)) = waiting.pop_front()
    {
        match blobs.get(hash, size).await {
            Ok(bytes) => sending.push_back(Sending::blob(id, bytes)),
            Err(e) => {
                let body = BulkBody::Failed(format!("the blob cannot be read: {e}"));
                if !send(&pipe.tx, &BulkDown { id, body }).await {
                    return false;
                }
            }
        }
    }
    true
}

/// A blob or a patch on its way.
struct Sending {
    id: u32,
    bytes: Vec<u8>,
    /// What went already.
    at: usize,
    /// What follows its last chunk.
    end: BulkBody,
}

impl Sending {
    fn blob(id: u32, bytes: Vec<u8>) -> Self {
        let end = BulkBody::BlobEnd;
        Self {
            id,
            bytes,
            at: 0,
            end,
        }
    }

    fn patch(id: u32, patch: vcs::Patch) -> Self {
        let end = BulkBody::PatchEnd { cut: patch.cut };
        Self {
            id,
            bytes: patch.text,
            at: 0,
            end,
        }
    }
}

/// Sends the next chunk of the blob whose turn it is, and its end after
/// its last: false once the channel ended. Blobs take turns chunk by chunk.
async fn next_chunk(pipe: &Pipe, sending: &mut VecDeque<Sending>) -> bool {
    let Some(mut blob) = sending.pop_front() else {
        return true;
    };
    let id = blob.id;
    if blob.at < blob.bytes.len() {
        let end = (blob.at + CHUNK).min(blob.bytes.len());
        let body = BulkBody::Chunk(blob.bytes[blob.at..end].to_vec());
        if !send(&pipe.tx, &BulkDown { id, body }).await {
            return false;
        }
        blob.at = end;
    }
    if blob.at < blob.bytes.len() {
        sending.push_back(blob);
        return true;
    }
    send(&pipe.tx, &BulkDown { id, body: blob.end }).await
}

/// The patch of `path` in `session`'s changes, from its base to `at`.
async fn patch(
    root: &StoreRoot,
    session: SessionId,
    at: String,
    path: String,
    from: Option<String>,
) -> Result<vcs::Patch, String> {
    let store = match SqliteEventStore::open(root, session, Access::Reader) {
        Ok(store) => store,
        Err(OpenError::Missing(_)) => return Err("no such session".to_owned()),
        Err(e) => return Err(format!("its log cannot be opened: {e}")),
    };
    let reading = crate::daemon::changes::reading(&store)
        .await
        .map_err(|why| why.detail)?;
    // A landed session's work is in its repository, at the landed commit.
    let at = reading.landed.unwrap_or(at);
    tokio::task::spawn_blocking(move || {
        vcs::patch(
            std::path::Path::new(&reading.dir),
            (&reading.base, &at),
            (&path, from.as_deref()),
            MAX_PATCH,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("the patch cannot be read: {e}"))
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
