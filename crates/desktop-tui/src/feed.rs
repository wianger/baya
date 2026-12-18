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

/// How long a worker has to take the desktop's connection and answer its
/// subscription; past it, the worker is said to be unreachable.
pub const JOIN_WITHIN: Duration = Duration::from_secs(10);

/// How often a log no worker is followed for is read on whatever its
/// files say: their times and sizes are only a hint.
pub const RECONCILE_EVERY: Duration = Duration::from_secs(30);

/// Logs read whole at once: the disk is shared with the agents.
const LOADS_AT_ONCE: usize = 2;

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
    /// follows, starting with everything persisted since [`Loaded`]. Each
    /// time the desktop follows a worker is a new `generation`: what an
    /// older one says late is not taken.
    Live {
        session: SessionId,
        generation: u64,
        link: Link,
    },
    /// The worker said this (`generation`), or the log holds it (0).
    Said {
        session: SessionId,
        generation: u64,
        body: Box<LiveBody>,
    },
    /// Everything the worker had persisted has been said.
    CaughtUp { session: SessionId, generation: u64 },
    /// The worker is gone, or could not be joined (`why`); the log is all
    /// there is until another runs.
    Stopped {
        session: SessionId,
        generation: u64,
        why: Option<String>,
    },
    /// Something could not be read: shown, then tried again later.
    Trouble(String),
    /// Every session that could be shown first is loaded: those whose
    /// workers run (a decision may wait in them) and the one written
    /// last. The rest follow.
    Ready,
    /// Every session on the host was listed and tried: these are all
    /// there are. Never said when they could not be listed.
    Scanned(BTreeSet<SessionId>),
}

/// A session's log, read whole and reduced off the desk's thread.
#[derive(Debug)]
pub struct Loaded {
    pub origin: SessionOrigin,
    pub reduced: core_reducer::Session,
    /// When the log was last written.
    pub touched: UnixMillis,
}

impl Loaded {
    /// `events` of the session `origin`, reduced.
    #[must_use]
    pub fn new(origin: SessionOrigin, events: Vec<Persisted>, touched: UnixMillis) -> Self {
        let reduced = events.into_iter().fold(
            core_reducer::Session::default(),
            core_reducer::Session::reduce,
        );
        Self {
            origin,
            reduced,
            touched,
        }
    }
}

/// A log read whole, and where reading it on starts.
struct Read {
    session: SessionId,
    written: Written,
    seen: u64,
    loaded: Loaded,
}

/// Reads `session`'s log whole and reduces it, off the runtime's threads;
/// why not, with whose log it was.
async fn read_log(store: StoreRoot, session: SessionId) -> Result<Read, (SessionId, String)> {
    read_whole(store, session).await.map_err(|e| (session, e))
}

