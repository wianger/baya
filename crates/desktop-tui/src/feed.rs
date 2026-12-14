//! What the desktop shows, read straight from the host (design §10):
//! every session's log, opened `query_only`, and every running worker,
//! subscribed to directly. Nothing goes through collied, so the desktop
//! keeps refreshing while it restarts.
//!
//! A scan every [`SCAN_EVERY`] finds new and deleted logs and workers that
//! came or went. A session's log is read whole once; its worker, whenever
//! one runs, is subscribed to from the last persisted event the desktop
//! has, so it misses nothing and sees nothing twice. A log that changed
//! while no worker of it was followed, as when one started and ended
//! between two scans, is read on from there.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use core_ports::{EventStore as _, PortError, SessionOrigin, WorkerEndpoint, WorkerIpc};
use core_schema::event::Persisted;
use core_schema::ids::{Seq, SessionId, UnixMillis};
use core_schema::live::LiveBody;
use core_schema::worker::{FromWorker, WorkerError, WorkerReply, WorkerRequest};
use ipc_local::presence::{self, Found};
use ipc_local::worker::{self, CallError, Frames, Heard, Link};
use store_sqlite::{Access, SqliteEventStore, StoreRoot, read_all};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// How often the host is looked over for sessions and workers.
pub const SCAN_EVERY: Duration = Duration::from_secs(1);

/// Events read at a time when a log is read on.
const READ_ON_PAGE: u32 = 512;
/// And at most this many bytes of them, past the first.
const READ_ON_BYTES: usize = 4 << 20;

/// When `session`'s log and its write-ahead file were last written, and
/// their sizes: what shows that the log changed.
type Written = [Option<(SystemTime, u64)>; 2];

fn written(store: &StoreRoot, session: SessionId) -> Written {
    let log = store.session_path(session);
    let mut wal = log.clone().into_os_string();
    wal.push("-wal");
    [log, PathBuf::from(wal)].map(|path| {
        std::fs::metadata(path)
            .and_then(|m| Ok((m.modified()?, m.len())))
            .ok()
    })
}

/// What the feed has to say.
#[derive(Debug)]
pub enum Update {
    /// A session's log, read whole; it comes first for every session.
    Loaded(Box<Loaded>),
    /// The session's log is gone.
    Removed(SessionId),
    /// Its worker runs, and is called through `link`; what it says
    /// follows, starting with everything persisted since [`Loaded`].
    Live { session: SessionId, link: Link },
    /// The worker said this.
    Said {
        session: SessionId,
        body: Box<LiveBody>,
    },
    /// Everything the worker had persisted has been said.
    CaughtUp(SessionId),
    /// The worker is gone; the log is all there is until another runs.
    Stopped(SessionId),
    /// Something could not be read: shown, then tried again later.
    Trouble(String),
}

#[derive(Debug)]
pub struct Loaded {
    pub origin: SessionOrigin,
    pub events: Vec<Persisted>,
    /// When the log was last written.
    pub touched: UnixMillis,
}

enum Ask {
    Resync(SessionId),
}

/// A handle on a running feed; dropping it stops the feed.
#[derive(Debug)]
pub struct Feed {
    asks: mpsc::UnboundedSender<Ask>,
}

impl std::fmt::Debug for Ask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resync(session) => write!(f, "Resync({session:?})"),
        }
    }
}

impl Feed {
    /// Starts reading the host whose data directory is `root`.
    #[must_use]
    pub fn start<I>(root: PathBuf, ipc: I) -> (Self, mpsc::UnboundedReceiver<Update>)
    where
        I: WorkerIpc + Clone + 'static,
        I::Stream: 'static,
    {
        let (asks, asked) = mpsc::unbounded_channel();
        let (updates, received) = mpsc::unbounded_channel();
        let scanner = Scanner {
            workers_dir: root.join("run").join("workers"),
            store: StoreRoot::new(root),
            ipc,
            updates,
            sessions: BTreeMap::new(),
            troubled: BTreeSet::new(),
        };
        tokio::spawn(scanner.run(asked));
        (Self { asks }, received)
    }

    /// Follows `session`'s worker afresh: live text that did not line up
    /// is sent again whole.
    pub fn resync(&self, session: SessionId) {
        let _ = self.asks.send(Ask::Resync(session));
    }
}

struct Known {
    /// The newest persisted event passed on.
    seen: Arc<AtomicU64>,
    following: Option<AbortHandle>,
    /// The log's files as of the last read.
    written: Written,
}

