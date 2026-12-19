//! The worker's session runtime: one task owns the [`Core`], feeds it what
//! the agent says and what clients ask, makes its writes durable and only
//! then shows them to subscribers (design §6: the worker is the session's
//! only writer; a client never sees a sequence number the log could lose).
//!
//! Generic over the ports, so tests run it on in-memory stores and an agent
//! in the same process.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use core_ports::{BlobStore, Clock, EventStore, PortError, PortResult, Rng};
use core_schema::event::{Block, BlockContent, Persisted, ResourceBody, Severity};
use core_schema::ids::{BlobHash, SessionId};
use core_schema::live::LiveBody;
use core_schema::prompt::Part;
use core_schema::worker::{
    CoordOutcome, CoordRequest, FromWorker, ResourceRequest, WorkerError, WorkerReply,
    WorkerRequest,
};
use store_sqlite::WriteBatcher;
use tokio::sync::{mpsc, oneshot};

use crate::core::{AgentCommand, Core, Now, Steering};
use crate::link::{self, FromAgent, LinkConfig, OutBlock, OutPrompt, Shared, ToAgent};
use crate::mention;
use crate::patch::Canonical;
use crate::streamed::Streamed;

/// No prompt attachment is read back larger than this.
const MAX_ATTACHMENT: u64 = 64 * 1024 * 1024;

/// A prompt attachment's bytes, refused when it says it is too large.
async fn attachment<B: BlobStore>(blobs: &B, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
    if size > MAX_ATTACHMENT {
        return Err(PortError::Refused(format!(
            "an attachment of {size} bytes is over {MAX_ATTACHMENT}"
        )));
    }
    blobs.get(hash, size).await
}

/// What the runtime needs from the host.
pub struct Ports<S, B, C> {
    pub store: S,
    pub blobs: B,
    pub clock: C,
    pub rng: Arc<dyn Rng>,
}

impl<S, B, C> std::fmt::Debug for Ports<S, B, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports").finish_non_exhaustive()
    }
}

/// A connected client, as the IPC server reports it.
pub type ConnId = u64;

/// Frames a connection has not taken yet, at most this many: a client
/// that falls further behind is let go.
pub const OUTBOX: usize = 4096;

/// Where a connection's frames go: at most [`OUTBOX`] of them waiting. A
/// client that falls that far behind is let go (its connection closes,
/// [`Self::overflowed`]), not waited for, and not kept in memory.
#[derive(Clone, Debug)]
pub struct Outbox {
    tx: mpsc::Sender<FromWorker>,
    overflowed: tokio_util::sync::CancellationToken,
}

impl Outbox {
    /// An outbox, and what its connection sends out of it.
    #[must_use]
    pub fn new() -> (Self, mpsc::Receiver<FromWorker>) {
        let (tx, rx) = mpsc::channel(OUTBOX);
        let overflowed = tokio_util::sync::CancellationToken::new();
        (Self { tx, overflowed }, rx)
    }

    /// Puts `frame` out; one that does not fit lets the client go.
    pub fn send(&self, frame: FromWorker) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send(frame) {
            self.overflowed.cancel();
        }
    }

    /// Cancelled once a frame did not fit: the connection is to close.
    #[must_use]
    pub fn overflowed(&self) -> tokio_util::sync::CancellationToken {
        self.overflowed.clone()
    }
}

#[derive(Debug)]
pub enum Input {
    /// A client connected; frames for it go to `sink`.
    Opened {
        conn: ConnId,
        sink: Outbox,
    },
    Call {
        conn: ConnId,
        id: u32,
        request: WorkerRequest,
    },
    Closed {
        conn: ConnId,
    },
}

struct Client {
    sink: Outbox,
    following: Following,
}

/// What a client is sent as the session goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Following {
    /// Nothing: it has not subscribed.
    No,
    /// Persisted events.
    Events,
    /// Persisted events, and what streams before it is persisted.
    Live,
}

/// A coordination request waiting for the arbiter.
struct Asked {
    conn: ConnId,
    id: u32,
    request: CoordRequest,
}