async fn read_whole(store: StoreRoot, session: SessionId) -> Result<Read, String> {
    // Before reading: a write meanwhile shows as a change next scan.
    let written = written(&store, session);
    let path = store.session_path(session);
    let opened = tokio::task::spawn_blocking(move || {
        SqliteEventStore::open(&store, session, Access::Reader)
    })
    .await;
    let log = match opened {
        Ok(Ok(log)) => log,
        Ok(Err(e)) => return Err(e.to_string()),
        Err(e) => return Err(e.to_string()),
    };
    let events = read_all(&log)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let touched = match log.meta().await {
        Ok(meta) => meta.map_or(log.origin().created_at, |m| m.updated_at),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let seen = events.iter().map(|e| e.updated_seq.0).max().unwrap_or(0);
    let origin = log.origin().clone();
    let loaded = tokio::task::spawn_blocking(move || Loaded::new(origin, events, touched))
        .await
        .map_err(|e| e.to_string())?;
    Ok(Read {
        session,
        written,
        seen,
        loaded,
    })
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
            generation: 0,
            announced: false,
            listed: false,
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
    /// The worker followed, and which time the desktop followed it.
    following: Option<(u64, AbortHandle)>,
    /// The log's files as of the last read.
    written: Written,
    /// When the log was last read on; `None` makes the next scan read it
    /// whatever its files say, as after a worker was followed.
    read: Option<std::time::Instant>,
}

impl Known {
    fn is_following(&self) -> bool {
        self.following
            .as_ref()
            .is_some_and(|(_, follow)| !follow.is_finished())
    }
}

impl Drop for Known {
    fn drop(&mut self) {
        if let Some((_, follow)) = self.following.take() {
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
    /// The last generation given to a follow.
    generation: u64,
    /// [`Update::Ready`] was sent.
    announced: bool,
    /// [`Update::Scanned`] was sent.
    listed: bool,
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
                _ = ticks.tick() => {
                    self.scan().await;
                    // Read through, even where something could not be.
                    self.announce();
                }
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

    fn announce(&mut self) {
        if !std::mem::replace(&mut self.announced, true) {
            let _ = self.updates.send(Update::Ready);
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
        // Workers first: their sessions load first, and are followed as
        // soon as they are.
        let dir = self.workers_dir.clone();
        let found = match tokio::task::spawn_blocking(move || presence::scan(&dir)).await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => {
                self.trouble(e.to_string());
                Vec::new()
            }
            Err(e) => {
                self.trouble(e.to_string());
                Vec::new()
            }
        };
        let live: BTreeMap<SessionId, WorkerEndpoint> = found
            .into_iter()
            .filter_map(|found| match found {
                Found::Live { session, record } => Some((session, WorkerEndpoint(record.endpoint))),
                _ => None,
            })
            .collect();
        self.load(&ids, &live).await;
        if !std::mem::replace(&mut self.listed, true) {
            let _ = self.updates.send(Update::Scanned(ids.clone()));
        }
        self.catch_up().await;
        for (session, endpoint) in live {
            self.follow(session, endpoint);
        }
    }

    /// Reads the logs of `ids` not read yet: those whose workers run
    /// first, then the newest written; a few at a time. Once those that
    /// could be shown first are read, the desk is told.
    async fn load(
        &mut self,
        ids: &BTreeSet<SessionId>,
        live: &BTreeMap<SessionId, WorkerEndpoint>,
    ) {
        let mut new: Vec<(bool, Option<SystemTime>, SessionId)> = ids
            .iter()
            .filter(|id| !self.sessions.contains_key(id))
            .map(|&id| {
                let [log, wal] = written(&self.store, id);
                let at = [log, wal].into_iter().flatten().map(|(t, _)| t).max();
                (!live.contains_key(&id), at, id)
            })
            .collect();
        // Live first; then newest first.
        new.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        // What has to be read before the desk can choose what to show.
        let mut firsts: BTreeSet<SessionId> = new
            .iter()
            .take_while(|(later, ..)| !later)
            .map(|(.., id)| *id)
            .collect();
        if let Some((.., newest)) = new.iter().find(|(later, ..)| *later) {
            firsts.insert(*newest);
        }
        let mut order = new.into_iter().map(|(.., id)| id);
        let mut reading = tokio::task::JoinSet::new();
        loop {
            while reading.len() < LOADS_AT_ONCE {
                let Some(session) = order.next() else { break };
                reading.spawn(read_log(self.store.clone(), session));
            }
            let Some(joined) = reading.join_next().await else {
                break;
            };
            let session = match joined {
                Ok(Ok(read)) => {
                    let session = read.session;
                    self.sessions.insert(
                        session,
                        Known {
                            seen: Arc::new(AtomicU64::new(read.seen)),
                            following: None,
                            written: read.written,
                            read: Some(std::time::Instant::now()),
                        },
                    );
                    let _ = self.updates.send(Update::Loaded(Box::new(read.loaded)));
                    // Its worker, from where the log ends.
                    if let Some(endpoint) = live.get(&session) {
                        self.follow(session, endpoint.clone());
                    }
                    Some(session)
                }
                Ok(Err((session, e))) => {
                    self.trouble(e);
                    Some(session)
                }
                Err(e) => {
                    self.trouble(e.to_string());
                    None
                }
            };
            if let Some(session) = session {
                firsts.remove(&session);
            }
            if firsts.is_empty() {
                self.announce();
            }
        }
    }

    /// Reads on the logs no worker of theirs is followed for: those whose
    /// files changed, those last followed, and every one now and then.
    async fn catch_up(&mut self) {
        let unfollowed: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, k)| !k.is_following())
            .map(|(id, _)| *id)
            .collect();
        for session in unfollowed {
            let now = written(&self.store, session);
            let Some(known) = self.sessions.get_mut(&session) else {
                continue;
            };
            let due = known
                .read
                .is_none_or(|read| read.elapsed() >= RECONCILE_EVERY);
            if now == known.written && !due {
                continue;
            }
            let after = Seq(known.seen.load(Ordering::SeqCst));
            match self.read_on(session, after).await {
                Ok(events) => {
                    if let Some(known) = self.sessions.get_mut(&session) {
                        known.written = now;
                        known.read = Some(std::time::Instant::now());
                        for persisted in events {
                            known
                                .seen
                                .fetch_max(persisted.updated_seq.0, Ordering::SeqCst);
                            let _ = self.updates.send(Update::Said {
                                session,
                                generation: 0,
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
        if known.is_following() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        // Whatever it persisted is read from the log once it ends.
        known.read = None;
        let ipc = self.ipc.clone();
        let seen = known.seen.clone();
        let updates = self.updates.clone();
        let task = tokio::spawn(async move {
            let ended = follow(&ipc, (session, generation), &endpoint, &seen, &updates).await;
            // A worker that just exited stopped; one that could not be
            // joined says why.
            let why = match ended {
                Ok(()) | Err(Ended::Port(PortError::Closed)) => None,
                Err(Ended::Port(e)) => Some(e.to_string()),
                Err(Ended::Refused(why)) => Some(why),
            };
            let _ = updates.send(Update::Stopped {
                session,
                generation,
                why,
            });
        });
        known.following = Some((generation, task.abort_handle()));
    }

    async fn resync(&mut self, session: SessionId) {
        let Some(known) = self.sessions.get_mut(&session) else {
            return;
        };
        // The follow ended here says so itself, as it cannot once aborted.
        if let Some((generation, follow)) = known.following.take() {
            follow.abort();
            known.read = None;
            let _ = self.updates.send(Update::Stopped {
                session,
                generation,
                why: None,
            });
        }
        let dir = self.workers_dir.clone();
        if let Ok(Ok(Found::Live { record, .. })) =
            tokio::task::spawn_blocking(move || presence::probe(&dir, session)).await
        {
            self.follow(session, WorkerEndpoint(record.endpoint));
        }
    }
}

/// Why following a worker ended.
enum Ended {
    Port(PortError),
    /// It took the connection but not the subscription.
    Refused(String),
}

/// Follows one worker until it ends: joined within [`JOIN_WITHIN`], or
/// given up on.
async fn follow<I>(
    ipc: &I,
    (session, generation): (SessionId, u64),
    endpoint: &WorkerEndpoint,
    seen: &Arc<AtomicU64>,
    updates: &mpsc::UnboundedSender<Update>,
) -> Result<(), Ended>
where
    I: WorkerIpc,
    I::Stream: 'static,
{
    let (sink, source) = tokio::time::timeout(JOIN_WITHIN, worker::open(ipc, session, endpoint))
        .await
        .map_err(|_| Ended::Refused("the worker did not take the connection in time".to_owned()))?
        .map_err(Ended::Port)?;
    let after = Seq(seen.load(Ordering::SeqCst));
    let (refused, mut given_up) = tokio::sync::oneshot::channel::<String>();
    let mut refused = Some(refused);
    let served = worker::serve(sink, Frames::read(source), |heard| match heard {
        Heard::Connected(link) => {
            let subscription = link.clone();
            let caught_up = updates.clone();
            let refused = refused.take();
            tokio::spawn(async move {
                let subscribe = WorkerRequest::Subscribe {
                    after,
                    arbiter: false,
                    live: true,
                };
                let why = match tokio::time::timeout(JOIN_WITHIN, subscription.call(subscribe))
                    .await
                {
                    Ok(Ok(WorkerReply::CaughtUp { .. })) => {
                        let _ = caught_up.send(Update::CaughtUp {
                            session,
                            generation,
                        });
                        return;
                    }
                    Ok(Ok(other)) => format!("the worker answered the subscription with {other:?}"),
                    Ok(Err(e)) => describe(&e),
                    Err(_) => "the worker did not answer the subscription in time".to_owned(),
                };
                if let Some(refused) = refused {
                    let _ = refused.send(why);
                }
            });
            let _ = updates.send(Update::Live {
                session,
                generation,
                link,
            });
        }
        Heard::Said(said) => {
            if let FromWorker::Live(body) = *said {
                if let LiveBody::Event(event) = &body {
                    seen.fetch_max(event.updated_seq.0, Ordering::SeqCst);
                }
                let _ = updates.send(Update::Said {
                    session,
                    generation,
                    body: Box::new(body),
                });
            }
        }
    });
    tokio::select! {
        ended = served => ended.map_err(Ended::Port),
        Ok(why) = &mut given_up => Err(Ended::Refused(why)),
    }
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
        CallError::TimedOut(after) => format!(
            "the session's worker did not answer within {} s; it may yet do it",
            after.as_secs()
        ),
    }
}
