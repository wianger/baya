//! Bulk (design §3, §4, §5): history pages, terminal history and blobs.
//!
//! - A page reads the session's log as a reader, at most the `limit` asked
//!   for and no more than [`PAGE_BYTES`], the store reading no further: at
//!   least one event, so a large one still goes.
//! - A page of a terminal's history is its engine's.
//! - Every request is read as it comes, a Cancel among them: what one
//!   needs (a page, rows, a blob, a patch) is prepared by a task of its
//!   own, at most [`PREPARING`] at a time and blobs apart, and its answer
//!   goes when it is ready. A cancelled one sends nothing more, waiting,
//!   prepared or on its way.
//! - A blob is read whole, refused unless it hashes right and has the size
//!   its reference gives, and sent in [`CHUNK`]s, taking turns with the
//!   other blobs on their way. Past [`SENDING`] blobs read or on their
//!   way, the next ones wait their turn unread.
//! - Answers and chunks take turns: after a request or an answer, a chunk
//!   goes, so neither a stream of requests nor a large blob holds back
//!   the other.
//! - A file's patch is read from the session's workspace, cut at
//!   [`MAX_PATCH`], and sent as a blob is, ending with its own end.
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

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use core_schema::ids::{BlobHash, ImageKey, TermId};

use core_ports::{BlobStore, EventStore as _, LogPage, TerminalRuntime};
use core_schema::bulk::{
    BulkBody, BulkDown, BulkUp, CHUNK, FileEnd, FileKind, FileSource, MAX_FILE_IMAGE,
    MAX_FILE_TEXT, MAX_PAGE, MAX_PATCH, MAX_UPLOAD, PAGE_BYTES,
};
use core_schema::codec;
use core_schema::ids::{Seq, SessionId};
use core_schema::term::RowId;
use store_sqlite::{Access, OpenError, SqliteEventStore, StoreRoot};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::{AbortHandle, JoinSet};

use super::terms::Terms;
use super::{Pipe, send};

/// The most blobs on their way at once; past them, blobs wait unread.
const SENDING: usize = 4;

/// The most requests prepared at once for a client: pages read, rows
/// asked for, blobs and patches read. Past them, requests wait.
const PREPARING: usize = 4;

/// The most requests waiting for their turn: more is a client gone wrong.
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

/// Serves a client's Bulk until it ends. Requests are read all along:
/// what they need is prepared by tasks of their own, so a Cancel is taken
/// at once, and the answers and the chunks of blobs on their way take
/// turns.
///
/// # Errors
/// The client broke the protocol: a frame that is not a [`BulkUp`], a
/// chunk of no upload, or more than [`WAITING`] requests waiting.
pub(super) async fn serve<B, R>(
    root: &StoreRoot,
    blobs: &Arc<B>,
    terms: &Terms<R>,
    mut pipe: Pipe,
) -> Result<(), String>
where
    B: BlobStore + Send + Sync + 'static,
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    let mut bulk = Bulk {
        root: root.clone(),
        blobs: blobs.clone(),
        terms: terms.clone(),
        sending: VecDeque::new(),
        jobs: Jobs::default(),
        tasks: Tasks::default(),
    };
    // After a request or an answer, a chunk goes next, if one is on its way.
    let mut chunk_turn = false;
    let tx = pipe.tx.clone();
    loop {
        bulk.start();
        let chunk_first = chunk_turn && !bulk.sending.is_empty();
        tokio::select! {
            frame = pipe.rx.recv(), if !chunk_first => {
                let Some(frame) = frame else {
                    return Ok(());
                };
                chunk_turn = true;
                let up = codec::decode::<BulkUp>(&frame).map_err(|e| e.to_string())?;
                if !bulk.take(&mut pipe, up).await? {
                    return Ok(());
                }
            }
            Some(done) = bulk.jobs.running.join_next(), if !chunk_first => {
                chunk_turn = true;
                if let Ok((id, done)) = done
                    && !bulk.done(&tx, id, done).await
                {
                    return Ok(());
                }
            }
            space = tx.reserve(), if !bulk.sending.is_empty() => {
                chunk_turn = false;
                let Ok(space) = space else {
                    return Ok(());
                };
                bulk.next_chunk(space);
            }
        }
    }
}

