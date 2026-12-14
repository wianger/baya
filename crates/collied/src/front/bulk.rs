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
//! - A file for a viewer is read by its own task, a piece ahead of what
//!   the connection takes, so a slow client slows the reading; cancelled,
//!   or once the client is gone, the reading stops. At most
//!   [`FILES_AT_ONCE`] are read at a time.
//! - A terminal image is fetched by its own task (from the host's image
//!   store, or its terminal) and sent in chunks; at most
//!   [`IMAGES_AT_ONCE`] at a time. Cancelled, or once the client is gone,
//!   nothing more is sent.

use std::collections::VecDeque;

use core_schema::ids::{BlobHash, ImageKey, TermId};

use core_ports::{BlobStore, EventStore as _, TerminalRuntime};
use core_schema::bulk::{
    BulkBody, BulkDown, BulkUp, CHUNK, FileEnd, FileKind, FileSource, MAX_FILE_IMAGE,
    MAX_FILE_TEXT, MAX_PAGE, MAX_PATCH, MAX_UPLOAD, PAGE_BYTES,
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

/// The most files read for one client at a time.
const FILES_AT_ONCE: usize = 4;

/// The most terminal images fetched for one client at a time.
const IMAGES_AT_ONCE: usize = 8;

/// What a viewer is sent of a file.
const LIMITS: host_files::Limits = host_files::Limits {
    text: MAX_FILE_TEXT,
    image: MAX_FILE_IMAGE,
};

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
    let mut tasks = Tasks::default();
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
                let body = page(root, session, after, limit).await;
                let body = body.unwrap_or_else(BulkBody::Failed);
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
                let rows = terms.rows(term, generation, from, count).await;
                let body = rows.map_or_else(BulkBody::RowsRefused, BulkBody::Rows);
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
                Err(why) => refuse(&pipe.tx, id, why).await,
            },
            BulkUp::File { id, source, around } => {
                tasks.file(root, &pipe.tx, id, source, around).await
            }
            BulkUp::TermImage { id, term, key } => {
                tasks.image(&pipe.tx, terms, id, term, key).await
            }
            BulkUp::Cancel { id } => {
                sending.retain(|blob| blob.id != id);
                waiting_blobs.retain(|(waiting, ..)| *waiting != id);
                tasks.cancel(id);
                true
            }
        };
        if !answered {
            return Ok(());
        }
    }
}

/// Answers `id` with why it cannot be had: false once the channel ended.
async fn refuse(tx: &tokio::sync::mpsc::Sender<Vec<u8>>, id: u32, why: String) -> bool {
    send(
        tx,
        &BulkDown {
            id,
            body: BulkBody::Failed(why),
        },
    )
    .await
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

/// Sends image `key` of `term` as `id`.
async fn send_image<R>(
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    terms: Terms<R>,
    id: u32,
    term: TermId,
    key: ImageKey,
) where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    let body = match terms.image(term, key).await {
        Ok(png) => {
            for chunk in png.chunks(CHUNK) {
                let body = BulkBody::Chunk(chunk.to_vec());
                if !send(&tx, &BulkDown { id, body }).await {
                    return;
                }
            }
            BulkBody::ImageEnd
        }
        Err(refused) => BulkBody::ImageRefused(refused),
    };
    send(&tx, &BulkDown { id, body }).await;
}

/// What a task sends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Image,
}

/// Tasks sending files and images for a client, by request. Dropped with
/// its connection, every one stops.
#[derive(Default)]
struct Tasks {
    tasks: tokio::task::JoinSet<()>,
    by_id: std::collections::BTreeMap<u32, (Kind, tokio::task::AbortHandle)>,
}

impl Tasks {
    /// Starts reading `source` as `id`, or answers why it cannot be: false
    /// once the channel ended.
    async fn file(
        &mut self,
        root: &StoreRoot,
        tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
        id: u32,
        source: FileSource,
        around: Option<u32>,
    ) -> bool {
        if self.running(Kind::File) >= FILES_AT_ONCE {
            let why = format!("{FILES_AT_ONCE} files are being read already");
            return refuse(tx, id, why).await;
        }
        match opened(root, source).await {
            Ok(file) => {
                self.start(id, Kind::File, read_file(tx.clone(), id, file, around));
                true
            }
            Err(why) => refuse(tx, id, why).await,
        }
    }

    /// Starts sending image `key` of `term` as `id`, unless too many are
    /// on their way: false once the channel ended.
    async fn image<R>(
        &mut self,
        tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
        terms: &Terms<R>,
        id: u32,
        term: TermId,
        key: ImageKey,
    ) -> bool
    where
        R: TerminalRuntime + 'static,
        R::Attachment: 'static,
        R::Events: 'static,
    {
        if self.running(Kind::Image) >= IMAGES_AT_ONCE {
            let why = format!("{IMAGES_AT_ONCE} images are on their way already");
            return refuse(tx, id, why).await;
        }
        let task = send_image(tx.clone(), terms.clone(), id, term, key);
        self.start(id, Kind::Image, task);
        true
    }

