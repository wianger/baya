//! Finds the host's workers and stays connected to them (design §6): a scan
//! of the presence locks tells the living from the dead; each live worker
//! is subscribed to as its coordination arbiter; a worker that goes away is
//! forgotten, and found again by the next scan if it still lives. Nothing
//! here owns a worker's lifetime: cockpitd can die and come back at any
//! time.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use core_ports::{
    FrameSink as _, FrameSource as _, PortError, SplitDuplex as _, WorkerEndpoint, WorkerIpc,
};
use core_schema::codec;
use core_schema::ids::{Seq, SessionId};
use core_schema::worker::{
    CoordOutcome, CoordRequest, FromWorker, ToWorker, WORKER_SCHEMA_HASH, WorkerHello,
    WorkerRequest,
};
use ipc_local::presence::{self, Found};
use tokio::sync::mpsc;

use crate::arbiter::{Answer, Arbiter, Ticket};

/// What the supervisor saw happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// Connected and arbitrating.
    Live(SessionId),
    /// The worker died; its leftovers are cleaned up and its session can be
    /// resumed.
    Dead(SessionId),
    /// The connection ended.
    Lost { session: SessionId, why: String },
}

enum Msg {
    Connected {
        session: SessionId,
        tx: mpsc::UnboundedSender<ToWorker>,
    },
    Holding {
        session: SessionId,
        resources: Vec<String>,
    },
    Coordinate {
        session: SessionId,
        id: u32,
        request: CoordRequest,
    },
    Gone {
        session: SessionId,
        why: String,
    },
}

struct Worker {
    tx: mpsc::UnboundedSender<ToWorker>,
    next_id: u32,
}

struct Supervisor {
    arbiter: Arbiter,
    workers: BTreeMap<SessionId, Worker>,
    connecting: BTreeSet<SessionId>,
    /// Reported dead since last seen alive: each death is reported once.
    dead: BTreeSet<SessionId>,
    /// Live at the first scan and not yet heard from: until they have said
    /// what they hold, the lock table is incomplete and nothing is granted.
    unheard: Option<BTreeSet<SessionId>>,
    reports: mpsc::UnboundedSender<Report>,
}

/// Supervises the workers whose presence is in `dir` until `reports`
/// closes.
pub async fn supervise<I>(
    ipc: I,
    dir: PathBuf,
    reports: mpsc::UnboundedSender<Report>,
    scan_every: Duration,
) where
    I: WorkerIpc + Clone + 'static,
    I::Stream: 'static,
{
    let (msgs, mut inbox) = mpsc::unbounded_channel();
    let mut sup = Supervisor {
        arbiter: Arbiter::default(),
        workers: BTreeMap::new(),
        connecting: BTreeSet::new(),
        dead: BTreeSet::new(),
        unheard: None,
        reports,
    };
    let mut scans = tokio::time::interval(scan_every);
    loop {
        tokio::select! {
            _ = scans.tick() => {
                if sup.reports.is_closed() {
                    return;
                }
                sup.scan(&ipc, &dir, &msgs);
            }
            msg = inbox.recv() => {
                let Some(msg) = msg else { return };
                sup.handle(msg);
            }
        }
    }
}

impl Supervisor {
    fn report(&self, report: Report) {
        let _ = self.reports.send(report);
    }

    fn scan<I>(&mut self, ipc: &I, dir: &std::path::Path, msgs: &mpsc::UnboundedSender<Msg>)
    where
        I: WorkerIpc + Clone + 'static,
        I::Stream: 'static,
    {
        let found = match presence::scan(dir) {
            Ok(found) => found,
            Err(e) => {
                log(&format!("scanning {}: {e}", dir.display()));
                return;
            }
        };
        let first = self.unheard.is_none();
        let mut unheard = BTreeSet::new();
        for found in found {
            match found {
                Found::Live { session, record } => {
                    unheard.insert(session);
                    self.dead.remove(&session);
                    if self.workers.contains_key(&session) || !self.connecting.insert(session) {
                        continue;
                    }
                    let endpoint = WorkerEndpoint(record.endpoint);
                    tokio::spawn(connect(ipc.clone(), session, endpoint, msgs.clone()));
                }
                Found::Dead { session } => {
                    if self.dead.insert(session) {
                        self.report(Report::Dead(session));
                    }
                }
                Found::Starting { .. } => {}
            }
        }
        if first {
            self.unheard = Some(unheard);
        }
    }