struct Runtime<S, B, C> {
    ports: Ports<S, B, C>,
    core: Core,
    batcher: WriteBatcher,
    /// Deltas for live subscribers, gathered for a moment.
    streamed: Streamed,
    clients: BTreeMap<ConnId, Client>,
    arbiter: Option<ConnId>,
    asked: BTreeMap<u32, Asked>,
    next_ask: u32,
    /// Resources the session holds, as the arbiter granted them.
    holding: BTreeSet<String>,
    to_agent: Option<mpsc::UnboundedSender<ToAgent>>,
    /// Where the session works, its workspace first: what mentions name.
    roots: Arc<Vec<PathBuf>>,
    /// Replies that say a request was carried out, held until the write
    /// that records what it did has committed and the agent has been told.
    held: Vec<(ConnId, u32, WorkerReply)>,
}

/// How the runtime stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stopped {
    /// A client asked it to.
    Shutdown,
    /// Every client source is gone.
    Orphaned,
    /// The agent link ended on its own, which only a bug does (the link
    /// outlives every agent it replaces): no agent can be reached again, so
    /// the session stops as a crashed worker does, and resuming it starts a
    /// new link. Why the link ended.
    LinkFailed(String),
    /// The agent would not reopen the session bound to this one: the log
    /// says why, and resuming it asks again. The agent's words.
    Unopened(String),
    /// The session was closed for good: its work landed or its worktree
    /// was discarded. Nothing was started or written.
    Closed,
}

/// Runs the session until a client shuts it down.
///
/// # Errors
/// A store that fails: the worker cannot go on without its log.
pub async fn run<S, B, C>(
    ports: Ports<S, B, C>,
    config: LinkConfig,
    mut inputs: mpsc::UnboundedReceiver<Input>,
) -> PortResult<Stopped>
where
    S: EventStore,
    B: BlobStore,
    C: Clock,
{
    let log = store_sqlite::read_all(&ports.store).await?;
    let meta = ports.store.meta().await?;
    let steering = Steering::Emulated(config.v1_steering);
    let core = Core::start(log, meta, steering, ports.rng.clone(), now(&ports.clock));
    if core.closed().is_some() {
        return Ok(Stopped::Closed);
    }
    let roots = Arc::new(
        std::iter::once(config.cwd.clone())
            .chain(config.dirs.iter().cloned())
            .collect::<Vec<_>>(),
    );
    let (events, mut from_agent) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared::new(
        config,
        core.agent_session().map(str::to_owned),
        events,
        ports.rng.as_ref(),
    ));
    let agent = tokio::spawn(link::run(shared.clone()));
    let mut rt = Runtime {
        ports,
        core,
        batcher: WriteBatcher::default(),
        streamed: Streamed::default(),
        clients: BTreeMap::new(),
        arbiter: None,
        asked: BTreeMap::new(),
        next_ask: 0,
        holding: BTreeSet::new(),
        to_agent: None,
        roots,
        held: Vec::new(),
    };
    rt.settle().await?;
    let mut stopping = None;
    let stopped = loop {
        let wait = [rt.batcher.deadline(), rt.streamed.deadline()]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_sub(rt.ports.clock.monotonic()));
        tokio::select! {
            input = inputs.recv() => {
                let Some(input) = input else { break Stopped::Orphaned };
                if rt.input(input).await? {
                    break Stopped::Shutdown;
                }
            }
            event = from_agent.recv() => {
                // The link only ends after the runtime drops its sender:
                // before that, it failed.
                let Some(event) = event else {
                    break Stopped::LinkFailed(String::new());
                };
                if let FromAgent::Unopened(unopened) = &event {
                    stopping = Some(Stopped::Unopened(unopened.why.clone()));
                }
                rt.agent(event).await?;
            }
            () = rt.ports.clock.sleep(wait.unwrap_or_default()), if wait.is_some() => {}
        }
        let settled = rt.settle().await;
        rt.release(settled).await?;
        let now = rt.ports.clock.monotonic();
        if rt.streamed.is_due(now) {
            rt.stream();
        }
        if rt.batcher.is_due(now) {
            rt.flush().await?;
        }
        if let Some(stopped) = stopping.take() {
            break stopped;
        }
    };
    rt.flush().await?;
    rt.stream();
    // The agent's session ends, and no other is opened; an agent that will
    // not close in time is stopped.
    rt.to_agent = None;
    shared.stop();
    drop(from_agent);
    let ended = closed(agent).await;
    Ok(match stopped {
        Stopped::LinkFailed(_) => Stopped::LinkFailed(match ended {
            Err(e) if e.is_panic() => {
                let panic = e.into_panic();
                let why = panic
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| panic.downcast_ref::<String>().cloned());
                format!("it panicked: {}", why.as_deref().unwrap_or("(no message)"))
            }
            Err(e) => format!("it was cancelled: {e}"),
            Ok(()) => "it returned".to_owned(),
        }),
        stopped => stopped,
    })
}

