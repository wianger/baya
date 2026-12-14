//! The worker's connection to its agent: starts the agent process,
//! negotiates ACP v2 first and falls back to v1 (design §6), keeps the
//! session going across agent restarts, and turns everything the agent
//! says into [`FromAgent`] for the runtime.
//!
//! agent-client-protocol appears in this crate only, and the protocol
//! versions only in [`crate::client_v1`] and [`crate::client_v2`].

use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::{Client, ConnectTo};
use core_schema::event::{AgentInfo, BlockContent, Decision, ResourceLink, Unopened};
use core_schema::ids::{PromptId, TurnId};
use core_schema::worker::ConfigValue;
use tokio::io::AsyncReadExt as _;
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

use crate::content::NewBlob;
use crate::core::{SteerPolicy, Steering};
use crate::patch::{AgentApproval, Canonical};

/// How to start the agent.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Added to the worker's environment.
    pub env: Vec<(String, String)>,
}

pub type AgentWrite = Pin<Box<dyn futures::AsyncWrite + Send>>;
pub type AgentRead = Pin<Box<dyn futures::AsyncRead + Send>>;
/// Opens a fresh connection to an agent in this process.
pub type Connect = Arc<dyn Fn() -> (AgentWrite, AgentRead) + Send + Sync>;

/// Where the agent runs.
#[derive(Clone)]
pub enum AgentSpawn {
    /// Its own process, killed when the connection ends.
    Process(Launch),
    /// In this process (tests).
    InProcess(Connect),
}

impl std::fmt::Debug for AgentSpawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Process(launch) => f.debug_tuple("Process").field(launch).finish(),
            Self::InProcess(_) => f.write_str("InProcess"),
        }
    }
}

/// An MCP server the agent is given for the session.
#[derive(Clone, Debug)]
pub struct McpStdio {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LinkConfig {
    pub agent: AgentSpawn,
    /// The session's worktree: the agent's working directory.
    pub cwd: PathBuf,
    /// Further directories the agent works in, offered on every session
    /// it opens (a v1 agent only when it says it takes them).
    pub dirs: Vec<PathBuf>,
    /// How the agent's session is opened.
    pub open: Open,
    pub mcp: Vec<McpStdio>,
    /// How a v1 agent takes input mid-turn.
    pub v1_steering: SteerPolicy,
    /// The v1 `terminal` capability; without it, it is not offered.
    pub terminals: Option<Arc<crate::terminal::AgentTerminals>>,
    /// This client, as the agent sees it.
    pub client_name: String,
    pub client_version: String,
}

/// How a link opens the agent's session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// A worker's: resumes the agent session it is bound to, without its
    /// history (the log has it), or starts one.
    Serve,
    /// An import's: opens the bound agent session with its whole history
    /// replayed, and fails rather than start afresh. `Ready` follows the
    /// last of the history.
    Import,
}