    fn ready(&self) -> bool {
        self.unheard.as_ref().is_some_and(BTreeSet::is_empty)
    }

    fn heard(&mut self, session: SessionId) {
        if let Some(unheard) = &mut self.unheard {
            unheard.remove(&session);
        }
    }

    fn deliver(&mut self, answers: Vec<Answer>) {
        for Answer { to, outcome } in answers {
            if let Some(worker) = self.workers.get_mut(&to.session) {
                worker.next_id = worker.next_id.wrapping_add(1);
                let _ = worker.tx.send(ToWorker {
                    id: worker.next_id,
                    request: WorkerRequest::Coordinated { id: to.id, outcome },
                });
            }
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Connected { session, tx } => {
                self.connecting.remove(&session);
                self.workers.insert(session, Worker { tx, next_id: 0 });
            }
            Msg::Holding { session, resources } => {
                self.arbiter.holding(session, resources);
                self.heard(session);
                self.report(Report::Live(session));
            }
            Msg::Coordinate {
                session,
                id,
                request,
            } => {
                let answers = if self.ready() {
                    self.arbiter.request(Ticket { session, id }, request)
                } else {
                    vec![Answer {
                        to: Ticket { session, id },
                        outcome: CoordOutcome::Unavailable,
                    }]
                };
                self.deliver(answers);
            }
            Msg::Gone { session, why } => {
                self.connecting.remove(&session);
                self.heard(session);
                if self.workers.remove(&session).is_some() {
                    let answers = self.arbiter.gone(session);
                    self.deliver(answers);
                    self.report(Report::Lost { session, why });
                }
            }
        }
    }
}

/// The daemon's log, its stderr, until P6 brings the real one.
#[expect(clippy::print_stderr, reason = "the daemon's log is its stderr")]
fn log(message: &str) {
    eprintln!("cockpitd: {message}");
}

async fn connect<I: WorkerIpc>(
    ipc: I,
    session: SessionId,
    endpoint: WorkerEndpoint,
    msgs: mpsc::UnboundedSender<Msg>,
) where
    I::Stream: 'static,
{
    let why = match attach(&ipc, session, &endpoint, &msgs).await {
        Ok(()) => "the worker closed the connection".to_owned(),
        Err(e) => e.to_string(),
    };
    let _ = msgs.send(Msg::Gone { session, why });
}

async fn attach<I: WorkerIpc>(
    ipc: &I,
    session: SessionId,
    endpoint: &WorkerEndpoint,
    msgs: &mpsc::UnboundedSender<Msg>,
) -> Result<(), PortError>
where
    I::Stream: 'static,
{
    let mut stream = ipc.connect(endpoint).await?;
    let mine = WorkerHello {
        schema_hash: WORKER_SCHEMA_HASH,
        build_version: env!("CARGO_PKG_VERSION").to_owned(),
        session: None,
    };
    let theirs = ipc_local::hello(&mut stream, &mine).await?;
    if theirs.session != Some(session) {
        return Err(PortError::Refused(format!(
            "{} is served by another session's worker",
            endpoint.0
        )));
    }
    let (mut sink, mut source) = stream.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ToWorker>();
    // Only live updates: the index catches up from the logs themselves.
    let subscribe = ToWorker {
        id: 0,
        request: WorkerRequest::Subscribe {
            after: Seq(u64::MAX),
            arbiter: true,
        },
    };
    sink.send(codec::encode(&subscribe)).await?;
    let _ = msgs.send(Msg::Connected { session, tx });
    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if sink.send(codec::encode(&frame)).await.is_err() {
                break;
            }
        }
    });
    let ended = loop {
        let Some(frame) = source.recv().await? else {
            break Ok(());
        };
        let frame: FromWorker =
            codec::decode(&frame).map_err(|e| PortError::Corrupt(e.to_string()))?;
        match frame {
            FromWorker::Holding { resources } => {
                let _ = msgs.send(Msg::Holding { session, resources });
            }
            FromWorker::Coordinate { id, request } => {
                let _ = msgs.send(Msg::Coordinate {
                    session,
                    id,
                    request,
                });
            }
            FromWorker::Reply {
                id: 0,
                outcome: Err(e),
            } => {
                break Err(PortError::Refused(format!("subscribe: {e:?}")));
            }
            // Session events reach clients in P6.
            FromWorker::Reply { .. } | FromWorker::Live(_) => {}
        }
    };
    writer.abort();
    ended
}
