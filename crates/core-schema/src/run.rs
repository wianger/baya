//! Parallel runs: one prompt given to several agents at once, each in a
//! worktree of the same repository started from the same commit, so their
//! work can be compared and one of them landed.
//!
//! A run is the host's record of what was asked and what became of each
//! member; the members themselves are ordinary sessions, which know their
//! run from their origin.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::control::ChangeTotals;
use crate::event::{Closed, StopReason};
use crate::hex::{hex, unhex};
use crate::ids::{RunId, SessionId, UnixMillis};
use crate::prompt::Part;

/// Most members a run has.
pub const MAX_MEMBERS: usize = 8;

/// Most characters of an excerpt: of a member's final reply in a
/// summary, and of a run's prompt wherever the run is told.
pub const EXCERPT: usize = 600;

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
    pub prompt: Vec<Part>,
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
    /// The start of the prompt's text: the whole of it is in each
    /// member's session.
    pub prompt: Excerpt,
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

/// A run's members side by side, as they are when asked: what a client
/// compares them by beyond their sessions' rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct RunSummary {
    pub run: RunId,
    pub members: Vec<MemberSummary>,
}

/// One member; `compared` is `None` while it has no session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MemberSummary {
    pub ordinal: u8,
    pub compared: Option<Compared>,
}

/// What a member's session came to so far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Compared {
    /// How its last ended turn stopped; `None` before one ended.
    pub stop: Option<StopReason>,
    /// The agent's last message in its last ended turn.
    pub reply: Option<Excerpt>,
    /// Its work landed, or its worktree was discarded.
    pub closed: Option<Closed>,
    pub changes: Diff,
}

/// The start of a text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Excerpt {
    /// At most [`EXCERPT`] characters.
    pub text: String,
    /// More follows.
    pub cut: bool,
}

impl Excerpt {
    /// The first [`EXCERPT`] characters of `text`.
    #[must_use]
    pub fn of(text: &str) -> Self {
        match text.char_indices().nth(EXCERPT) {
            Some((at, _)) => Self {
                text: text[..at].to_owned(),
                cut: true,
            },
            None => Self {
                text: text.to_owned(),
                cut: false,
            },
        }
    }
}

/// What a member changed: since its base, or in what landed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Diff {
    Totals(ChangeTotals),
    /// Its worktree was discarded, and its changes with it.
    Discarded,
    /// They could not be read: why.
    Unreadable(String),
}

#[cfg(test)]
mod tests {
    use super::{EXCERPT, Excerpt, RunMember};
    use crate::ids::RunId;

    #[test]
    fn an_excerpt_is_cut_between_characters() {
        let short = Excerpt::of("done");
        assert_eq!((short.text.as_str(), short.cut), ("done", false));
        let exact = "字".repeat(EXCERPT);
        assert!(!Excerpt::of(&exact).cut);
        let long = Excerpt::of(&format!("{exact}多"));
        assert_eq!((long.text, long.cut), (exact, true));
    }

    #[test]
    fn a_member_reads_back_as_it_was_written() {
        let member = RunMember {
            run: RunId([0xab; 16]),
            ordinal: 7,
        };
        assert_eq!(RunMember::parse(&member.text()), Some(member));
        assert_eq!(RunMember::parse("ab:7"), None);
        assert_eq!(RunMember::parse(&format!("{}:256", "ab".repeat(16))), None);
    }
}
