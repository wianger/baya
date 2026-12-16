//! Sessions working with sessions (design §6, Coordination MCP): how they
//! are referenced across hosts, what an agent may ask of another session,
//! and what it is told.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::{Closed, StopReason};
use crate::hex::{hex, unhex};
use crate::ids::{DeviceId, RequestId, Seq, SessionId, TurnId};

/// A session on any host.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct SessionRef {
    pub host: DeviceId,
    pub session: SessionId,
}

impl SessionRef {
    /// `<host>:<session hex>`, the form agents see and give back.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}:{}", self.host, hex(&self.session.0))
    }

    /// Reads [`SessionRef::text`] back.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (host, session) = text.split_once(':')?;
        Some(Self {
            host: DeviceId::new(host).ok()?,
            session: SessionId(unhex(session)?),
        })
    }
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
    /// Further directories the agent works in besides `path`, in the
    /// agent's order: an imported session keeps those its agent listed.
    pub dirs: Vec<String>,
    /// A worktree's repository and the branch it came from: where it
    /// lands. `None` for a direct or snapshot workspace.
    pub source: Option<WorkspaceSource>,
}

/// The repository a worktree was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct WorkspaceSource {
    /// The repository's directory on the host.
    pub repo: String,
    /// The branch (jj: bookmark) the worktree started from; `None` when it
    /// started from a commit or a detached head, so landing it names one.
    pub branch: Option<String>,
}

/// Where a session's changes are read: its workspace, from its base to
/// what the workspace holds; once its work landed, its repository, from
/// its base to the landed commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangesSource {
    pub dir: String,
    pub base: String,
    /// The landed commit: the state its changes are of.
    pub landed: Option<String>,
}

/// Why a session has no changes to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoChanges {
    /// Its workspace is in no repository.
    NotARepository,
    /// Its worktree was thrown away, its changes with it.
    Discarded,
}

impl Workspace {
    /// Where the changes of a session working here are read, `closed` being
    /// how it ended, if it did.
    ///
    /// # Errors
    /// It has none to read.
    pub fn changes_source(&self, closed: Option<&Closed>) -> Result<ChangesSource, NoChanges> {
        let base = self.base.clone().ok_or(NoChanges::NotARepository)?;
        match (closed, &self.source) {
            (None, _) => Ok(ChangesSource {
                dir: self.path.clone(),
                base,
                landed: None,
            }),
            (Some(Closed::Landed { commit, .. }), Some(source)) => Ok(ChangesSource {
                dir: source.repo.clone(),
                base,
                landed: Some(commit.clone()),
            }),
            (Some(_), _) => Err(NoChanges::Discarded),
        }
    }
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

/// The session primitives (design §6), each scoped to the caller's
/// collaboration tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum SessionRequest {
    Spawn(Spawn),
    /// A prompt for the target; a steer when `steering` and a turn runs
    /// there.
    Send {
        target: SessionRef,
        prompt: String,
        steering: bool,
    },
    Wait {
        target: SessionRef,
        until: WaitUntil,
        wake_on_blocked: bool,
        /// Gives up after this long ([`CoordOutcome::TimedOut`]); waits as
        /// long as it takes when `None`.
        ///
        /// [`CoordOutcome::TimedOut`]: crate::worker::CoordOutcome::TimedOut
        limit: Option<WaitLimit>,
    },
    Read {
        target: SessionRef,
        view: ReadView,
    },
    /// The caller's tree on `host` (a host ID or label; this host if
    /// `None`).
    List {
        host: Option<String>,
    },
    /// Cancels the target's running turn and drops its queue.
    Cancel {
        target: SessionRef,
    },
}

/// How long a wait may last, in milliseconds: an agent gives whole
/// seconds, 1 s to a day; a wait handed to another host carries what is
/// left of its own, which may be less.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub struct WaitLimit(u32);

impl WaitLimit {
    /// The longest limit: a day.
    pub const MAX_SECS: u32 = 86_400;

    /// `None` outside 1 s to [`Self::MAX_SECS`].
    #[must_use]
    pub const fn from_secs(secs: u32) -> Option<Self> {
        if secs >= 1 && secs <= Self::MAX_SECS {
            Some(Self(secs * 1000))
        } else {
            None
        }
    }

    /// What is `left` of a limit, if a millisecond or more.
    #[must_use]
    pub fn left(left: std::time::Duration) -> Option<Self> {
        let millis = u32::try_from(left.as_millis()).ok()?;
        (1..=Self::MAX_SECS * 1000)
            .contains(&millis)
            .then_some(Self(millis))
    }

    #[must_use]
    pub const fn duration(self) -> std::time::Duration {
        std::time::Duration::from_millis(self.0 as u64)
    }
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

/// What a path holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Entry {
    File,
    Executable,
    Symlink,
    /// Another repository's commit.
    Submodule,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FileChange {
    pub path: String,
    /// Where a renamed or copied file came from.
    pub from: Option<String>,
    pub kind: ChangeKind,
    /// What the path holds; a deleted path, what it held.
    pub entry: Entry,
    /// What it held before, when its mode or type changed.
    pub was: Option<Entry>,
    /// Lines added and removed; `None` for a binary file or a submodule.
    pub lines: Option<(u64, u64)>,
}

/// Most bytes of the patch a [`DiffView`] carries.
pub const PATCH_BYTES: usize = 1 << 20;

/// A workspace's changes since its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DiffView {
    pub base: String,
    /// Every file changed.
    pub files: Vec<FileChange>,
    /// The unified diff, whole files only, at most [`PATCH_BYTES`]; a
    /// binary file is named, not given.
    pub patch: String,
    /// The files changed whose part of the patch did not fit, in order.
    pub left_out: Vec<String>,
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
    /// The prompt waited for was dropped before it ran (an abort).
    Dropped,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_refs_read_back_their_text() {
        let r = SessionRef {
            host: DeviceId::from_static("nHost1CNTRL"),
            session: SessionId([0xab; 16]),
        };
        assert_eq!(r.text(), format!("nHost1CNTRL:{}", hex(&[0xab; 16])));
        assert_eq!(SessionRef::parse(&r.text()), Some(r));
        assert_eq!(SessionRef::parse("nHost1CNTRL"), None);
        assert_eq!(SessionRef::parse(&r.text().to_uppercase()), None);
    }
}