/// A client's Bulk as it is served.
struct Bulk<B, R: TerminalRuntime> {
    root: StoreRoot,
    blobs: Arc<B>,
    terms: Terms<R>,
    /// Blobs and patches on their way, taking turns chunk by chunk.
    sending: VecDeque<Sending>,
    jobs: Jobs,
    tasks: Tasks,
}

impl<B, R> Bulk<B, R>
where
    B: BlobStore + Send + Sync + 'static,
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Takes a request: false once the channel ended.
    ///
    /// # Errors
    /// As [`serve`].
    async fn take(&mut self, pipe: &mut Pipe, up: BulkUp) -> Result<bool, String> {
        let job = match up {
            BulkUp::Sync {
                id,
                session,
                after,
                limit,
            } => (
                id,
                Job::Page {
                    session,
                    after,
                    limit,
                },
            ),
            BulkUp::Blob { id, hash, size } => (id, Job::Blob { hash, size }),
            BulkUp::Rows {
                id,
                term,
                generation,
                from,
                count,
            } => (
                id,
                Job::Rows {
                    term,
                    generation,
                    from,
                    count,
                },
            ),
            BulkUp::Patch {
                id,
                session,
                at,
                path,
                from,
            } => (
                id,
                Job::Patch {
                    session,
                    at,
                    path,
                    from,
                },
            ),
            BulkUp::Put { id, mime, size } => {
                let bytes = upload(pipe, id, size).await?;
                let body = match self.blobs.put(bytes, mime).await {
                    Ok(stored) => BulkBody::Stored(stored.hash),
                    Err(e) => BulkBody::Failed(format!("the blob cannot be stored: {e}")),
                };
                return Ok(send(&pipe.tx, &BulkDown { id, body }).await);
            }
            BulkUp::PutChunk { id, .. } => {
                return Err(format!("a chunk of upload {id}, which never began"));
            }
            BulkUp::File { id, source, around } => {
                return Ok(self
                    .tasks
                    .file(&self.root, &pipe.tx, id, source, around)
                    .await);
            }
            BulkUp::TermImage { id, term, key } => {
                return Ok(self.tasks.image(&pipe.tx, &self.terms, id, term, key).await);
            }
            BulkUp::Cancel { id } => {
                self.sending.retain(|blob| blob.id != id);
                self.jobs.cancel(id);
                self.tasks.cancel(id);
                return Ok(true);
            }
        };
        if self.jobs.waiting.len() >= WAITING {
            return Err(format!("more than {WAITING} requests waiting at once"));
        }
        self.jobs.waiting.push_back(job);
        Ok(true)
    }

    /// Starts the jobs waiting that have their turn, in the order asked:
    /// blobs while fewer than [`SENDING`] are read or on their way, the
    /// rest while fewer than [`PREPARING`] are prepared. Neither waits for
    /// the other.
    fn start(&mut self) {
        let mut i = 0;
        while let Some((_, job)) = self.jobs.waiting.get(i) {
            let blob = matches!(job, Job::Blob { .. });
            let running = self.jobs.by_id.values().filter(|r| r.0 == blob).count();
            let room = if blob {
                SENDING.saturating_sub(self.sending.len())
            } else {
                PREPARING
            };
            if running >= room {
                i += 1;
                continue;
            }
            let Some((id, job)) = self.jobs.waiting.remove(i) else {
                break;
            };
            let prepared = job.prepare(self.root.clone(), self.blobs.clone(), self.terms.clone());
            let task = self.jobs.running.spawn(async move { (id, prepared.await) });
            self.jobs.by_id.insert(id, (blob, task));
        }
    }

    /// Answers job `id`, or sets its bytes on their way: false once the
    /// channel ended. A job cancelled meanwhile sends nothing.
    async fn done(&mut self, tx: &mpsc::Sender<Vec<u8>>, id: u32, done: Done) -> bool {
        if self.jobs.by_id.remove(&id).is_none() {
            return true;
        }
        match done {
            Done::Answer(body) => send(tx, &BulkDown { id, body }).await,
            Done::Send(bytes, end) => {
                self.sending.push_back(Sending {
                    id,
                    bytes,
                    at: 0,
                    end,
                });
                true
            }
        }
    }

    /// Sends the next chunk of the blob whose turn it is, or its end after
    /// its last, through `space`. Blobs take turns chunk by chunk.
    fn next_chunk(&mut self, space: mpsc::Permit<'_, Vec<u8>>) {
        let Some(mut blob) = self.sending.pop_front() else {
            return;
        };
        let id = blob.id;
        if blob.at < blob.bytes.len() {
            let end = (blob.at + CHUNK).min(blob.bytes.len());
            let body = BulkBody::Chunk(blob.bytes[blob.at..end].to_vec());
            space.send(codec::encode(&BulkDown { id, body }));
            blob.at = end;
            // Its end goes on its next turn.
            self.sending.push_back(blob);
        } else {
            space.send(codec::encode(&BulkDown { id, body: blob.end }));
        }
    }
}

