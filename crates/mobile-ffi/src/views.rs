//! What the app is shown (design §9): immutable records built from the
//! engine's state. IDs cross as text: device IDs as they are, session,
//! request and blob IDs in hex. An open session is told as a diff: the
//! timeline entries that changed, and its order only when it changed.

use std::collections::BTreeMap;

use core_reducer::{TimelineItem, TurnStatus, ViewChanges};
use core_schema::collab::{Liveness, WorkspaceMode};
use core_schema::control::{HostSession, PathKind, PendingApproval};
use core_schema::event::{
    Activity, ApprovalKind, ApprovalOption, Block, BlockContent, Closed, CompactionStatus,
    ConfigCategory, ConfigKind, Event, EventKey, FileOp, PlanBody, PlanStatus, ResourceBody, Role,
    Severity, StateField, StateKey, StopReason, ToolContent, ToolKind, ToolStatus,
};
use core_schema::hex::hex;
use core_schema::ids::RequestId;
use core_schema::term::TermEntry;

use crate::engine::{self, DialFailure, OpenSession, Phase};
use crate::runs::RunMemberRef;

// ---------------------------------------------------------------- hosts

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HostView {
    pub id: String,
    pub label: String,
    pub address: String,
    pub linked: bool,
    /// `None` until the host says how it is reached.
    pub direct: Option<bool>,
    pub relay_region: Option<String>,
    pub rtt_ms: Option<u32>,
    pub agents: Vec<String>,
    pub repos: Vec<String>,
    /// The host shows its desktop.
    pub desktop: bool,
    /// Why it was last not reached, while it is not linked.
    pub problem: Option<String>,
    /// It speaks another protocol: one side needs updating.
    pub version_mismatch: bool,
}

fn problem(failure: Option<&DialFailure>) -> (Option<String>, bool) {
    let text = failure.map(|p| match p {
        DialFailure::VersionMismatch { peer_build } => {
            format!("the host runs build {peer_build}, which speaks another protocol")
        }
        DialFailure::Failed(why) => why.clone(),
    });
    (
        text,
        matches!(failure, Some(DialFailure::VersionMismatch { .. })),
    )
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UnreachedView {
    pub address: String,
    /// Why the last attempt failed, if one did.
    pub problem: Option<String>,
    /// The host speaks another protocol: one side needs updating.
    pub version_mismatch: bool,
}

pub(crate) fn host(state: &engine::HostState) -> HostView {
    let (direct, relay_region) = match &state.path {
        None => (None, None),
        Some(PathKind::Direct) => (Some(true), None),
        Some(PathKind::Relay { region }) => (Some(false), Some(region.clone())),
    };
    HostView {
        id: state.id.to_string(),
        label: state.label.clone(),
        address: state.address.clone(),
        linked: state.linked,
        direct,
        relay_region,
        rtt_ms: state
            .rtt
            .map(|rtt| u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX)),
        agents: state.agents.clone(),
        repos: state.repos.clone(),
        desktop: state.desktop,
        problem: problem(state.problem.as_ref()).0,
        version_mismatch: problem(state.problem.as_ref()).1,
    }
}

pub(crate) fn unreached(u: &engine::Unreached) -> UnreachedView {
    let (problem, version_mismatch) = problem(u.problem.as_ref());
    UnreachedView {
        address: u.address.clone(),
        problem,
        version_mismatch,
    }
}

// ---------------------------------------------------------------- inbox

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LivenessView {
    Live,
    Unresponsive,
    Dead,
}

/// Where a session works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum WorkspaceModeView {
    /// In a directory of the user's, beside them.
    Direct,
    /// In a worktree of its own, which lands on the branch it came from.
    Worktree,
    /// In a throwaway copy.
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SessionRow {
    pub host: String,
    pub id: String,
    pub title: String,
    pub agent: String,
    pub workspace: String,
    pub workspace_mode: WorkspaceModeView,
    /// The branch (jj: bookmark) a worktree came from, which it lands on.
    pub lands_on: Option<String>,
    /// `host/session` of the session that spawned it.
    pub parent: Option<String>,
    /// The parallel run it is a member of.
    pub run: Option<RunMemberRef>,
    pub liveness: LivenessView,
    pub running: Option<u32>,
    pub ended: Option<u32>,
    pub queued: u32,
    pub approvals: u32,
    pub updated_at_ms: u64,
}

