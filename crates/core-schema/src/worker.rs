//! What acp-worker and its clients (collied, desktop-tui) say over
//! `WorkerIpc` (design §6), and what `acp-worker list` answers.
//!
//! Each side's first frame is a [`WorkerHello`]; a client whose
//! [`WORKER_HASH`] differs is answered and then closed, so a worker
//! left running across an update is told apart instead of misread. The
//! protocol has its own hash: the network's (`WIRE_HASH`) does not move
//! when only this local one changes, and phones never speak it.
//!
//! After the hellos, the client sends [`ToWorker`] frames and the worker
//! sends [`FromWorker`] frames, both postcard.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::collab::{
    Delivery, ReadOut, SessionRef, SessionRequest, SessionSummary, WaitLimit, Waited,
};
use crate::control::AgentSession;
use crate::event::{ConfigOption, Decision};
use crate::ids::{DeviceId, FenceEpoch, PromptId, RequestId, Seq, SessionId, TurnId, UnixMillis};
use crate::live::LiveBody;
use crate::prompt::Part;

pub static WORKER_HASH: [u8; 32] =
    crate::schema_hash!(WorkerHello, ToWorker, FromWorker, WorkerRecord, Listing);

/// What `acp-worker list` writes on its stdout, one postcard frame: the
/// sessions an agent keeps itself (ACP `session/list`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Listing {
    /// What the agent listed, every page of it unless `complete` is false:
    /// there were more than one listing takes.
    Listed {
        sessions: Vec<AgentSession>,
        complete: bool,
    },
    /// The agent does not list its sessions.
    Unsupported,
    /// The agent could not be started or failed; why, with the end of what
    /// it wrote on stderr.
    Failed(String),
}

/// How a live worker is reached, as its presence file says (design §6).
/// Readers find workers by their locks, never by this file alone: a worker
/// that died may have left it behind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct WorkerRecord {
    /// Its socket path or pipe name.
    pub endpoint: String,
    pub pid: u32,
    pub started_at: UnixMillis,
}

/// The first frame each way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct WorkerHello {
    pub schema_hash: [u8; 32],
    /// The sender's build, for the message shown on a mismatch.
    pub build_version: String,
    /// The worker's session; `None` from a client.
    pub session: Option<SessionId>,
}