/// What a request needs prepared before it is answered.
enum Job {
    Page {
        session: SessionId,
        after: Seq,
        limit: u32,
    },
    Rows {
        term: TermId,
        generation: u64,
        from: RowId,
        count: u16,
    },
    Blob {
        hash: BlobHash,
        size: u64,
    },
    Patch {
        session: SessionId,
        at: String,
        path: String,
        from: Option<String>,
    },
}

/// A job prepared: its answer, or bytes to send in chunks and what
/// follows them.
enum Done {
    Answer(BulkBody),
    Send(Vec<u8>, BulkBody),
}

impl Job {
    async fn prepare<B, R>(self, root: StoreRoot, blobs: Arc<B>, terms: Terms<R>) -> Done
    where
        B: BlobStore + Send + Sync + 'static,
        R: TerminalRuntime + 'static,
        R::Attachment: 'static,
        R::Events: 'static,
    {
        match self {
            Self::Page {
                session,
                after,
                limit,
            } => Done::Answer(
                page(&root, session, after, limit)
                    .await
                    .unwrap_or_else(BulkBody::Failed),
            ),
            Self::Rows {
                term,
                generation,
                from,
                count,
            } => Done::Answer(
                terms
                    .rows(term, generation, from, count)
                    .await
                    .map_or_else(BulkBody::RowsRefused, BulkBody::Rows),
            ),
            Self::Blob { hash, size } => match blobs.get(hash, size).await {
                Ok(bytes) => Done::Send(bytes, BulkBody::BlobEnd),
                Err(e) => Done::Answer(BulkBody::Failed(format!("the blob cannot be read: {e}"))),
            },
            Self::Patch {
                session,
                at,
                path,
                from,
            } => match patch(&root, session, at, path, from).await {
                Ok(patch) => Done::Send(patch.text, BulkBody::PatchEnd { cut: patch.cut }),
                Err(why) => Done::Answer(BulkBody::Failed(why)),
            },
        }
    }
}

/// The jobs of a client's requests: waiting their turn, and running.
#[derive(Default)]
struct Jobs {
    waiting: VecDeque<(u32, Job)>,
    running: JoinSet<(u32, Done)>,
    /// Each running job, whether it reads a blob, and its task.
    by_id: BTreeMap<u32, (bool, AbortHandle)>,
}

impl Jobs {
    fn cancel(&mut self, id: u32) {
        self.waiting.retain(|(waiting, _)| *waiting != id);
        if let Some((_, task)) = self.by_id.remove(&id) {
            task.abort();
        }
    }
}

/// Answers `id` with why it cannot be had: false once the channel ended.
async fn refuse(tx: &mpsc::Sender<Vec<u8>>, id: u32, why: String) -> bool {
    send(
        tx,
        &BulkDown {
            id,
            body: BulkBody::Failed(why),
        },
    )
    .await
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

/// Sends image `key` of `term` as `id`.
async fn send_image<R>(
    tx: mpsc::Sender<Vec<u8>>,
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
struct Tasks {
    running: JoinSet<()>,
    by_id: BTreeMap<u32, (Kind, AbortHandle)>,
    /// Files being read: a permit is held by the read itself, off the
    /// async threads, so a cancelled read holds its place until it stops.
    reading: Arc<Semaphore>,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            running: JoinSet::new(),
            by_id: BTreeMap::new(),
            reading: Arc::new(Semaphore::new(FILES_AT_ONCE)),
        }
    }
}