pub(crate) fn session_row(host: &str, s: &HostSession) -> SessionRow {
    SessionRow {
        host: host.to_owned(),
        id: hex(&s.id.0),
        title: s.title.clone(),
        agent: s.agent.clone(),
        workspace: s.workspace.path.clone(),
        workspace_mode: match s.workspace.mode {
            WorkspaceMode::Direct => WorkspaceModeView::Direct,
            WorkspaceMode::Worktree => WorkspaceModeView::Worktree,
            WorkspaceMode::Snapshot => WorkspaceModeView::Snapshot,
        },
        lands_on: s
            .workspace
            .source
            .as_ref()
            .and_then(|source| source.branch.clone()),
        parent: s
            .parent
            .map(|p| format!("{}/{}", p.host, hex(&p.session.0))),
        run: s.run.map(|r| RunMemberRef {
            run: hex(&r.run.0),
            ordinal: r.ordinal,
        }),
        liveness: match s.liveness {
            Liveness::Live => LivenessView::Live,
            Liveness::Unresponsive => LivenessView::Unresponsive,
            Liveness::Dead => LivenessView::Dead,
        },
        running: s.running.map(|t| t.0),
        ended: s.ended.map(|t| t.0),
        queued: s.queued,
        approvals: s.approvals,
        updated_at_ms: s.updated_at.0,
    }
}

// ---------------------------------------------------------------- approvals

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ApprovalOptionView {
    pub id: String,
    pub label: String,
    /// `allow_once`, `allow_always`, `reject_once`, `reject_always` or
    /// the agent's own word.
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ApprovalView {
    pub host: String,
    pub session: String,
    pub request_id: String,
    pub fence_epoch: u32,
    pub title: String,
    pub summary: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub options: Vec<ApprovalOptionView>,
    pub expires_at_ms: u64,
}

fn option_kind(kind: &ApprovalKind) -> String {
    match kind {
        ApprovalKind::AllowOnce => "allow_once".to_owned(),
        ApprovalKind::AllowAlways => "allow_always".to_owned(),
        ApprovalKind::RejectOnce => "reject_once".to_owned(),
        ApprovalKind::RejectAlways => "reject_always".to_owned(),
        ApprovalKind::Other(other) => other.clone(),
    }
}

pub(crate) fn approval(a: &PendingApproval) -> ApprovalView {
    ApprovalView {
        host: a.host.to_string(),
        session: hex(&a.session.0),
        request_id: hex(&a.request_id.0),
        fence_epoch: a.fence_epoch.0,
        title: a.context.title.clone(),
        summary: a.context.summary.clone(),
        command: a.context.command.as_ref().map(|c| c.command.clone()),
        cwd: a.context.command.as_ref().map(|c| c.cwd.clone()),
        options: a
            .context
            .options
            .iter()
            .map(|o| ApprovalOptionView {
                id: o.id.clone(),
                label: o.label.clone(),
                kind: option_kind(&o.kind),
            })
            .collect(),
        expires_at_ms: a.context.expires_at.0,
    }
}

// ---------------------------------------------------------------- terminals

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TermView {
    pub id: u32,
    pub name: Option<String>,
    pub title: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub status: Option<String>,
    /// How it ended, once it did.
    pub ended: Option<String>,
    /// The session it belongs to, if it is one's.
    pub belongs: Option<BelongsView>,
}

/// A terminal's session, and how it is that session's.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct BelongsView {
    pub session: String,
    /// Its companion shell; else a terminal its agent runs.
    pub companion: bool,
    /// The companion's start, which stopping it names.
    pub shell: Option<String>,
}

pub(crate) fn term(t: &TermEntry) -> TermView {
    TermView {
        id: t.id.0,
        name: t.name.clone(),
        title: t.title.clone(),
        argv: t.argv.clone(),
        cwd: t.cwd.clone(),
        cols: t.cols,
        rows: t.rows,
        status: t.status.clone(),
        ended: t.ended.clone(),
        belongs: t.association.as_ref().map(|a| BelongsView {
            session: hex(&a.session.0),
            companion: a.role == core_schema::term::TermRole::Companion,
            shell: a.shell.clone(),
        }),
    }
}

// ---------------------------------------------------------------- sessions