    fn running(&mut self, kind: Kind) -> usize {
        while self.tasks.try_join_next().is_some() {}
        self.by_id.retain(|_, (_, task)| !task.is_finished());
        self.by_id.values().filter(|(k, _)| *k == kind).count()
    }

    fn start(&mut self, id: u32, kind: Kind, task: impl Future<Output = ()> + Send + 'static) {
        let task = self.tasks.spawn(task);
        self.by_id.insert(id, (kind, task));
    }

    fn cancel(&mut self, id: u32) {
        if let Some((_, task)) = self.by_id.remove(&id) {
            task.abort();
        }
    }
}

/// A file a viewer asked for, found.
enum Opened {
    Path(std::path::PathBuf),
    /// `path` in `at`, in the repository or workspace `dir`.
    Revision {
        dir: String,
        at: String,
        path: String,
    },
}

/// Where `source` is, refused when it cannot be.
async fn opened(root: &StoreRoot, source: FileSource) -> Result<Opened, String> {
    let store = |session| match SqliteEventStore::open(root, session, Access::Reader) {
        Ok(store) => Ok(store),
        Err(OpenError::Missing(_)) => Err("no such session".to_owned()),
        Err(e) => Err(format!("its log cannot be opened: {e}")),
    };
    match source {
        FileSource::Absolute { path } => {
            let path = std::path::PathBuf::from(path);
            if path.is_absolute() {
                Ok(Opened::Path(path))
            } else {
                Err(format!("{} is not an absolute path", path.display()))
            }
        }
        FileSource::Workspace {
            session,
            root: index,
            path,
        } => {
            let store = store(session)?;
            let workspace = &store.origin().workspace;
            let base = std::iter::once(&workspace.path)
                .chain(&workspace.dirs)
                .nth(usize::from(index))
                .ok_or_else(|| format!("the session has no folder {index}"))?;
            host_files::inside(std::path::Path::new(base), &path)
                .map(Opened::Path)
                .ok_or_else(|| format!("{path} leads out of its folder"))
        }
        FileSource::Revision { session, at, path } => {
            let store = store(session)?;
            let reading = crate::daemon::changes::reading(&store)
                .await
                .map_err(|why| why.detail)?;
            // Once landed, what was reviewed is the landed commit; its base
            // stays what it was.
            let at = match reading.landed {
                Some(landed) if at != reading.base => landed,
                _ => at,
            };
            Ok(Opened::Revision {
                dir: reading.dir,
                at,
                path,
            })
        }
    }
}

/// Reads `file` and sends it as `id`: its pieces as they are read, then
/// how it went.
async fn read_file(
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    id: u32,
    file: Opened,
    around: Option<u32>,
) {
    let (pieces, mut taken) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let reader = tokio::task::spawn_blocking(move || {
        let each = |piece: &[u8]| pieces.blocking_send(piece.to_vec()).is_ok();
        match file {
            Opened::Path(path) => host_files::view_file(&path, LIMITS, around, each)
                .map(|read| read.map(|r| (r.viewed, Some(r.size), r.changed)))
                .map_err(|e| format!("{}: {e}", path.display())),
            Opened::Revision { dir, at, path } => {
                let name = path.rsplit('/').next().unwrap_or_default().to_owned();
                let open = || {
                    vcs::file_at(std::path::Path::new(&dir), &at, &path)
                        .map_err(std::io::Error::other)
                };
                host_files::view(open, &name, LIMITS, around, each)
                    .map(|read| read.map(|viewed| (viewed, None, false)))
                    .map_err(|e| format!("{path} as of {at}: {e}"))
            }
        }
    });
    let mut sent = 0u64;
    while let Some(piece) = taken.recv().await {
        sent += piece.len() as u64;
        if !send(
            &tx,
            &BulkDown {
                id,
                body: BulkBody::Chunk(piece),
            },
        )
        .await
        {
            return;
        }
    }
    let body = match reader.await {
        Ok(Ok(Some((viewed, size, changed)))) => {
            let (kind, first_line, cut) = match viewed {
                host_files::Viewed::Text { first_line, cut } => (FileKind::Text, first_line, cut),
                host_files::Viewed::Image { mime } => (
                    FileKind::Image {
                        mime: mime.to_owned(),
                    },
                    1,
                    false,
                ),
                host_files::Viewed::Binary { mime } => (
                    FileKind::Binary {
                        mime: mime.map(str::to_owned),
                    },
                    1,
                    false,
                ),
            };
            // A revision read to its end was all sent.
            let whole = !cut && !matches!(kind, FileKind::Binary { .. });
            BulkBody::FileEnd(FileEnd {
                size: size.or_else(|| whole.then_some(sent)),
                kind,
                first_line,
                cut,
                changed,
            })
        }
        // Stopped: no one waits for it.
        Ok(Ok(None)) => return,
        Ok(Err(why)) => BulkBody::Failed(why),
        Err(e) => BulkBody::Failed(format!("reading it failed: {e}")),
    };
    let _ = send(&tx, &BulkDown { id, body }).await;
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
    // A log written before events were bounded is still sent.
    for persisted in &mut events {
        persisted.event.bound(core_schema::bound::MAX_EVENT);
    }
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
