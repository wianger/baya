//! Parallel runs: one prompt given to several agents at once, each in a
//! worktree of the same repository started from the same commit, so their
//! work can be compared and one of them landed.
//!
//! A run is the host's record of what was asked and what became of each
//! member; the members themselves are ordinary sessions, which know their
//! run from their origin.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::Block;
use crate::hex::{hex, unhex};
use crate::ids::{RunId, SessionId, UnixMillis};

/// Most members a run has.
pub const MAX_MEMBERS: usize = 8;

/// A session's place in a run: its `ordinal`, from 0, in the order the
/// run's agents were asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub struct RunMember {
    pub run: RunId,
    pub ordinal: u8,
}

impl RunMember {
    /// `<run hex>:<ordinal>`, as a worker is told it.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}:{}", hex(&self.run.0), self.ordinal)
    }

    /// Reads [`RunMember::text`] back.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (run, ordinal) = text.split_once(':')?;
        Some(Self {
            run: RunId(unhex(run)?),
            ordinal: ordinal.parse().ok()?,
        })
    }
}

/// One of the host's agents, and how many members run it: the same agent
/// twice is two samples of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct RunAgent {
    pub agent: String,
    pub count: u8,
    /// Its mode to set before the prompt, a value of its mode option.
    pub mode: Option<String>,
}

/// What a client asks for: `prompt` given to every member, each in a new
/// worktree of `repo` from `base` (or the repository's default).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct NewRun {
    pub run: RunId,
    pub agents: Vec<RunAgent>,
    /// One of the host's repository aliases, or an absolute path.
    pub repo: String,
    pub base: Option<String>,
    pub prompt: Vec<Block>,
}

/// A run as the host keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Run {
    pub run: RunId,
    pub created_at: UnixMillis,
    /// The repository as it was named.
    pub repo: String,
    /// The commit every member starts from, resolved once.
    pub base: String,
    /// The branch that named it, which the members land on; `None` for a
    /// commit.
    pub branch: Option<String>,
    /// The prompt's text.
    pub prompt: String,
    /// Asked to stop: members not yet started never are.
    pub cancelled: bool,
    pub members: Vec<Member>,
}

/// One member of a run. Its session ID is chosen before anything starts,
/// so a member is the same session whoever asks again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Member {
    pub ordinal: u8,
    pub agent: String,
    pub mode: Option<String>,
    pub session: SessionId,
    pub stage: Stage,
}

/// How far a member got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Stage {
    /// Not started yet.
    Waiting,
    /// Its session exists; its prompt is on its way.
    Started,
    /// Its session has the prompt: it is the session's from here on.
    Prompted,
    /// It stopped short; `started` says whether its session exists.
    Failed { why: String, started: bool },
    /// The run was cancelled before it started.
    Cancelled,
}

impl Stage {
    /// Whether nothing more will happen to the member as part of its run.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        !matches!(self, Self::Waiting | Self::Started)
    }

    /// Whether the member's session exists.
    #[must_use]
    pub fn has_session(&self) -> bool {
        match self {
            Self::Started | Self::Prompted => true,
            Self::Failed { started, .. } => *started,
            Self::Waiting | Self::Cancelled => false,
        }
    }
}

impl Run {
    /// Whether every member is settled.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.members.iter().all(|m| m.stage.is_settled())
    }
}