/// Why a turn ended.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum StopView {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    /// The turn failed; the agent's message, if any.
    Error {
        why: Option<String>,
    },
    Other {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PhaseView {
    Loading,
    Syncing,
    Live,
    Settled,
    Offline,
    Gone,
    Failed { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BlockView {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    /// Pull `blob` with its `size` to show it.
    Image {
        blob: String,
        size: u64,
        mime: String,
        width: Option<u32>,
        height: Option<u32>,
    },
    Audio {
        blob: String,
        size: u64,
        mime: String,
    },
    Link {
        uri: String,
        name: String,
    },
    /// Embedded contents: `text` inline, or a `blob` of `size` bytes.
    Resource {
        uri: String,
        /// What a person calls it: a mention's path, else the URI's last part.
        name: String,
        mime: Option<String>,
        text: Option<String>,
        blob: Option<String>,
        size: Option<u64>,
    },
    /// A skill the user invoked.
    Skill {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ToolOutputView {
    Content {
        block: BlockView,
    },
    /// Changed files, `op path` a line, and the patch when there is one.
    Diff {
        files: Vec<String>,
        patch: Option<String>,
    },
    Terminal {
        id: String,
    },
    Session {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PlanItemView {
    pub content: String,
    pub status: String,
    pub priority: String,
}

/// A place a tool call worked on: a host path, and a line of it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LocationView {
    pub path: String,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum EntryView {
    Message {
        /// `user`, `agent` or `session`.
        role: String,
        /// For a message from another session: who sent it.
        from: Option<String>,
        blocks: Vec<BlockView>,
    },
    ToolCall {
        title: String,
        kind: String,
        status: String,
        input: Option<String>,
        locations: Vec<LocationView>,
        output: Vec<ToolOutputView>,
    },
    Plan {
        items: Vec<PlanItemView>,
        markdown: Option<String>,
    },
    /// A terminal the agent ran; tool calls refer to it by `id`.
    Terminal {
        id: String,
        command: Option<String>,
        cwd: Option<String>,
        output: String,
        truncated: bool,
        exit: Option<String>,
    },
    Compaction {
        status: String,
        summary: Vec<BlockView>,
        error: Option<String>,
    },
    Approval {
        title: String,
        summary: Option<String>,
    },
    /// How a question was settled.
    Decided {
        /// The option chosen, by the agent's label; `None` when no one
        /// chose: the agent withdrew the question or its turn ended.
        choice: Option<String>,
        /// The chosen option's kind, as for [`ApprovalOptionView`].
        kind: Option<String>,
        by_device: Option<String>,
    },
    Subagent {
        title: Option<String>,
        description: Option<String>,
        activity: Option<String>,
    },
    Notice {
        severity: String,
        title: String,
        description: Option<String>,
    },
    Attachment {
        blob: String,
        mime: String,
        size: u64,
    },
    /// A turn ended here; the app draws no row for it, but closes the turn.
    TurnEnd {
        /// The host's wall clock, in Unix milliseconds.
        at: u64,
        /// How long the turn ran; `None` when that is not known.
        elapsed_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TimelineEntry {
    /// Stable across updates: what the app keys rows by.
    pub key: String,
    pub entry: EntryView,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct QueuedPromptView {
    pub id: String,
    pub turn: u32,
    pub blocks: Vec<BlockView>,
}

/// What a setting is about, as the agent files it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ConfigCategoryView {
    Mode,
    Model,
    ModelConfig,
    Speed,
    ThoughtLevel,
    Other { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ConfigChoiceView {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    /// The agent's name for the group the choice is in, if it groups.
    pub group: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ConfigKindView {
    Select {
        current: String,
        choices: Vec<ConfigChoiceView>,
    },
    Switch {
        on: bool,
    },
}

/// One of the agent's settings: its mode, its model and the like.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ConfigView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub category: Option<ConfigCategoryView>,
    pub kind: ConfigKindView,
}

/// Why the agent would not reopen the session bound to this one.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UnopenedView {
    /// The agent's words.
    pub why: String,
    /// Gone for good: a new session goes on, resuming will not.
    pub gone: bool,
}

/// How a session ended for good.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ClosedView {
    /// Its work is `commit`, in branch (jj: bookmark) `into`.
    Landed { commit: String, into: String },
    /// Its worktree was thrown away; in jj, its change `kept` was kept.
    Discarded { kept: Option<String> },
}

/// An open session's change since the last one told.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SessionPatch {
    pub host: String,
    pub session: String,
    pub phase: PhaseView,
    pub title: Option<String>,
    /// `running`, `idle`, `requires_action` or `unknown`.
    pub activity: Option<String>,
    pub running_turn: Option<u32>,
    /// Why the last turn ended, if it did and the agent said.
    pub last_stop: Option<StopView>,
    /// Every key in order, when the order changed; otherwise `None`.
    pub order: Option<Vec<String>>,
    /// Entries new or changed.
    pub changed: Vec<TimelineEntry>,
    /// Every setting, when they changed; otherwise `None`.
    pub config: Option<Vec<ConfigView>>,
    pub approvals: Vec<ApprovalView>,
    pub queued: Vec<QueuedPromptView>,
    /// Why the agent last would not reopen its session, while that stands.
    pub unopened: Option<UnopenedView>,
    /// How it ended for good, if it did: it never runs again.
    pub closed: Option<ClosedView>,
}

fn block(content: &BlockContent) -> BlockView {
    match content {
        BlockContent::Text(text) => BlockView::Text { text: text.clone() },
        BlockContent::Thinking(text) => BlockView::Thinking { text: text.clone() },
        BlockContent::Image(image) => BlockView::Image {
            blob: hex(&image.blob.0),
            size: image.size,
            mime: image.mime.clone(),
            width: image.pixels.map(|(w, _)| w),
            height: image.pixels.map(|(_, h)| h),
        },
        BlockContent::Audio(audio) => BlockView::Audio {
            blob: hex(&audio.blob.0),
            size: audio.size,
            mime: audio.mime.clone(),
        },
        BlockContent::ResourceLink(link) => BlockView::Link {
            uri: link.uri.clone(),
            name: link.title.clone().unwrap_or_else(|| link.name.clone()),
        },
        BlockContent::Skill(name) => BlockView::Skill { name: name.clone() },
        BlockContent::Resource(resource) => {
            let (text, blob, size) = match &resource.body {
                ResourceBody::Text(text) => (Some(text.clone()), None, None),
                ResourceBody::Blob { hash, size } => (None, Some(hex(&hash.0)), Some(*size)),
            };
            BlockView::Resource {
                uri: resource.uri.clone(),
                name: resource.name.clone().unwrap_or_else(|| {
                    resource
                        .uri
                        .rsplit('/')
                        .next()
                        .unwrap_or(&resource.uri)
                        .to_owned()
                }),
                mime: resource.mime.clone(),
                text,
                blob,
                size,
            }
        }
    }
}

fn blocks(blocks: &[Block]) -> Vec<BlockView> {
    blocks.iter().map(|b| block(&b.content)).collect()
}

pub(crate) fn closed_view(closed: &Closed) -> ClosedView {
    match closed {
        Closed::Landed { commit, into } => ClosedView::Landed {
            commit: commit.clone(),
            into: into.clone(),
        },
        Closed::Discarded { kept } => ClosedView::Discarded { kept: kept.clone() },
    }
}

pub(crate) fn stop(stop: &StopReason) -> StopView {
    match stop {
        StopReason::EndTurn => StopView::EndTurn,
        StopReason::MaxTokens => StopView::MaxTokens,
        StopReason::MaxTurnRequests => StopView::MaxTurnRequests,
        StopReason::Refusal => StopView::Refusal,
        StopReason::Cancelled => StopView::Cancelled,
        StopReason::Error(why) => StopView::Error { why: why.clone() },
        StopReason::Other(reason) => StopView::Other {
            reason: reason.clone(),
        },
    }
}

fn debug_name(value: &impl std::fmt::Debug) -> String {
    let text = format!("{value:?}");
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn tool_status(status: &ToolStatus) -> String {
    match status {
        ToolStatus::Other(other) => other.clone(),
        known => debug_name(known),
    }
}

fn tool_kind(kind: &ToolKind) -> String {
    debug_name(kind)
}

fn plan_status(status: &PlanStatus) -> String {
    match status {
        PlanStatus::Other(other) => other.clone(),
        known => debug_name(known),
    }
}

fn file(op: &FileOp, path: &str) -> String {
    match op {
        FileOp::Add => format!("add {path}"),
        FileOp::Delete => format!("delete {path}"),
        FileOp::Modify => format!("modify {path}"),
        FileOp::Move { from } => format!("move {from} → {path}"),
        FileOp::Copy { from } => format!("copy {from} → {path}"),
    }
}

/// The key and view of a timeline item.
/// The options each question of the session offered, by request.
/// The options each approval asked about offered: a resolution shows the
/// one chosen by its label.
type Asked = BTreeMap<RequestId, Vec<ApprovalOption>>;

fn entry(item: &TimelineItem, asked: &Asked) -> TimelineEntry {
    match item {
        TimelineItem::Message(m) => TimelineEntry {
            key: entry_key(&item.key()),
            entry: EntryView::Message {
                role: match &m.role {
                    Role::User => "user",
                    Role::Agent => "agent",
                    Role::Session { .. } => "session",
                }
                .to_owned(),
                from: match &m.role {
                    Role::Session { from, .. } => from.clone(),
                    Role::User | Role::Agent => None,
                },
                blocks: blocks(&m.blocks),
            },
        },
        TimelineItem::Event(event) => TimelineEntry {
            key: entry_key(&item.key()),
            entry: event_entry(event, asked),
        },
    }
}

fn tool_call(t: &core_schema::event::ToolCallUpsert) -> EntryView {
    EntryView::ToolCall {
        title: t.title.clone(),
        kind: tool_kind(&t.kind),
        status: tool_status(&t.status),
        input: t.raw_input.clone(),
        locations: t
            .locations
            .iter()
            .map(|l| LocationView {
                path: l.path.clone(),
                line: l.line,
            })
            .collect(),
        output: t
            .content
            .iter()
            .map(|c| match c {
                ToolContent::Content(content) => ToolOutputView::Content {
                    block: block(content),
                },
                ToolContent::Diff(diff) => ToolOutputView::Diff {
                    files: diff.changes.iter().map(|f| file(&f.op, &f.path)).collect(),
                    patch: diff.patch.as_ref().map(|p| p.text.clone()),
                },
                ToolContent::Terminal(id) => ToolOutputView::Terminal { id: id.0.clone() },
                ToolContent::Session(id) => ToolOutputView::Session { id: id.0.clone() },
            })
            .collect(),
    }
}

fn event_entry(event: &Event, asked: &Asked) -> EntryView {
    match event {
        Event::ToolCallUpsert(t) => tool_call(t),
        Event::PlanUpsert(p) => match &p.body {
            PlanBody::Items(items) => EntryView::Plan {
                items: items
                    .iter()
                    .map(|i| PlanItemView {
                        content: i.content.clone(),
                        status: plan_status(&i.status),
                        priority: debug_name(&i.priority),
                    })
                    .collect(),
                markdown: None,
            },
            PlanBody::Markdown { text, .. } => EntryView::Plan {
                items: Vec::new(),
                markdown: Some(text.clone()),
            },
            PlanBody::Removed => EntryView::Plan {
                items: Vec::new(),
                markdown: None,
            },
        },
        Event::TerminalUpsert(t) => EntryView::Terminal {
            id: t.id.0.clone(),
            command: t.command.clone(),
            cwd: t.cwd.clone(),
            output: t.output.clone(),
            truncated: t.truncated,
            exit: t.exit.as_ref().map(|e| match (e.code, &e.signal) {
                (Some(code), _) => format!("exit {code}"),
                (None, Some(signal)) => format!("signal {signal}"),
                (None, None) => "exited".to_owned(),
            }),
        },
        Event::CompactionUpsert(c) => EntryView::Compaction {
            status: match &c.status {
                CompactionStatus::Other(other) => other.clone(),
                known => debug_name(known),
            },
            summary: blocks(&c.summary),
            error: c.error.clone(),
        },
        Event::ApprovalRequested(a) => EntryView::Approval {
            title: a.context.title.clone(),
            summary: a.context.summary.clone(),
        },
        Event::ApprovalResolved(r) => {
            let chosen = match &r.decision {
                core_schema::event::Decision::Selected(id) => Some(
                    asked
                        .get(&r.request_id)
                        .and_then(|options| options.iter().find(|o| &o.id == id))
                        .map_or_else(
                            || (id.clone(), None),
                            |o| (o.label.clone(), Some(option_kind(&o.kind))),
                        ),
                ),
                core_schema::event::Decision::Cancelled => None,
            };
            EntryView::Decided {
                kind: chosen.as_ref().and_then(|(_, kind)| kind.clone()),
                choice: chosen.map(|(label, _)| label),
                by_device: r.by_device.map(|d| d.to_string()),
            }
        }
        Event::SubagentUpdate(s) => EntryView::Subagent {
            title: s.title.clone(),
            description: s.description.clone(),
            activity: s.activity.as_ref().map(activity),
        },
        Event::Notice(n) => EntryView::Notice {
            severity: match &n.severity {
                Severity::Other(other) => other.clone(),
                known => debug_name(known),
            },
            title: n.title.clone(),
            description: n.description.clone(),
        },
        Event::BlobRef(b) => EntryView::Attachment {
            blob: hex(&b.hash.0),
            mime: b.mime.clone(),
            size: b.size,
        },
        Event::TurnEnded { at, elapsed_ms, .. } => EntryView::TurnEnd {
            at: at.0,
            elapsed_ms: *elapsed_ms,
        },
        // The reducer keeps these out of the timeline.
        Event::MessageUpsert(_)
        | Event::PromptQueued(_)
        | Event::PromptDropped(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. } => EntryView::Notice {
            severity: "info".to_owned(),
            title: debug_name(&event.key()),
            description: None,
        },
    }
}

fn activity(activity: &Activity) -> String {
    match activity {
        Activity::Running => "running".to_owned(),
        Activity::Idle { .. } => "idle".to_owned(),
        Activity::RequiresAction => "requires_action".to_owned(),
        Activity::Unknown => "unknown".to_owned(),
        Activity::Other(other) => other.clone(),
    }
}

/// What was last told of an open session, beyond its entries.
#[derive(Default)]
pub(crate) struct Told {
    asked: Asked,
    /// `None` until first told.
    config: Option<Vec<ConfigView>>,
}

fn config(state: &BTreeMap<StateKey, StateField>) -> Vec<ConfigView> {
    let Some(StateField::ConfigOptions(options)) = state.get(&StateKey::ConfigOptions) else {
        return Vec::new();
    };
    options
        .iter()
        .map(|o| ConfigView {
            id: o.id.clone(),
            name: o.name.clone(),
            description: o.description.clone(),
            category: o.category.as_ref().map(|c| match c {
                ConfigCategory::Mode => ConfigCategoryView::Mode,
                ConfigCategory::Model => ConfigCategoryView::Model,
                ConfigCategory::ModelConfig => ConfigCategoryView::ModelConfig,
                ConfigCategory::Speed => ConfigCategoryView::Speed,
                ConfigCategory::ThoughtLevel => ConfigCategoryView::ThoughtLevel,
                ConfigCategory::Other(name) => ConfigCategoryView::Other { name: name.clone() },
            }),
            kind: match &o.kind {
                ConfigKind::Select { current, groups } => ConfigKindView::Select {
                    current: current.clone(),
                    choices: groups
                        .iter()
                        .flat_map(|g| {
                            g.choices.iter().map(|c| ConfigChoiceView {
                                value: c.value.clone(),
                                name: c.name.clone(),
                                description: c.description.clone(),
                                group: g.name.clone(),
                            })
                        })
                        .collect(),
                },
                ConfigKind::Boolean(on) => ConfigKindView::Switch { on: *on },
            },
        })
        .collect()
}

/// The key an entry has in the app.
fn entry_key(key: &EventKey) -> String {
    match key {
        EventKey::Message(id) => format!("m:{}", id.0),
        key => format!("e:{}", hex(&core_schema::codec::encode(key))),
    }
}

/// The patch that brings the app from `told` to `open`: only the entries
/// that changed are converted.
pub(crate) fn patch(told: &mut Told, open: &OpenSession) -> SessionPatch {
    let view: &ViewChanges = &open.changes;
    if view.full {
        *told = Told::default();
    }
    for item in &view.items {
        if let TimelineItem::Event(Event::ApprovalRequested(r)) = item {
            told.asked.insert(r.request_id, r.context.options.clone());
        }
    }
    let changed = view.items.iter().map(|i| entry(i, &told.asked)).collect();
    let order = view
        .order
        .as_ref()
        .map(|keys| keys.iter().map(entry_key).collect());
    let settings = config(&view.state);
    let reconfigured = told.config.as_ref() != Some(&settings);
    if reconfigured {
        told.config = Some(settings.clone());
    }
    let (running_turn, last_stop) = match &view.turn {
        TurnStatus::Running(turn) => (Some(turn.0), None),
        TurnStatus::Idle { last } => (
            None,
            last.as_ref()
                .and_then(|(_, reason)| reason.as_ref())
                .map(stop),
        ),
    };
    SessionPatch {
        host: open.host.to_string(),
        session: hex(&open.session.0),
        phase: match &open.phase {
            Phase::Loading => PhaseView::Loading,
            Phase::Syncing => PhaseView::Syncing,
            Phase::Live => PhaseView::Live,
            Phase::Settled => PhaseView::Settled,
            Phase::Offline => PhaseView::Offline,
            Phase::Gone => PhaseView::Gone,
            Phase::Failed(why) => PhaseView::Failed { why: why.clone() },
        },
        title: core_schema::event::Titles::of(&view.state)
            .shown()
            .map(str::to_owned),
        activity: match view.state.get(&StateKey::Activity) {
            Some(StateField::Activity(a)) => Some(activity(a)),
            _ => None,
        },
        running_turn,
        last_stop,
        order,
        changed,
        config: reconfigured.then_some(settings),
        approvals: view
            .pending_approvals
            .iter()
            .map(|a| {
                approval(&PendingApproval {
                    host: open.host,
                    session: open.session,
                    request_id: a.request_id,
                    fence_epoch: a.fence_epoch,
                    context: a.context.clone(),
                })
            })
            .collect(),
        queued: view
            .queued_prompts
            .iter()
            .map(|p| QueuedPromptView {
                id: hex(&p.id.0),
                turn: p.turn_target.0,
                blocks: blocks(&p.content),
            })
            .collect(),
        unopened: match view.state.get(&StateKey::Unopened) {
            Some(StateField::Unopened(Some(u))) => Some(UnopenedView {
                why: u.why.clone(),
                gone: u.gone,
            }),
            _ => None,
        },
        closed: match view.state.get(&StateKey::Closed) {
            Some(StateField::Closed(closed)) => Some(closed_view(closed)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use core_reducer::Session;
    use core_schema::event::{MessageUpsert, Persisted};
    use core_schema::ids::{DeviceId, MessageId, Seq, SessionId};

    use super::*;

    fn message(seq: u64, id: &str, text: &str) -> Persisted {
        Persisted {
            created_seq: Seq(u64::from(id.as_bytes()[0])),
            updated_seq: Seq(seq),
            event: Event::MessageUpsert(MessageUpsert {
                id: MessageId(id.to_owned()),
                role: Role::Agent,
                blocks: vec![Block {
                    id: core_schema::ids::BlockId(0),
                    content: BlockContent::Text(text.to_owned()),
                }],
            }),
        }
    }

    /// An open session as the engine follows it and the app is told it.
    #[derive(Default)]
    struct App {
        reducer: Session,
        rev: u64,
        told: Told,
    }

    impl App {
        /// The patch the app is told once `events` came.
        fn told(&mut self, events: &[Persisted]) -> SessionPatch {
            for e in events {
                self.reducer = std::mem::take(&mut self.reducer).reduce(e.clone());
            }
            let changes = self.reducer.changes_since(self.rev);
            self.rev = changes.rev;
            let open = OpenSession {
                host: DeviceId::new("desk").unwrap(),
                session: SessionId([1; 16]),
                changes,
                phase: Phase::Live,
            };
            patch(&mut self.told, &open)
        }
    }

    #[test]
    fn a_patch_carries_only_what_changed() {
        let mut app = App::default();
        let a = message(1, "a", "one");
        let first = app.told(std::slice::from_ref(&a));
        assert_eq!(first.order.as_deref(), Some(&["m:a".to_owned()][..]));
        assert_eq!(first.changed.len(), 1);

        // The same again: nothing changed, the order kept.
        let same = app.told(std::slice::from_ref(&a));
        assert_eq!((same.order, same.changed), (None, Vec::new()));

        // One message grows, another arrives: both, and the new order.
        let grown = message(2, "a", "one two");
        let b = message(3, "b", "three");
        let next = app.told(&[grown, b]);
        assert_eq!(
            next.order.as_deref(),
            Some(&["m:a".to_owned(), "m:b".to_owned()][..])
        );
        assert_eq!(
            next.changed
                .iter()
                .map(|e| e.key.as_str())
                .collect::<Vec<_>>(),
            ["m:a", "m:b"]
        );
    }

    fn mode(seq: u64, current: &str) -> Persisted {
        use core_schema::event::{ConfigChoice, ConfigGroup, ConfigOption};
        Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event: Event::StateUpdate(StateField::ConfigOptions(vec![ConfigOption {
                id: "mode".to_owned(),
                name: "Mode".to_owned(),
                description: None,
                category: Some(ConfigCategory::Mode),
                kind: ConfigKind::Select {
                    current: current.to_owned(),
                    groups: vec![ConfigGroup {
                        id: None,
                        name: None,
                        choices: ["auto", "default"]
                            .map(|v| ConfigChoice {
                                value: v.to_owned(),
                                name: v.to_owned(),
                                description: None,
                            })
                            .to_vec(),
                    }],
                },
            }])),
        }
    }

    #[test]
    fn settings_are_told_once_and_again_when_they_change() {
        let mut app = App::default();
        // A session without settings still says so once.
        assert_eq!(app.told(&[]).config, Some(Vec::new()));
        let first = app.told(&[mode(1, "auto")]);
        let Some([setting]) = first.config.as_deref() else {
            panic!("one setting: {:?}", first.config);
        };
        assert_eq!(setting.category, Some(ConfigCategoryView::Mode));
        assert!(matches!(
            &setting.kind,
            ConfigKindView::Select { current, choices } if current == "auto" && choices.len() == 2
        ));
        assert_eq!(app.told(&[mode(1, "auto")]).config, None);
        let changed = app.told(&[mode(2, "default")]).config;
        assert!(matches!(
            changed.as_deref(),
            Some([ConfigView { kind: ConfigKindView::Select { current, .. }, .. }]) if current == "default"
        ));
    }

    #[test]
    fn a_decision_names_the_option_chosen() {
        use core_schema::event::{ApprovalContext, ApprovalRequested, ApprovalResolved, Decision};
        use core_schema::ids::{FenceEpoch, RequestId, UnixMillis};
        let request = RequestId([7; 16]);
        let at = |seq, event| Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event,
        };
        let asked = at(
            1,
            Event::ApprovalRequested(ApprovalRequested {
                request_id: request,
                fence_epoch: FenceEpoch(0),
                context: ApprovalContext {
                    tool_call: None,
                    command: None,
                    title: "Write hello.txt".to_owned(),
                    summary: None,
                    options: vec![ApprovalOption {
                        id: "allow-once".to_owned(),
                        label: "Yes".to_owned(),
                        kind: ApprovalKind::AllowOnce,
                    }],
                    expires_at: UnixMillis(0),
                },
            }),
        );
        let decided = |decision| {
            at(
                2,
                Event::ApprovalResolved(ApprovalResolved {
                    request_id: request,
                    fence_epoch: FenceEpoch(0),
                    by_device: None,
                    decision,
                }),
            )
        };
        let decision = |patch: SessionPatch| {
            patch
                .changed
                .into_iter()
                .find(|e| matches!(e.entry, EntryView::Decided { .. }))
                .map(|e| e.entry)
        };
        let yes = Some(EntryView::Decided {
            choice: Some("Yes".to_owned()),
            kind: Some("allow_once".to_owned()),
            by_device: None,
        });
        let allow = || decided(Decision::Selected("allow-once".to_owned()));
        // Told together.
        assert_eq!(
            decision(App::default().told(&[asked.clone(), allow()])),
            yes
        );
        // Told one after the other: the request's options are remembered.
        let mut app = App::default();
        app.told(std::slice::from_ref(&asked));
        assert_eq!(decision(app.told(&[allow()])), yes);
        // The decision came first: shown again with its label once the
        // request comes.
        let mut app = App::default();
        app.told(&[allow()]);
        assert_eq!(decision(app.told(std::slice::from_ref(&asked))), yes);
        assert_eq!(
            decision(App::default().told(&[asked, decided(Decision::Cancelled)])),
            Some(EntryView::Decided {
                choice: None,
                kind: None,
                by_device: None,
            })
        );
    }
}
