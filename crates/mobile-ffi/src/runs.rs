//! Parallel runs as the app sees them: the runs a host keeps, and their
//! members compared.

use core_schema::hex::hex;
use core_schema::run::{Diff, MemberSummary, Run, RunSummary, Stage};

use crate::views::{ClosedView, StopView, closed_view, stop};

/// A session's place in a run.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RunMemberRef {
    pub run: String,
    pub ordinal: u8,
}

/// A run as the host keeps it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RunView {
    pub id: String,
    pub created_at_ms: u64,
    /// The repository as it was named.
    pub repo: String,
    /// The commit every member starts from.
    pub base: String,
    /// The branch the members land on; none for a commit.
    pub branch: Option<String>,
    pub prompt: String,
    pub cancelled: bool,
    pub members: Vec<RunMemberView>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RunMemberView {
    pub ordinal: u8,
    pub agent: String,
    pub mode: Option<String>,
    /// Its session, whether or not it began.
    pub session: String,
    pub stage: StageView,
}

/// How far a member got.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum StageView {
    Waiting,
    /// Its session exists; its prompt is on its way.
    Started,
    Prompted,
    /// Stopped short; `started`: its session exists.
    Failed {
        why: String,
        started: bool,
    },
    Cancelled,
}

pub(crate) fn run_view(run: &Run) -> RunView {
    RunView {
        id: hex(&run.run.0),
        created_at_ms: run.created_at.0,
        repo: run.repo.clone(),
        base: run.base.clone(),
        branch: run.branch.clone(),
        // Cut where it is told: shown so.
        prompt: if run.prompt.cut {
            format!("{}…", run.prompt.text)
        } else {
            run.prompt.text.clone()
        },
        cancelled: run.cancelled,
        members: run
            .members
            .iter()
            .map(|m| RunMemberView {
                ordinal: m.ordinal,
                agent: m.agent.clone(),
                mode: m.mode.clone(),
                session: hex(&m.session.0),
                stage: match &m.stage {
                    Stage::Waiting => StageView::Waiting,
                    Stage::Started => StageView::Started,
                    Stage::Prompted => StageView::Prompted,
                    Stage::Failed { why, started } => StageView::Failed {
                        why: why.clone(),
                        started: *started,
                    },
                    Stage::Cancelled => StageView::Cancelled,
                },
            })
            .collect(),
    }
}

/// One of the host's agents, and how many members run it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RunAgentArg {
    pub agent: String,
    pub count: u8,
    pub mode: Option<String>,
}

/// Most members a run has.
#[uniffi::export]
#[must_use]
pub fn max_run_members() -> u8 {
    u8::try_from(core_schema::run::MAX_MEMBERS).unwrap_or(u8::MAX)
}

/// A run's members compared.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RunSummaryView {
    pub run: String,
    pub members: Vec<MemberSummaryView>,
}

/// One member; `compared` is none while it has no session.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MemberSummaryView {
    pub ordinal: u8,
    pub compared: Option<ComparedView>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ComparedView {
    /// How its last ended turn stopped.
    pub stop: Option<StopView>,
    /// The start of its final reply, and whether more follows.
    pub reply: Option<String>,
    pub reply_cut: bool,
    pub closed: Option<ClosedView>,
    pub changes: DiffView,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DiffView {
    Totals {
        files: u32,
        added: u64,
        removed: u64,
    },
    Discarded,
    Unreadable {
        why: String,
    },
}

pub(crate) fn summary_view(summary: RunSummary) -> RunSummaryView {
    RunSummaryView {
        run: hex(&summary.run.0),
        members: summary
            .members
            .into_iter()
            .map(|MemberSummary { ordinal, compared }| MemberSummaryView {
                ordinal,
                compared: compared.map(|c| ComparedView {
                    stop: c.stop.as_ref().map(stop),
                    reply_cut: c.reply.as_ref().is_some_and(|r| r.cut),
                    reply: c.reply.map(|r| r.text),
                    closed: c.closed.as_ref().map(closed_view),
                    changes: match c.changes {
                        Diff::Totals(t) => DiffView::Totals {
                            files: t.files,
                            added: t.added,
                            removed: t.removed,
                        },
                        Diff::Discarded => DiffView::Discarded,
                        Diff::Unreadable(why) => DiffView::Unreadable { why },
                    },
                }),
            })
            .collect(),
    }
}