/// The agent's task once it closed its session, or was stopped for not
/// closing it in [`CLOSING`].
async fn closed(mut agent: tokio::task::JoinHandle<()>) -> Result<(), tokio::task::JoinError> {
    if let Ok(ended) = tokio::time::timeout(CLOSING, &mut agent).await {
        return ended;
    }
    agent.abort();
    agent.await
}

/// How long a stopping agent is given to close its session.
const CLOSING: std::time::Duration = std::time::Duration::from_secs(5);

impl<S: EventStore, B: BlobStore, C: Clock> Runtime<S, B, C> {
    fn send(&self, conn: ConnId, frame: FromWorker) {
        if let Some(client) = self.clients.get(&conn) {
            // A closed sink means the connection is going away; its Closed
            // input follows.
            client.sink.send(frame);
        }
    }

    fn reply(&self, conn: ConnId, id: u32, outcome: Result<WorkerReply, WorkerError>) {
        self.send(conn, FromWorker::Reply { id, outcome });
    }

    /// Sends the held replies once what their requests did is written
    /// (`settled` says whether carrying them out could be): a caller told a
    /// prompt or a decision was taken can rely on it. If a write fails,
    /// they are told so, and the worker stops.
    async fn release(&mut self, settled: PortResult<()>) -> PortResult<()> {
        if self.held.is_empty() {
            return settled;
        }
        let written = match settled {
            Ok(()) => self.flush().await,
            Err(e) => Err(e),
        };
        for (conn, id, reply) in std::mem::take(&mut self.held) {
            let outcome = match &written {
                Ok(()) => Ok(reply),
                Err(e) => Err(WorkerError::Refused(format!(
                    "the session's log could not be written: {e}"
                ))),
            };
            self.reply(conn, id, outcome);
        }
        written
    }

    /// Shows `body` to who follows the session: a delta after a moment,
    /// merged with the ones after it; anything else at once, after the
    /// deltas before it.
    fn broadcast(&mut self, body: LiveBody) {
        if let LiveBody::Delta(delta) = body {
            if self
                .clients
                .values()
                .any(|c| c.following == Following::Live)
                && self.streamed.push(delta, self.ports.clock.monotonic())
            {
                self.stream();
            }
            return;
        }
        self.stream();
        let wanted = if matches!(body, LiveBody::Event(_)) {
            Following::Events
        } else {
            Following::Live
        };
        self.to_followers(wanted, &body);
    }

    /// Sends the gathered deltas.
    fn stream(&mut self) {
        for delta in self.streamed.take() {
            self.to_followers(Following::Live, &LiveBody::Delta(delta));
        }
    }

    /// Sends `body` to each client following as `wanted` asks, or more.
    fn to_followers(&self, wanted: Following, body: &LiveBody) {
        for client in self
            .clients
            .values()
            .filter(|c| c.following == Following::Live || c.following == wanted)
        {
            client.sink.send(FromWorker::Live(body.clone()));
        }
    }

    /// Writes what is pending, then shows it.
    async fn flush(&mut self) -> PortResult<()> {
        if self.batcher.is_empty() {
            return Ok(());
        }
        let entities = self.core.entities();
        let mut batch: Vec<Persisted> = self
            .batcher
            .take()
            .iter()
            .filter_map(|key| entities.current(key).cloned())
            .collect();
        batch.sort_by_key(|p| p.updated_seq);
        let meta = self.core.meta(self.ports.clock.now());
        self.ports.store.write(batch.clone(), meta).await?;
        for persisted in batch {
            self.broadcast(LiveBody::Event(persisted));
        }
        Ok(())
    }

