//! A worker runtime on in-memory ports, an in-process fake agent and one
//! client connection.

#![allow(dead_code, reason = "each test uses part of the harness")]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_worker::core::SteerPolicy;
use acp_worker::link::{AgentRead, AgentSpawn, AgentWrite, LinkConfig, McpStdio, Open};
use acp_worker::runtime::{self, Input, Ports, Stopped};
use core_ports::PortResult;
use core_schema::event::Event;
use core_schema::ids::{SessionId, UnixMillis};
use core_schema::live::LiveBody;
use core_schema::worker::{FromWorker, WorkerError, WorkerReply, WorkerRequest};
use testkit::acp::{Log, Protocol, Script, serve};
use testkit::{ManualClock, MemBlobStore, MemEventStore, SeqRng};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

pub(crate) const SESSION: SessionId = SessionId([1; 16]);

pub(crate) fn text(s: &str) -> Vec<core_schema::prompt::Part> {
    core_schema::prompt::text(s)
}

/// The fake agents' tasks, each done once its log is in.
pub(crate) type Agents = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// The fake agent, connected afresh each time the worker starts it.
pub(crate) fn connector(
    protocol: Protocol,
    script: Arc<Script>,
    logs: Arc<Mutex<Vec<Log>>>,
    agents: Agents,
) -> AgentSpawn {
    AgentSpawn::InProcess(Arc::new(move || {
        let (client, agent) = tokio::io::duplex(64 * 1024);
        let (agent_read, agent_write) = tokio::io::split(agent);
        let (script, logs) = (script.clone(), logs.clone());
        let agent = tokio::spawn(async move {
            let served = serve(
                protocol,
                &script,
                agent_read.compat(),
                agent_write.compat_write(),
            )
            .await;
            // A worker killed mid-request leaves the fake mid-read.
            if let Ok(log) = served {
                logs.lock().unwrap().push(log);
            }
        });
        agents.lock().unwrap().push(agent);
        let (read, write) = tokio::io::split(client);
        let write: AgentWrite = Box::pin(write.compat_write());
        let read: AgentRead = Box::pin(read.compat());
        (write, read)
    }))
}

pub(crate) struct Harness {
    pub(crate) store: MemEventStore,
    pub(crate) blobs: MemBlobStore,
    pub(crate) logs: Arc<Mutex<Vec<Log>>>,
    inputs: mpsc::UnboundedSender<Input>,
    frames: mpsc::UnboundedReceiver<FromWorker>,
    /// Frames read while waiting for another: a turn may start before its
    /// prompt is answered, and the next wait still sees it.
    passed: std::collections::VecDeque<FromWorker>,
    worker: JoinHandle<PortResult<Stopped>>,
    agents: Agents,
    next_id: u32,
}

impl Harness {
    /// Starts a worker on `store` (a fresh one if `None`).
    pub(crate) fn start(
        protocol: Protocol,
        script: Script,
        worktree: &Path,
        store: Option<MemEventStore>,
    ) -> Self {
        Self::with_terminals(protocol, script, worktree, store, None)
    }

    /// [`Harness::start`], offering the agent `terminals`.
    pub(crate) fn with_terminals(
        protocol: Protocol,
        script: Script,
        worktree: &Path,
        store: Option<MemEventStore>,
        terminals: Option<Arc<acp_worker::terminal::AgentTerminals>>,
    ) -> Self {
        let clock = ManualClock::new(UnixMillis(1_000));
        let store = store.unwrap_or_else(|| MemEventStore::new(testkit::contract::origin(SESSION)));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let agents = Agents::default();
        let blobs = MemBlobStore::new(clock.clone());
        let ports = Ports {
            store: store.clone(),
            blobs: blobs.clone(),
            clock,
            rng: Arc::new(SeqRng::new(7)),
        };
        let config = LinkConfig {
            agent: connector(protocol, Arc::new(script), logs.clone(), agents.clone()),
            cwd: worktree.to_owned(),
            dirs: Vec::new(),
            open: Open::Serve,
            // The fake records what it is offered and never runs it.
            mcp: vec![McpStdio {
                name: "collie".to_owned(),
                command: "collie-mcp".into(),
                args: Vec::new(),
            }],
            v1_steering: SteerPolicy::CancelAndMerge,
            terminals,
            client_name: "collie".to_owned(),
            client_version: "test".to_owned(),
        };
        let (inputs, rx) = mpsc::unbounded_channel();
        let worker = tokio::spawn(runtime::run(ports, config, rx));
        let (sink, frames) = mpsc::unbounded_channel();
        // A worker with nothing to do (a closed session) may have stopped
        // already; what it stopped with is the test's to check.
        let _ = inputs.send(Input::Opened { conn: 1, sink });
        Self {
            store,
            blobs,
            logs,
            inputs,
            frames,
            passed: std::collections::VecDeque::new(),
            worker,
            agents,
            next_id: 0,
        }
    }