/// Prompt content with its payloads read back from the blob store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutBlock {
    Text(String),
    Image {
        data: Vec<u8>,
        mime: String,
        uri: Option<String>,
    },
    Audio {
        data: Vec<u8>,
        mime: String,
    },
    Link(ResourceLink),
    TextResource {
        uri: String,
        mime: Option<String>,
        text: String,
    },
    BlobResource {
        uri: String,
        mime: Option<String>,
        data: Vec<u8>,
    },
    Skill(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutPrompt {
    pub id: PromptId,
    /// What the agent is sent.
    pub blocks: Vec<OutBlock>,
    /// What the session shows (the user message a v1 agent does not write).
    pub content: Vec<BlockContent>,
}

#[derive(Debug)]
pub enum ToAgent {
    Prompt {
        turn: TurnId,
        prompts: Vec<OutPrompt>,
    },
    Steer {
        blocks: Vec<OutBlock>,
    },
    Cancel {
        turn: TurnId,
    },
    Resolve {
        handle: AgentApproval,
        decision: Decision,
    },
    SetConfig {
        id: String,
        value: ConfigValue,
        reply: oneshot::Sender<Result<(), String>>,
    },
}

#[derive(Debug)]
pub enum FromAgent {
    /// The session is open (again): commands for this connection, and no
    /// other, go to `commands`, which ends with it.
    Ready {
        info: AgentInfo,
        agent_session: String,
        steering: Steering,
        commands: mpsc::UnboundedSender<ToAgent>,
    },
    /// What the agent said; store `blobs` before applying `events`.
    Events {
        events: Vec<Canonical>,
        blobs: Vec<NewBlob>,
    },
    /// The agent is being replaced; nothing reaches it until `Ready`.
    Restarting { why: String },
    /// The agent will not reopen the session bound to this one, and
    /// asking again at once would not change that: the link has stopped.
    Unopened(Unopened),
}

/// How a protocol client's session ended.
#[derive(Debug)]
pub enum Ended {
    /// The worker is shutting down.
    Shutdown,
    /// A v1 agent did not drain a cancelled turn and must be replaced.
    Replace,
    /// The agent would not reopen the bound session.
    Unopened(Unopened),
    /// The agent went away.
    Lost(String),
}

/// Whether `e`, the agent's answer to reopening the bound session, is
/// final: the session is gone or cannot be reopened that way (`gone`), or
/// the agent wants authentication first. Anything else, an internal error
/// or a code it made up, may pass: the link tries again.
#[must_use]
pub fn unopened(e: &agent_client_protocol::Error) -> Option<Unopened> {
    use agent_client_protocol::ErrorCode;
    let gone = match e.code {
        ErrorCode::RESOURCE_NOT_FOUND | ErrorCode::METHOD_NOT_FOUND | ErrorCode::INVALID_PARAMS => {
            true
        }
        ErrorCode::AUTH_REQUIRED => false,
        _ => return None,
    };
    Some(Unopened {
        why: e.to_string(),
        gone,
    })
}

/// How one connection to the agent closed.
#[derive(Debug)]
pub(crate) enum Closed {
    /// The worker shut it down.
    Shutdown,
    /// It is to be replaced.
    Replace,
    /// The agent would not reopen the bound session.
    Unopened(Unopened),
    /// It went away: why, with the end of its stderr.
    Lost(String),
}

/// State the protocol clients share across the agent's restarts.
#[derive(Debug)]
pub struct Shared {
    pub config: LinkConfig,
    /// The agent's session to resume, once it has one.
    pub agent_session: Mutex<Option<String>>,
    /// Set once the worker shuts down: a connection ends, and none is
    /// made again, whether one is open, being made, or waited for.
    pub stopping: tokio::sync::watch::Sender<bool>,
    pub events: mpsc::UnboundedSender<FromAgent>,
    /// How the last session ended.
    pub ended: Mutex<Option<Ended>>,
    pub next_handle: std::sync::atomic::AtomicU64,
    /// The tail of the agent's stderr, for the notice when it dies.
    pub stderr: Arc<Mutex<Vec<u8>>>,
    /// Sets apart each agent's made-up message IDs: random for each
    /// worker, one more for each agent it starts.
    pub mints: std::sync::atomic::AtomicU64,
}

impl Shared {
    #[must_use]
    pub fn new(
        config: LinkConfig,
        agent_session: Option<String>,
        events: mpsc::UnboundedSender<FromAgent>,
        rng: &dyn core_ports::Rng,
    ) -> Self {
        let mut first = [0; 8];
        rng.fill(&mut first);
        Self {
            config,
            agent_session: Mutex::new(agent_session),
            stopping: tokio::sync::watch::channel(false).0,
            events,
            ended: Mutex::new(None),
            next_handle: std::sync::atomic::AtomicU64::new(0),
            stderr: Arc::new(Mutex::new(Vec::new())),
            mints: std::sync::atomic::AtomicU64::new(u64::from_le_bytes(first)),
        }
    }

    /// What sets apart the message IDs the next agent makes up.
    pub fn mint(&self) -> String {
        let n = self
            .mints
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("{n:016x}")
    }

    /// Ends the agent's session and every later one: the worker stops.
    pub fn stop(&self) {
        self.stopping.send_replace(true);
    }

    pub fn send(&self, event: FromAgent) {
        // The runtime outlives every link; a closed channel means it is
        // shutting down and nothing is listening.
        let _ = self.events.send(event);
    }

    pub fn emit(&self, events: Vec<Canonical>, blobs: Vec<NewBlob>) {
        if !events.is_empty() {
            self.send(FromAgent::Events { events, blobs });
        }
    }

    pub fn handle(&self) -> AgentApproval {
        AgentApproval(
            self.next_handle
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
    }

    pub fn end(&self, how: Ended) {
        let mut ended = self
            .ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ended.get_or_insert(how);
    }

    fn stderr_tail(&self) -> String {
        tail_text(&self.stderr)
    }
}

/// How much of the agent's stderr is kept.
const STDERR_TAIL: usize = 4 * 1024;

/// The stderr tail an [`AgentProcess`] kept, as text.
pub(crate) fn tail_text(stderr: &Mutex<Vec<u8>>) -> String {
    let tail = stderr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    String::from_utf8_lossy(&tail).trim().to_owned()
}
/// Longest wait between restarts of an agent that keeps dying.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// The agent as an ACP transport. A process is killed when dropped, so a
/// fallback to v1 on a fresh connection does not leave the probe running.
pub(crate) struct AgentProcess {
    pub(crate) spawn: AgentSpawn,
    pub(crate) cwd: PathBuf,
    /// The end of what it wrote on stderr, at most [`STDERR_TAIL`] bytes.
    pub(crate) stderr: Arc<Mutex<Vec<u8>>>,
}

/// Windows' `CREATE_NO_WINDOW`: a console program started with it gets a hidden console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

impl ConnectTo<Client> for AgentProcess {
    async fn connect_to(
        self,
        client: impl ConnectTo<agent_client_protocol::Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let launch = match self.spawn {
            AgentSpawn::Process(launch) => launch,
            AgentSpawn::InProcess(connect) => {
                let (write, read) = connect();
                let transport = agent_client_protocol::ByteStreams::new(write, read);
                return ConnectTo::<Client>::connect_to(transport, client).await;
            }
        };
        let mut command = tokio::process::Command::new(&launch.program);
        command
            .args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&self.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The worker has no console: without this, Windows gives the agent
        // a window of its own, an empty terminal on the host's screen.
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let mut child = command.spawn().map_err(|e| {
            agent_client_protocol::Error::internal_error()
                .data(format!("cannot start {}: {e}", launch.program.display()))
        })?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            unreachable!("all three are piped");
        };
        let tail = self.stderr.clone();
        tokio::spawn(async move {
            let mut buf = [0; 4096];
            while let Ok(n) = stderr.read(&mut buf).await
                && n > 0
            {
                let mut tail = tail
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                tail.extend_from_slice(&buf[..n]);
                let excess = tail.len().saturating_sub(STDERR_TAIL);
                tail.drain(..excess);
            }
        });
        let transport =
            agent_client_protocol::ByteStreams::new(stdin.compat_write(), stdout.compat());
        let result = ConnectTo::<Client>::connect_to(transport, client).await;
        drop(child);
        result
    }
}

/// Starts the agent and runs its session until it ends.
pub(crate) async fn connect(shared: &Arc<Shared>) -> Closed {
    *shared
        .ended
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    shared
        .stderr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    let v2 = shared.clone();
    let v1 = shared.clone();
    let agent = shared.clone();
    let outcome = Client
        .protocol_connector()
        .with_v2(move || crate::client_v2::Session::new(v2.clone()))
        .with_v1(move || crate::client_v1::Session::new(v1.clone()))
        .connect_to(move || AgentProcess {
            spawn: agent.config.agent.clone(),
            cwd: agent.config.cwd.clone(),
            stderr: agent.stderr.clone(),
        })
        .await;
    let ended = shared
        .ended
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let why = match ended {
        Some(Ended::Shutdown) => return Closed::Shutdown,
        Some(Ended::Replace) => return Closed::Replace,
        Some(Ended::Unopened(unopened)) => return Closed::Unopened(unopened),
        Some(Ended::Lost(why)) => why,
        None => match outcome {
            Ok(()) => "the agent closed the connection".to_owned(),
            Err(e) => e.to_string(),
        },
    };
    let stderr = shared.stderr_tail();
    Closed::Lost(if stderr.is_empty() {
        why
    } else {
        format!("{why}\n{stderr}")
    })
}

/// Runs the agent until the worker shuts down: connects, and after the
/// agent dies, starts it again (with growing pauses while it keeps dying)
/// and resumes its session.
pub async fn run(shared: Arc<Shared>) {
    let mut backoff = Duration::from_millis(500);
    let mut stopping = shared.stopping.subscribe();
    loop {
        if *stopping.borrow() {
            return;
        }
        let started = tokio::time::Instant::now();
        let why = match connect(&shared).await {
            Closed::Shutdown => return,
            Closed::Replace => {
                shared.send(FromAgent::Restarting {
                    why: "the agent did not stop the cancelled turn in time".to_owned(),
                });
                continue;
            }
            // Until a client resumes the session: a new link.
            Closed::Unopened(unopened) => {
                shared.send(FromAgent::Unopened(unopened));
                return;
            }
            Closed::Lost(why) => why,
        };
        shared.send(FromAgent::Restarting { why });
        // An agent that ran for a while gets a quick restart.
        if started.elapsed() > MAX_BACKOFF {
            backoff = Duration::from_millis(500);
        }
        tokio::select! {
            () = tokio::time::sleep(backoff) => {}
            () = async { drop(stopping.wait_for(|s| *s).await) } => return,
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}