    /// Carries out what the core decided.
    async fn settle(&mut self) -> PortResult<()> {
        loop {
            let effects = self.core.take_effects();
            if effects.is_empty() {
                return Ok(());
            }
            let now = self.ports.clock.monotonic();
            let mut due = false;
            for changed in effects.changed {
                due |= self.batcher.push(changed.key, changed.streamed, now);
            }
            // Live frames first: a delta follows what subscribers hold,
            // and a written message would already include it.
            for live in effects.live {
                self.broadcast(live);
            }
            if due {
                self.flush().await?;
            }
            for command in effects.agent {
                self.command(command).await;
            }
            for warning in effects.warnings {
                logged(&warning);
            }
        }
    }

    async fn command(&mut self, command: AgentCommand) {
        let message = match command {
            AgentCommand::Prompt { turn, prompts } => {
                let mut out = Vec::with_capacity(prompts.len());
                for (id, content) in prompts {
                    out.push(OutPrompt {
                        id,
                        blocks: self.out_blocks(&content).await,
                        content: content.into_iter().map(|b| b.content).collect(),
                    });
                }
                ToAgent::Prompt { turn, prompts: out }
            }
            AgentCommand::Steer { content, .. } => ToAgent::Steer {
                blocks: self.out_blocks(&content).await,
            },
            AgentCommand::Cancel { turn } => ToAgent::Cancel { turn },
            AgentCommand::Resolve { handle, decision } => ToAgent::Resolve { handle, decision },
        };
        if let Some(to_agent) = &self.to_agent {
            let _ = to_agent.send(message);
        }
    }

    /// Prompt content as the agent is sent it, attachments read back.
    async fn out_blocks(&mut self, content: &[Block]) -> Vec<OutBlock> {
        let mut out = Vec::with_capacity(content.len());
        for block in content {
            match self.out_block(&block.content).await {
                Ok(Some(block)) => out.push(block),
                Ok(None) => {}
                Err(e) => self.core.apply(
                    Canonical::Notice {
                        severity: Severity::Error,
                        title: "An attachment could not be sent to the agent".to_owned(),
                        description: Some(e.to_string()),
                    },
                    now(&self.ports.clock),
                ),
            }
        }
        out
    }

    /// A prompt as written into the blocks it is logged and sent as, its
    /// mentions resolved now (off this task: they read files), and its
    /// attachments checked.
    async fn taken(&self, parts: Vec<Part>) -> PortResult<Result<Vec<Block>, WorkerError>> {
        let roots = Arc::clone(&self.roots);
        let support = self.core.prompt_support();
        let resolved =
            tokio::task::spawn_blocking(move || mention::blocks(parts, &roots, support)).await;
        let blocks = match resolved {
            Ok(Ok(blocks)) => blocks,
            Ok(Err(why)) => return Ok(Err(WorkerError::Refused(why))),
            Err(e) => {
                return Ok(Err(WorkerError::Refused(format!(
                    "reading mentions failed: {e}"
                ))));
            }
        };
        Ok(self.attached(&blocks).await?.map(|()| blocks))
    }

    /// Checks that every blob `content` refers to is still stored, and
    /// keeps each from the next sweep until the prompt that refers to it
    /// is written: an upload left waiting in a draft may have been swept.
    async fn attached(&self, content: &[Block]) -> PortResult<Result<(), WorkerError>> {
        let mut blobs = Vec::new();
        for block in content {
            block.content.blobs(&mut blobs);
        }
        for hash in blobs {
            if !self.ports.blobs.keep(hash).await? {
                return Ok(Err(WorkerError::Refused(format!(
                    "an attachment ({}) is no longer on the host: attach it again",
                    core_schema::hex::hex(&hash.0[..6])
                ))));
            }
        }
        Ok(Ok(()))
    }