/// A client's request, answered by a [`FromWorker::Reply`] with the same
/// `id`. Answers can come out of order: a coordination wait is answered
/// when it is granted, an agent's configuration when the agent replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ToWorker {
    pub id: u32,
    pub request: WorkerRequest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum WorkerRequest {
    /// Every persisted event with `updated_seq > after`, as
    /// [`FromWorker::Live`] events, then [`WorkerReply::CaughtUp`], then
    /// everything live as it happens.
    Subscribe {
        after: Seq,
        /// The subscriber arbitrates coordination (collied): it is sent
        /// [`FromWorker::Holding`] and [`FromWorker::Coordinate`]. At most
        /// one per worker.
        arbiter: bool,
        /// It is also sent what is not persisted yet, as it streams
        /// ([`LiveBody::Snapshot`] and [`LiveBody::Delta`]): who shows the
        /// session wants it; the arbiter, which acts on events, does not.
        live: bool,
    },
    /// Starts a turn, or queues the prompt for the next one.
    Prompt {
        id: PromptId,
        content: Vec<Part>,
    },
    /// Adds to the running `turn`.
    Steer {
        turn: TurnId,
        content: Vec<Part>,
    },
    /// Stops the running `turn`.
    Cancel {
        turn: TurnId,
    },
    /// Stops the running turn, if any, and drops every queued prompt: the
    /// turn they waited for ends `Cancelled` before it starts.
    Abort,
    Resolve {
        request_id: RequestId,
        fence_epoch: FenceEpoch,
        by_device: DeviceId,
        decision: Decision,
    },
    SetConfig {
        id: String,
        value: ConfigValue,
    },
    /// The agent's coordination request, from the worker's MCP shim;
    /// answered with [`WorkerReply::Coordination`].
    Coordinate(CoordRequest),
    /// The arbiter's answer to a [`FromWorker::Coordinate`].
    Coordinated {
        id: u32,
        outcome: CoordOutcome,
    },
    /// Where the session stands now; answered with
    /// [`WorkerReply::Status`].
    Status,
    /// Ends the agent and the worker.
    Shutdown,
    /// Writes the user's title for the session (`None` takes it back);
    /// answered with [`WorkerReply::Done`] once it is persisted, at once
    /// if it is that already.
    Retitle {
        title: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ConfigValue {
    Choice(String),
    Boolean(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FromWorker {
    Reply {
        id: u32,
        outcome: Result<WorkerReply, WorkerError>,
    },
    /// The session's events and live text, as Ch1-Live carries them.
    Live(LiveBody),
    /// The agent asks for coordination; answered with
    /// [`WorkerRequest::Coordinated`]. Sent to the subscriber that declared
    /// itself the arbiter.
    Coordinate { id: u32, request: CoordRequest },
    /// The agent no longer waits for its coordination request `id` (the
    /// call was cancelled, or its MCP server went): the arbiter ends it
    /// wherever it waits, answering [`CoordOutcome::Cancelled`]. A grant
    /// already on its way is given back by the worker.
    Withdraw { id: u32 },
    /// Sent to a new arbiter right after it caught up: what the session
    /// holds already. An arbiter keeps its table in memory, so one that
    /// restarted learns it again from the holders.
    Holding { resources: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum WorkerReply {
    /// Every event up to `seq` was sent; live ones follow.
    CaughtUp {
        seq: Seq,
    },
    PromptAccepted {
        turn: TurnId,
    },
    PromptQueued {
        turn_target: TurnId,
    },
    SteerAccepted {
        turn: TurnId,
    },
    SteerQueued {
        turn_target: TurnId,
    },
    CancelSent,
    Resolved,
    ConfigSet,
    Coordination(CoordOutcome),
    Status(SessionStatus),
    ShuttingDown,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum WorkerError {
    /// The approval belongs to an earlier fence: the worker restarted or
    /// the turn moved on since it was asked.
    Stale,
    /// Already resolved, by this or another device.
    AlreadyResolved,
    NotFound,
    /// The turn named is not the running one.
    NotRunning,
    /// The agent refused or failed; its message.
    Agent(String),
    Refused(String),
}

/// Where a session stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SessionStatus {
    /// Whether the agent is connected and ready.
    pub ready: bool,
    pub running: Option<TurnId>,
    /// Prompts waiting for the next turn.
    pub queued: u32,
    /// The latest turn that ended.
    pub last_ended: Option<TurnId>,
    /// Open questions for a person: request and title.
    pub approvals: Vec<(RequestId, String)>,
    pub options: Vec<ConfigOption>,
}

/// What the agent asks through its Coordination MCP (design §6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CoordRequest {
    /// Resources and topics, scoped to the host.
    Resource(ResourceRequest),
    /// Sessions of the caller's collaboration tree, on any host.
    Session(SessionRequest),
}

/// Resources and topics: the host's arbiter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ResourceRequest {
    /// Takes `resource` exclusively, or fails at once if another session
    /// holds it.
    Claim {
        resource: String,
    },
    Release {
        resource: String,
    },
    /// Waits until `resource` is free, then holds it. Refused at once when
    /// the wait would close a cycle.
    Wait {
        resource: String,
        limit: Option<WaitLimit>,
    },
    /// Posts `message` on `topic` to every session listening there.
    Notify {
        topic: String,
        message: String,
    },
    /// Waits for the next message posted on `topic`.
    Listen {
        topic: String,
        limit: Option<WaitLimit>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CoordOutcome {
    Held,
    Released,
    Notified {
        delivered: u32,
    },
    /// What a [`ResourceRequest::Listen`] waited for.
    Message {
        from: SessionId,
        message: String,
    },
    /// Held by another session.
    Busy {
        holder: SessionId,
    },
    /// The wait would deadlock, or did and was ended for it, or the claim
    /// could never succeed: the sessions in the cycle, possibly on several
    /// hosts.
    Deadlock {
        cycle: Vec<SessionRef>,
    },
    Spawned {
        session: SessionRef,
        turn: TurnId,
    },
    Sent(Delivery),
    Waited(Waited),
    Read(ReadOut),
    Sessions(Vec<SessionSummary>),
    Cancelled,
    /// The wait's limit ran out first. Only the wait ended: what the
    /// session holds, it still holds.
    TimedOut,
    /// No arbiter now (collied is down); try again.
    Unavailable,
    Refused(String),
}