impl Tasks {
    /// Starts finding and reading `source` as `id`, or answers why it
    /// cannot be: false once the channel ended.
    async fn file(
        &mut self,
        root: &StoreRoot,
        tx: &mpsc::Sender<Vec<u8>>,
        id: u32,
        source: FileSource,
        around: Option<u32>,
    ) -> bool {
        let Ok(permit) = Arc::clone(&self.reading).try_acquire_owned() else {
            let why = format!("{FILES_AT_ONCE} files are being read already");
            return refuse(tx, id, why).await;
        };
        // Found by the task too: a slow store holds back no request.
        let (root, tx) = (root.clone(), tx.clone());
        self.start(id, Kind::File, async move {
            match opened(&root, source).await {
                Ok(file) => read_file(tx, id, file, around, permit).await,
                Err(why) => {
                    refuse(&tx, id, why).await;
                }
            }
        });
        true
    }

    /// Starts sending image `key` of `term` as `id`, unless too many are
    /// on their way: false once the channel ended.
    async fn image<R>(
        &mut self,
        tx: &mpsc::Sender<Vec<u8>>,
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
        while self.running.try_join_next().is_some() {}
        self.by_id.retain(|_, (_, task)| !task.is_finished());
        self.by_id.values().filter(|(k, _)| *k == kind).count()
    }