    async fn out_block(&self, content: &BlockContent) -> PortResult<Option<OutBlock>> {
        let blobs = &self.ports.blobs;
        Ok(Some(match content {
            BlockContent::Text(text) => OutBlock::Text(text.clone()),
            // A prompt has no thinking of its own.
            BlockContent::Thinking(_) => return Ok(None),
            BlockContent::Image(image) => OutBlock::Image {
                data: attachment(blobs, image.blob, image.size).await?,
                mime: image.mime.clone(),
                uri: image.uri.clone(),
            },
            BlockContent::Audio(audio) => OutBlock::Audio {
                data: attachment(blobs, audio.blob, audio.size).await?,
                mime: audio.mime.clone(),
            },
            BlockContent::ResourceLink(link) => OutBlock::Link(link.clone()),
            BlockContent::Resource(resource) => match &resource.body {
                ResourceBody::Text(text) => OutBlock::TextResource {
                    uri: resource.uri.clone(),
                    mime: resource.mime.clone(),
                    text: text.clone(),
                },
                ResourceBody::Blob { hash, size } => {
                    let data = attachment(blobs, *hash, *size).await?;
                    let textual = resource
                        .mime
                        .as_deref()
                        .is_none_or(|m| m.starts_with("text/"));
                    match String::from_utf8(data) {
                        Ok(text) if textual => OutBlock::TextResource {
                            uri: resource.uri.clone(),
                            mime: resource.mime.clone(),
                            text,
                        },
                        Ok(text) => OutBlock::BlobResource {
                            uri: resource.uri.clone(),
                            mime: resource.mime.clone(),
                            data: text.into_bytes(),
                        },
                        Err(e) => OutBlock::BlobResource {
                            uri: resource.uri.clone(),
                            mime: resource.mime.clone(),
                            data: e.into_bytes(),
                        },
                    }
                }
            },
            BlockContent::Skill(name) => OutBlock::Skill(name.clone()),
        }))
    }

    async fn agent(&mut self, event: FromAgent) -> PortResult<()> {
        match event {
            FromAgent::Ready {
                info,
                agent_session,
                steering,
                commands,
            } => {
                // Commands go to this connection only from now on.
                self.to_agent = Some(commands);
                self.core
                    .agent_ready(info, agent_session, steering, now(&self.ports.clock));
            }
            FromAgent::Events { events, blobs } => {
                // Stored before anything refers to them.
                for blob in blobs {
                    let stored = self.ports.blobs.put(blob.bytes, blob.mime).await?;
                    if stored.hash != blob.hash {
                        return Err(PortError::Corrupt(
                            "the blob store hashed a blob differently".to_owned(),
                        ));
                    }
                }
                let now = now(&self.ports.clock);
                for event in events {
                    self.core.apply(event, now);
                }
            }
            // That connection is gone: nothing more is sent to it.
            FromAgent::Restarting { why } => {
                self.to_agent = None;
                self.core.agent_lost(&why, now(&self.ports.clock));
            }
            FromAgent::Unopened(unopened) => {
                self.to_agent = None;
                self.core.agent_unopened(unopened, now(&self.ports.clock));
            }
        }
        Ok(())
    }

    /// Handles a client's input; `true` to shut down.
    async fn input(&mut self, input: Input) -> PortResult<bool> {
        match input {
            Input::Opened { conn, sink } => {
                self.clients.insert(
                    conn,
                    Client {
                        sink,
                        following: Following::No,
                    },
                );
            }
            Input::Closed { conn } => {
                self.clients.remove(&conn);
                // Its calls are over: what they still wait for is withdrawn
                // (and kept in `asked`, to give back a grant on its way).
                if let Some(arbiter) = self.arbiter.filter(|a| *a != conn) {
                    let withdrawn: Vec<u32> = self
                        .asked
                        .iter()
                        .filter(|(_, asked)| asked.conn == conn)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in withdrawn {
                        self.send(arbiter, FromWorker::Withdraw { id });
                    }
                }
                if self.arbiter == Some(conn) {
                    self.arbiter = None;
                    for (_, asked) in std::mem::take(&mut self.asked) {
                        self.reply(
                            asked.conn,
                            asked.id,
                            Ok(WorkerReply::Coordination(CoordOutcome::Unavailable)),
                        );
                    }
                }
            }
            Input::Call { conn, id, request } => return self.call(conn, id, request).await,
        }
        Ok(false)
    }