    /// Opens another connection, `conn` (not 1); its frames come out of
    /// the receiver.
    pub(crate) fn open(&self, conn: u64) -> mpsc::UnboundedReceiver<FromWorker> {
        let (sink, frames) = mpsc::unbounded_channel();
        self.inputs.send(Input::Opened { conn, sink }).unwrap();
        frames
    }

    /// Sends `request` as `id` on connection `conn`.
    pub(crate) fn call_on(&self, conn: u64, id: u32, request: WorkerRequest) {
        self.inputs.send(Input::Call { conn, id, request }).unwrap();
    }

    /// Connection `conn` closes.
    pub(crate) fn close(&self, conn: u64) {
        self.inputs.send(Input::Closed { conn }).unwrap();
    }

    /// Sends a request; returns its ID.
    pub(crate) fn call(&mut self, request: WorkerRequest) -> u32 {
        self.next_id += 1;
        self.inputs
            .send(Input::Call {
                conn: 1,
                id: self.next_id,
                request,
            })
            .unwrap();
        self.next_id
    }

    /// Waits for the next frame that `pick` accepts.
    pub(crate) async fn until<T>(&mut self, mut pick: impl FnMut(&FromWorker) -> Option<T>) -> T {
        // The earliest frame passed over that `pick` accepts, taken.
        if let Some((at, found)) = self
            .passed
            .iter()
            .enumerate()
            .find_map(|(at, frame)| pick(frame).map(|found| (at, found)))
        {
            self.passed.remove(at);
            return found;
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let frame = self.frames.recv().await.expect("the worker went away");
                if let Some(found) = pick(&frame) {
                    return found;
                }
                self.passed.push_back(frame);
            }
        })
        .await
        .expect("timed out")
    }

    /// Forgets the frames passed over: the next wait sees only what comes
    /// after now.
    pub(crate) fn only_later(&mut self) {
        self.passed.clear();
    }

    /// Sends a request and waits for its answer.
    pub(crate) async fn ask(&mut self, request: WorkerRequest) -> Result<WorkerReply, WorkerError> {
        let id = self.call(request);
        self.until(|f| match f {
            FromWorker::Reply { id: got, outcome } if *got == id => Some(outcome.clone()),
            _ => None,
        })
        .await
    }

    /// Waits for a persisted event that `pick` accepts.
    pub(crate) async fn event<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        self.until(|f| match f {
            FromWorker::Live(LiveBody::Event(p)) => pick(&p.event),
            _ => None,
        })
        .await
    }

    pub(crate) async fn shutdown(mut self) -> MemEventStore {
        let reply = self.ask(WorkerRequest::Shutdown).await;
        assert_eq!(reply, Ok(WorkerReply::ShuttingDown));
        assert_eq!(self.worker.await.unwrap(), Ok(Stopped::Shutdown));
        // The worker closed every agent connection: their logs follow.
        let agents = std::mem::take(&mut *self.agents.lock().unwrap());
        for agent in agents {
            tokio::time::timeout(Duration::from_secs(5), agent)
                .await
                .expect("the fake agent saw its connection close")
                .unwrap();
        }
        self.store
    }

    /// Waits for the worker to stop by itself: how it stopped, and its
    /// log.
    pub(crate) async fn stopped(self) -> (Stopped, MemEventStore) {
        let stopped = tokio::time::timeout(Duration::from_secs(10), self.worker)
            .await
            .expect("the worker stops")
            .unwrap()
            .expect("its store works");
        let agents = std::mem::take(&mut *self.agents.lock().unwrap());
        for agent in agents {
            let _ = tokio::time::timeout(Duration::from_secs(5), agent).await;
        }
        (stopped, self.store)
    }

    /// Ends the worker as a crash does: nothing more is written.
    pub(crate) async fn crash(self) -> MemEventStore {
        self.worker.abort();
        let _ = self.worker.await;
        self.store
    }
}

/// Every persisted event, as the log has it.
pub(crate) async fn log(store: &MemEventStore) -> Vec<Event> {
    store_sqlite::read_all(store)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.event)
        .collect()
}