    fn start(&mut self, id: u32, kind: Kind, task: impl Future<Output = ()> + Send + 'static) {
        let task = self.running.spawn(task);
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
            let store = log_of(root, session).await?;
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
            let store = log_of(root, session).await?;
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
    tx: mpsc::Sender<Vec<u8>>,
    id: u32,
    file: Opened,
    around: Option<u32>,
    permit: OwnedSemaphorePermit,
) {
    let (pieces, mut taken) = mpsc::channel::<Vec<u8>>(1);
    let reader = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // Cancelled, the task drops what takes the pieces: the read stops
        // at its next read of the file, even far from sending anything.
        let each = host_files::reader(
            |piece| pieces.blocking_send(piece.to_vec()).is_ok(),
            || !pieces.is_closed(),
        );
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
            // A revision read from its start to its end was all sent.
            let whole = first_line == 1 && !cut && !matches!(kind, FileKind::Binary { .. });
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
    let store = log_of(root, session).await?;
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

/// `session`'s log, opened to be read, off the async threads.
async fn log_of(root: &StoreRoot, session: SessionId) -> Result<SqliteEventStore, String> {
    let root = root.clone();
    let opened =
        tokio::task::spawn_blocking(move || SqliteEventStore::open(&root, session, Access::Reader))
            .await
            .map_err(|e| e.to_string())?;
    match opened {
        Ok(store) => Ok(store),
        Err(OpenError::Missing(_)) => Err("no such session".to_owned()),
        Err(e) => Err(format!("its log cannot be opened: {e}")),
    }
}

/// The page of `session`'s log after `after`.
async fn page(
    root: &StoreRoot,
    session: SessionId,
    after: Seq,
    limit: u32,
) -> Result<BulkBody, String> {
    let store = log_of(root, session).await?;
    let limit = limit.clamp(1, MAX_PAGE);
    // The store stops at the budget before it reads past it.
    let LogPage {
        mut events,
        mut more,
    } = store
        .read_since(after, limit, PAGE_BYTES)
        .await
        .map_err(|e| format!("its log cannot be read: {e}"))?;
    // A log written before events were bounded is still sent.
    for persisted in &mut events {
        persisted.event.bound(core_schema::bound::MAX_EVENT);
    }
    // As sent, each event carries its numbers too: the page is cut again
    // at the budget, which it passes by those alone.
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use core_ports::PortResult;
    use core_schema::event::BlobRef;
    use core_schema::ids::UnixMillis;
    use testkit::{FakeTerminalRuntime, FakeVtEngine, ManualClock, MemBlobStore};
    use tokio::sync::watch;

    use super::*;

    /// Blobs whose reads wait until the gate is open.
    struct Held {
        blobs: MemBlobStore,
        open: watch::Receiver<bool>,
    }

    impl BlobStore for Held {
        fn put(
            &self,
            bytes: Vec<u8>,
            mime: String,
        ) -> impl Future<Output = PortResult<BlobRef>> + Send {
            self.blobs.put(bytes, mime)
        }

        async fn get(&self, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
            let mut open = self.open.clone();
            let _ = open.wait_for(|open| *open).await;
            self.blobs.get(hash, size).await
        }

        fn keep(&self, hash: BlobHash) -> impl Future<Output = PortResult<bool>> + Send {
            self.blobs.keep(hash)
        }

        fn sweep(
            &self,
            marked: BTreeSet<BlobHash>,
            grace: Duration,
        ) -> impl Future<Output = PortResult<u32>> + Send {
            self.blobs.sweep(marked, grace)
        }
    }

    /// A client's Bulk, served; a blob of three chunks stored.
    struct Rig {
        up: mpsc::Sender<Vec<u8>>,
        down: mpsc::Receiver<Vec<u8>>,
        blob: (BlobHash, u64),
        open: watch::Sender<bool>,
        _dir: tempfile::TempDir,
    }

    async fn rig(open: bool) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = StoreRoot::new(dir.path().join("data"));
        let blobs = MemBlobStore::new(ManualClock::new(UnixMillis(1)));
        let stored = blobs
            .put(vec![7; 2 * CHUNK + 1], String::new())
            .await
            .unwrap();
        let (gate, held) = watch::channel(open);
        let blobs = Arc::new(Held { blobs, open: held });
        let engines: super::super::vt::Engines =
            Arc::new(|term, cols, rows| Box::new(FakeVtEngine::new(term, cols, rows)));
        let terms = Terms::start(FakeTerminalRuntime::default(), engines, "/r".to_owned());
        let (up, rx) = mpsc::channel(64);
        let (tx, down) = mpsc::channel(64);
        tokio::spawn(async move { serve(&root, &blobs, &terms, Pipe { tx, rx }).await });
        Rig {
            up,
            down,
            blob: (stored.hash, stored.size),
            open: gate,
            _dir: dir,
        }
    }

    impl Rig {
        async fn ask(&self, up: &BulkUp) {
            self.up.send(codec::encode(up)).await.unwrap();
        }

        fn blob(&self, id: u32) -> BulkUp {
            let (hash, size) = self.blob;
            BulkUp::Blob { id, hash, size }
        }

        async fn next(&mut self) -> BulkDown {
            let frame = tokio::time::timeout(Duration::from_secs(5), self.down.recv())
                .await
                .expect("an answer in time")
                .expect("the channel open");
            codec::decode(&frame).unwrap()
        }
    }

    /// A page of a session this host does not have: answered at once.
    fn sync(id: u32) -> BulkUp {
        BulkUp::Sync {
            id,
            session: SessionId([3; 16]),
            after: Seq(0),
            limit: 1,
        }
    }

    #[tokio::test]
    async fn a_slow_blob_read_holds_back_no_answer_and_is_cancelled_at_once() {
        let mut rig = rig(false).await;
        rig.ask(&rig.blob(1)).await;
        rig.ask(&sync(2)).await;
        assert_eq!(rig.next().await.id, 2, "the page waited for the blob");

        rig.ask(&BulkUp::Cancel { id: 1 }).await;
        rig.ask(&sync(3)).await;
        assert_eq!(rig.next().await.id, 3);
        rig.open.send_replace(true);
        let more = tokio::time::timeout(Duration::from_millis(300), rig.down.recv()).await;
        assert!(more.is_err(), "the cancelled blob was sent");
    }

    #[tokio::test]
    async fn a_stream_of_requests_holds_back_no_blob() {
        let mut rig = rig(true).await;
        rig.ask(&rig.blob(1)).await;
        for id in 2..40 {
            rig.ask(&sync(id)).await;
        }
        let mut answered = 0;
        loop {
            let down = rig.next().await;
            match down.body {
                BulkBody::BlobEnd => break,
                BulkBody::Chunk(_) => assert_eq!(down.id, 1),
                _ => answered += 1,
            }
        }
        assert!(answered < 12, "{answered} answers went before the blob");
    }
}