    /// Sends `conn` the events after `after`, then follows it as asked;
    /// refused when another client arbitrates.
    async fn subscribe(
        &mut self,
        conn: ConnId,
        id: u32,
        after: core_schema::ids::Seq,
        arbiter: bool,
        live: bool,
    ) -> PortResult<Result<(), WorkerError>> {
        if arbiter && self.arbiter.is_some_and(|a| a != conn) {
            return Ok(Err(WorkerError::Refused(
                "another client arbitrates this worker".to_owned(),
            )));
        }
        // Everything in memory becomes durable, so the catch-up and the
        // live events after it meet exactly; what streamed before goes
        // out first, to those who followed already.
        self.stream();
        self.flush().await?;
        for persisted in self.core.entities().since(after) {
            self.send(conn, FromWorker::Live(LiveBody::Event(persisted)));
        }
        if let Some(client) = self.clients.get_mut(&conn) {
            client.following = if live {
                Following::Live
            } else {
                Following::Events
            };
        }
        let seq = core_schema::ids::Seq(self.core.entities().next_seq().0 - 1);
        self.reply(conn, id, Ok(WorkerReply::CaughtUp { seq }));
        if arbiter {
            self.arbiter = Some(conn);
            let resources = self.holding.iter().cloned().collect();
            self.send(conn, FromWorker::Holding { resources });
        }
        Ok(Ok(()))
    }

    /// A prompt: asked again, answered as before, its mentions not read
    /// again (a file named may be gone since).
    async fn prompt(
        &mut self,
        prompt: core_schema::ids::PromptId,
        content: Vec<Part>,
    ) -> PortResult<Result<WorkerReply, WorkerError>> {
        if let Some(known) = self.core.known_prompt(prompt) {
            return Ok(known);
        }
        Ok(match self.taken(content).await? {
            Ok(blocks) => self.core.prompt(prompt, blocks, now(&self.ports.clock)),
            Err(refused) => Err(refused),
        })
    }

    async fn call(&mut self, conn: ConnId, id: u32, request: WorkerRequest) -> PortResult<bool> {
        let carries_out = matches!(
            request,
            WorkerRequest::Prompt { .. }
                | WorkerRequest::Steer { .. }
                | WorkerRequest::Cancel { .. }
                | WorkerRequest::Abort
                | WorkerRequest::Resolve { .. }
                | WorkerRequest::Retitle { .. }
        );
        let outcome = match request {
            WorkerRequest::Subscribe {
                after,
                arbiter,
                live,
            } => match self.subscribe(conn, id, after, arbiter, live).await? {
                Ok(()) => return Ok(false),
                Err(refused) => Err(refused),
            },
            WorkerRequest::Prompt {
                id: prompt,
                content,
            } => self.prompt(prompt, content).await?,
            WorkerRequest::Steer { turn, content } => match self.taken(content).await? {
                Ok(blocks) => self.core.steer(turn, blocks),
                Err(refused) => Err(refused),
            },
            WorkerRequest::Cancel { turn } => self.core.cancel(turn),
            WorkerRequest::Abort => Ok(self.core.abort()),
            WorkerRequest::Status => Ok(WorkerReply::Status(self.core.status())),
            WorkerRequest::Resolve {
                request_id,
                fence_epoch,
                by_device,
                decision,
            } => self
                .core
                .resolve(request_id, fence_epoch, by_device, decision),
            WorkerRequest::SetConfig { id: option, value } => {
                self.set_config(conn, id, option, value);
                return Ok(false);
            }
            WorkerRequest::Retitle { title } => Ok(self.retitle(title)),
            WorkerRequest::Coordinate(request) => {
                self.coordinate(conn, id, request);
                return Ok(false);
            }
            WorkerRequest::Coordinated { id: asked, outcome } => {
                if self.arbiter == Some(conn) {
                    if let Some(asked) = self.asked.remove(&asked) {
                        match (&asked.request, &outcome) {
                            (
                                CoordRequest::Resource(
                                    ResourceRequest::Claim { resource }
                                    | ResourceRequest::Wait { resource, .. },
                                ),
                                CoordOutcome::Held,
                            ) => {
                                // Granted to a call no one waits for any
                                // more (the agent cancelled it, or its MCP
                                // server went): given back, or the session
                                // would hold it unknowing until it ends.
                                // What the session held already stays held.
                                if self.clients.contains_key(&asked.conn)
                                    || self.holding.contains(resource)
                                {
                                    self.holding.insert(resource.clone());
                                } else {
                                    let release = ResourceRequest::Release {
                                        resource: resource.clone(),
                                    };
                                    self.coordinate(asked.conn, 0, CoordRequest::Resource(release));
                                }
                            }
                            (
                                CoordRequest::Resource(ResourceRequest::Release { resource }),
                                CoordOutcome::Released,
                            ) => {
                                self.holding.remove(resource);
                            }
                            _ => {}
                        }
                        self.reply(asked.conn, asked.id, Ok(WorkerReply::Coordination(outcome)));
                    }
                    Ok(WorkerReply::Done)
                } else {
                    Err(WorkerError::Refused(
                        "only the arbiter answers coordination".to_owned(),
                    ))
                }
            }
            WorkerRequest::Shutdown => {
                self.shut_down(conn, id).await?;
                return Ok(true);
            }
        };
        match outcome {
            // Carried out: said once it is written (see `release`).
            Ok(reply) if carries_out => self.held.push((conn, id, reply)),
            outcome => self.reply(conn, id, outcome),
        }
        Ok(false)
    }

