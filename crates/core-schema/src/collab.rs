//! Sessions working with sessions (design §6, Coordination MCP): how they
//! are referenced across hosts, what an agent may ask of another session,
//! and what it is told.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::StopReason;
use crate::ids::{DeviceId, RequestId, Seq, SessionId, TurnId};

/// A session anywhere in the Trust Ring.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct SessionRef {
    pub host: DeviceId,
    pub session: SessionId,
}

/// Carried down a chain of spawns: a fuse against agents spawning each
/// other forever, not a security boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SpawnBudget {
    /// Levels the session may still spawn below itself; 0 spawns nothing.
    pub remaining_depth: u8,
    /// The root of the collaboration tree.
    pub root: SessionRef,
}

impl SpawnBudget {
    /// A root session's budget.
    pub const ROOT_DEPTH: u8 = 3;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum WorkspaceMode {
    /// A directory the user chose.
    Direct,
    /// A worktree of its own, on a branch of its own.
    Worktree,
    /// A detached worktree of a snapshot of the parent's working state.
    Snapshot,
}

/// Where a session works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Workspace {
    pub mode: WorkspaceMode,
    pub path: String,
    /// The commit the workspace started from: what its diff is taken
    /// against. `None` for a directory that is not a repository.
    pub base: Option<String>,
}

/// `session_spawn`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Spawn {
    /// An agent registered in the target host's configuration.
    pub agent: String,
    pub prompt: String,
    pub workspace: WorkspaceMode,
    /// A host ID or unique label; this host when `None`.
    pub target_host: Option<String>,
    /// A repository alias or absolute path on the target host; the
    /// parent's repository when `None` (only on the parent's host).
    pub repo: Option<String>,
    /// What a `Worktree` starts from; the repository's HEAD when `None`.
    pub base: Option<String>,
    /// The agent's mode (a value of its mode option).
    pub mode: Option<String>,
}

/// What `session_wait` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum WaitUntil {
    /// The turn ends; the caller's last delivery to the session if `None`.
    Turn(Option<TurnId>),
    /// No turn runs and none is queued.
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ReadView {
    /// The text of the agent's last message in the last ended turn.
    FinalReply,
    /// The workspace's changes since its base.
    Diff,
    /// The most recently updated entities, summarized.
    Events { last: u32 },
}

/// How a prompt sent with `session_send` was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Delivery {
    Started(TurnId),
    Queued(TurnId),
    Steered(TurnId),
    SteerQueued(TurnId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FileChange {
    pub path: String,
    /// Where a renamed or copied file came from.
    pub from: Option<String>,
    pub kind: ChangeKind,
    /// Lines added and removed; `None` for a binary file.
    pub lines: Option<(u64, u64)>,
}

/// A workspace's changes since its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DiffView {
    pub base: String,
    pub files: Vec<FileChange>,
    /// The unified diff, binary files included.
    pub patch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct EventSummary {
    pub seq: Seq,
    pub line: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ReadOut {
    FinalReply(Option<String>),
    Diff(DiffView),
    Events(Vec<EventSummary>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Liveness {
    Live,
    /// Its worker holds its lock but does not answer.
    Unresponsive,
    /// Its worker is gone; the session can be resumed.
    Dead,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SessionSummary {
    pub session: SessionRef,
    pub parent: Option<SessionRef>,
    pub agent: String,
    pub liveness: Liveness,
    pub running: Option<TurnId>,
    pub approvals: u32,
}

/// The outcome of `session_wait`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Waited {
    Ended {
        turn: TurnId,
        stop: Option<StopReason>,
    },
    /// The session asks a person to decide.
    Blocked {
        request_id: RequestId,
        title: String,
    },
    /// The session's worker died.
    Lost,
}