impl Drop for Known {
    fn drop(&mut self) {
        if let Some(follow) = self.following.take() {
            follow.abort();
        }
    }
}

struct Scanner<I> {
    store: StoreRoot,
    workers_dir: PathBuf,
    ipc: I,
    updates: mpsc::UnboundedSender<Update>,
    sessions: BTreeMap<SessionId, Known>,
    /// What was reported and not yet resolved, so it is reported once.
    troubled: BTreeSet<String>,
}

impl<I> Scanner<I>
where
    I: WorkerIpc + Clone + 'static,
    I::Stream: 'static,
{
    async fn run(mut self, mut asked: mpsc::UnboundedReceiver<Ask>) {
        let mut ticks = tokio::time::interval(SCAN_EVERY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticks.tick() => self.scan().await,
                ask = asked.recv() => match ask {
                    Some(Ask::Resync(session)) => self.resync(session).await,
                    None => return,
                },
            }
            if self.updates.is_closed() {
                return;
            }
        }
    }

    fn trouble(&mut self, what: String) {
        if self.troubled.insert(what.clone()) {
            let _ = self.updates.send(Update::Trouble(what));
        }
    }

    async fn scan(&mut self) {
        let store = self.store.clone();
        let ids = match tokio::task::spawn_blocking(move || store.session_ids()).await {
            Ok(Ok(ids)) => ids,
            Ok(Err(e)) => {
                return self.trouble(format!("{}: {e}", self.store.sessions_dir().display()));
            }
            Err(e) => return self.trouble(e.to_string()),
        };
        let ids: BTreeSet<SessionId> = ids.into_iter().collect();
        let gone: Vec<SessionId> = self
            .sessions
            .keys()
            .filter(|id| !ids.contains(id))
            .copied()
            .collect();
        for session in gone {
            self.sessions.remove(&session);
            let _ = self.updates.send(Update::Removed(session));
        }
        for &session in &ids {
            if !self.sessions.contains_key(&session) {
                self.load(session).await;
            }
        }
        self.catch_up().await;
        let dir = self.workers_dir.clone();
        let found = match tokio::task::spawn_blocking(move || presence::scan(&dir)).await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => return self.trouble(e.to_string()),
            Err(e) => return self.trouble(e.to_string()),
        };
        for found in found {
            if let Found::Live { session, record } = found {
                self.follow(session, WorkerEndpoint(record.endpoint));
            }
        }
    }

    async fn load(&mut self, session: SessionId) {
        // Before reading: a write meanwhile shows as a change next scan.
        let written = written(&self.store, session);
        let store = self.store.clone();
        let opened = tokio::task::spawn_blocking(move || {
            SqliteEventStore::open(&store, session, Access::Reader)
        })
        .await;
        let log = match opened {
            Ok(Ok(log)) => log,
            Ok(Err(e)) => return self.trouble(e.to_string()),
            Err(e) => return self.trouble(e.to_string()),
        };
        let events = match read_all(&log).await {
            Ok(events) => events,
            Err(e) => {
                return self.trouble(format!(
                    "{}: {e}",
                    self.store.session_path(session).display()
                ));
            }
        };
        let touched = match log.meta().await {
            Ok(meta) => meta.map_or(log.origin().created_at, |m| m.updated_at),
            Err(e) => {
                return self.trouble(format!(
                    "{}: {e}",
                    self.store.session_path(session).display()
                ));
            }
        };
        let seen = events.iter().map(|e| e.updated_seq.0).max().unwrap_or(0);
        self.sessions.insert(
            session,
            Known {
                seen: Arc::new(AtomicU64::new(seen)),
                following: None,
                written,
            },
        );
        let _ = self.updates.send(Update::Loaded(Box::new(Loaded {
            origin: log.origin().clone(),
            events,
            touched,
        })));
    }

    /// Reads on the logs that changed while no worker of theirs was
    /// followed.
    async fn catch_up(&mut self) {
        let unfollowed: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, k)| k.following.as_ref().is_none_or(AbortHandle::is_finished))
            .map(|(id, _)| *id)
            .collect();
        for session in unfollowed {
            let now = written(&self.store, session);
            let Some(known) = self.sessions.get_mut(&session) else {
                continue;
            };
            if now == known.written {
                continue;
            }
            let after = Seq(known.seen.load(Ordering::SeqCst));
            match self.read_on(session, after).await {
                Ok(events) => {
                    if let Some(known) = self.sessions.get_mut(&session) {
                        known.written = now;
                        for persisted in events {
                            known
                                .seen
                                .fetch_max(persisted.updated_seq.0, Ordering::SeqCst);
                            let _ = self.updates.send(Update::Said {
                                session,
                                body: Box::new(LiveBody::Event(persisted)),
                            });
                        }
                    }
                }
                Err(e) => self.trouble(format!(
                    "{}: {e}",
                    self.store.session_path(session).display()
                )),
            }
        }
    }

    /// What `session`'s log holds after `after`.
    async fn read_on(&self, session: SessionId, after: Seq) -> Result<Vec<Persisted>, String> {
        let store = self.store.clone();
        let log = tokio::task::spawn_blocking(move || {
            SqliteEventStore::open(&store, session, Access::Reader)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        let mut events = Vec::new();
        let mut after = after;
        loop {
            let page = log
                .read_since(after, READ_ON_PAGE, READ_ON_BYTES)
                .await
                .map_err(|e| e.to_string())?;
            let Some(last) = page.events.last().map(|p| p.updated_seq) else {
                return Ok(events);
            };
            after = last;
            events.extend(page.events);
            if !page.more {
                return Ok(events);
            }
        }
    }

    /// Subscribes to `session`'s worker unless already following it.
    fn follow(&mut self, session: SessionId, endpoint: WorkerEndpoint) {
        let Some(known) = self.sessions.get_mut(&session) else {
            // Its log shows up on the next scan; the worker is followed then.
            return;
        };
        if known
            .following
            .as_ref()
            .is_some_and(|follow| !follow.is_finished())
        {
            return;
        }
        let ipc = self.ipc.clone();
        let seen = known.seen.clone();
        let updates = self.updates.clone();
        let task = tokio::spawn(async move {
            let why = follow(&ipc, session, &endpoint, &seen, &updates).await;
            if let Err(e) = why {
                // A worker that just exited is no trouble; the scan says so.
                if !matches!(e, PortError::Closed) {
                    let _ = updates.send(Update::Trouble(format!(
                        "session {}: {e}",
                        core_schema::hex::hex(&session.0)
                    )));
                }
            }
            let _ = updates.send(Update::Stopped(session));
        });
        known.following = Some(task.abort_handle());
    }

    async fn resync(&mut self, session: SessionId) {
        let Some(known) = self.sessions.get_mut(&session) else {
            return;
        };
        if let Some(follow) = known.following.take() {
            follow.abort();
        }
        let dir = self.workers_dir.clone();
        if let Ok(Ok(Found::Live { record, .. })) =
            tokio::task::spawn_blocking(move || presence::probe(&dir, session)).await
        {
            self.follow(session, WorkerEndpoint(record.endpoint));
        }
    }
}

/// Follows one worker until it ends.
async fn follow<I>(
    ipc: &I,
    session: SessionId,
    endpoint: &WorkerEndpoint,
    seen: &Arc<AtomicU64>,
    updates: &mpsc::UnboundedSender<Update>,
) -> Result<(), PortError>
where
    I: WorkerIpc,
    I::Stream: 'static,
{
    let (sink, source) = worker::open(ipc, session, endpoint).await?;
    let after = Seq(seen.load(Ordering::SeqCst));
    worker::serve(sink, Frames::read(source), |heard| match heard {
        Heard::Connected(link) => {
            let subscription = link.clone();
            let caught_up = updates.clone();
            tokio::spawn(async move {
                let subscribe = WorkerRequest::Subscribe {
                    after,
                    arbiter: false,
                    live: true,
                };
                if let Ok(WorkerReply::CaughtUp { .. }) = subscription.call(subscribe).await {
                    let _ = caught_up.send(Update::CaughtUp(session));
                }
            });
            let _ = updates.send(Update::Live { session, link });
        }
        Heard::Said(said) => {
            if let FromWorker::Live(body) = *said {
                if let LiveBody::Event(event) = &body {
                    seen.fetch_max(event.updated_seq.0, Ordering::SeqCst);
                }
                let _ = updates.send(Update::Said {
                    session,
                    body: Box::new(body),
                });
            }
        }
    })
    .await
}

/// What a call to a worker came to, in words.
#[must_use]
pub fn describe(error: &CallError) -> String {
    match error {
        CallError::Gone => "the session's worker is gone".to_owned(),
        CallError::Worker(WorkerError::Stale | WorkerError::AlreadyResolved) => {
            "that was already decided elsewhere".to_owned()
        }
        CallError::Worker(e) => format!("the worker refused: {e:?}"),
    }
}