    /// Takes the user's title; the same title again writes nothing, and is
    /// said done all the same.
    fn retitle(&mut self, title: Option<String>) -> WorkerReply {
        let state = core_schema::event::StateField::UserTitle(title);
        self.core
            .apply(Canonical::State(state), now(&self.ports.clock));
        WorkerReply::Done
    }

    /// Settled and written before it is said: the log never shows a turn
    /// or a question left open by a worker that stopped.
    async fn shut_down(&mut self, conn: ConnId, id: u32) -> PortResult<()> {
        self.core.shutting_down(now(&self.ports.clock));
        let settled = self.settle().await;
        self.release(settled).await?;
        self.flush().await?;
        self.reply(conn, id, Ok(WorkerReply::ShuttingDown));
        Ok(())
    }

    fn set_config(
        &self,
        conn: ConnId,
        id: u32,
        option: String,
        value: core_schema::worker::ConfigValue,
    ) {
        let Some(client) = self.clients.get(&conn) else {
            return;
        };
        let sink = client.sink.clone();
        let (reply, answer) = oneshot::channel();
        let sent = self.to_agent.as_ref().is_some_and(|to_agent| {
            to_agent
                .send(ToAgent::SetConfig {
                    id: option,
                    value,
                    reply,
                })
                .is_ok()
        });
        if !sent {
            sink.send(FromWorker::Reply {
                id,
                outcome: Err(WorkerError::Refused("the agent is gone".to_owned())),
            });
            return;
        }
        tokio::spawn(async move {
            let outcome = match answer.await {
                Ok(Ok(())) => Ok(WorkerReply::ConfigSet),
                Ok(Err(message)) => Err(WorkerError::Agent(message)),
                // The agent restarted before it answered.
                Err(_) => Err(WorkerError::Agent(
                    "the agent restarted before it answered".to_owned(),
                )),
            };
            sink.send(FromWorker::Reply { id, outcome });
        });
    }

    fn coordinate(&mut self, conn: ConnId, id: u32, request: CoordRequest) {
        let Some(arbiter) = self.arbiter else {
            self.reply(
                conn,
                id,
                Ok(WorkerReply::Coordination(CoordOutcome::Unavailable)),
            );
            return;
        };
        self.next_ask = self.next_ask.wrapping_add(1);
        let asked = self.next_ask;
        self.send(
            arbiter,
            FromWorker::Coordinate {
                id: asked,
                request: request.clone(),
            },
        );
        self.asked.insert(asked, Asked { conn, id, request });
    }
}

/// The session a worker runs, for its hello.
#[must_use]
pub fn hello(session: SessionId) -> core_schema::worker::WorkerHello {
    core_schema::worker::WorkerHello {
        schema_hash: core_schema::worker::WORKER_HASH,
        build_version: env!("CARGO_PKG_VERSION").to_owned(),
        session: Some(session),
    }
}

/// The time to tell the core.
fn now(clock: &impl Clock) -> Now {
    Now {
        wall: clock.now(),
        mono: clock.monotonic(),
    }
}

/// Says `warning` in the worker's log, which is its stderr.
#[expect(clippy::print_stderr, reason = "the worker's log is its stderr")]
fn logged(warning: &str) {
    eprintln!("acp-worker: {warning}");
}
