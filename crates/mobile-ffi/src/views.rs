//! What the app is shown (design §9): immutable records built from the
//! engine's state. IDs cross as text: device IDs as they are, session,
//! request and blob IDs in hex. An open session is told as a diff: the
//! timeline entries that changed, and its order only when it changed.

use std::collections::BTreeMap;

use core_reducer::{SessionView, TimelineItem, TurnStatus};
use core_schema::collab::{Liveness, WorkspaceMode};
use core_schema::control::{HostSession, PathKind, PendingApproval};
use core_schema::event::{
    Activity, ApprovalKind, Block, BlockContent, CompactionStatus, Event, FileOp, PlanBody,
    PlanStatus, ResourceBody, Role, Severity, StateField, StateKey, StopReason, ToolContent,
    ToolKind, ToolStatus,
};
use core_schema::hex::hex;
use core_schema::term::TermEntry;

use crate::engine::{self, DialFailure, OpenSession, Phase};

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
    pub push: PushView,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PushView {
    Unknown,
    Registered,
    Refused { reason: String },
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
        push: match &state.push {
            None => PushView::Unknown,
            Some(Ok(())) => PushView::Registered,
            Some(Err(reason)) => PushView::Refused {
                reason: reason.clone(),
            },
        },
    }
}

pub(crate) fn unreached(u: &engine::Unreached) -> UnreachedView {
    UnreachedView {
        address: u.address.clone(),
        problem: u.problem.as_ref().map(|p| match p {
            DialFailure::VersionMismatch { peer_build } => {
                format!("the host runs build {peer_build}, which speaks another protocol")
            }
            DialFailure::Failed(why) => why.clone(),
        }),
        version_mismatch: matches!(u.problem, Some(DialFailure::VersionMismatch { .. })),
    }
}

// ---------------------------------------------------------------- inbox

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LivenessView {
    Live,
    Unresponsive,
    Dead,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SessionRow {
    pub host: String,
    pub id: String,
    pub title: String,
    pub agent: String,
    pub workspace: String,
    /// `direct`, `worktree` or `snapshot`.
    pub workspace_mode: String,
    /// `host/session` of the session that spawned it.
    pub parent: Option<String>,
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
            WorkspaceMode::Direct => "direct",
            WorkspaceMode::Worktree => "worktree",
            WorkspaceMode::Snapshot => "snapshot",
        }
        .to_owned(),
        parent: s
            .parent
            .map(|p| format!("{}/{}", p.host, hex(&p.session.0))),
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
    }
}

// ---------------------------------------------------------------- sessions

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
        locations: Vec<String>,
        output: Vec<ToolOutputView>,
    },
    Plan {
        items: Vec<PlanItemView>,
        markdown: Option<String>,
    },
    Terminal {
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
    Decided {
        decision: String,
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
    pub last_stop: Option<String>,
    /// Every key in order, when the order changed; otherwise `None`.
    pub order: Option<Vec<String>>,
    /// Entries new or changed.
    pub changed: Vec<TimelineEntry>,
    pub approvals: Vec<ApprovalView>,
    pub queued: Vec<QueuedPromptView>,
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

fn stop(stop: &StopReason) -> String {
    match stop {
        StopReason::EndTurn => "end_turn".to_owned(),
        StopReason::MaxTokens => "max_tokens".to_owned(),
        StopReason::MaxTurnRequests => "max_turn_requests".to_owned(),
        StopReason::Refusal => "refusal".to_owned(),
        StopReason::Cancelled => "cancelled".to_owned(),
        StopReason::Error(why) => why
            .as_ref()
            .map_or_else(|| "error".to_owned(), |w| format!("error: {w}")),
        StopReason::Other(other) => other.clone(),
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
fn entry(item: &TimelineItem) -> TimelineEntry {
    match item {
        TimelineItem::Message(m) => TimelineEntry {
            key: format!("m:{}", m.id.0),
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
            key: format!("e:{}", hex(&core_schema::codec::encode(&event.key()))),
            entry: event_entry(event),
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
            .map(|l| {
                l.line
                    .map_or_else(|| l.path.clone(), |n| format!("{}:{n}", l.path))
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

fn event_entry(event: &Event) -> EntryView {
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
        Event::ApprovalResolved(r) => EntryView::Decided {
            decision: match &r.decision {
                core_schema::event::Decision::Selected(option) => option.clone(),
                core_schema::event::Decision::Cancelled => "cancelled".to_owned(),
            },
            by_device: r.by_device.map(|d| d.to_string()),
        },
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
        // The reducer keeps these out of the timeline.
        Event::MessageUpsert(_)
        | Event::PromptQueued(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. }
        | Event::TurnEnded { .. } => EntryView::Notice {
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

/// What was last told of an open session.
#[derive(Default)]
pub(crate) struct Told {
    order: Vec<String>,
    entries: BTreeMap<String, TimelineEntry>,
}

/// The patch that brings the app from `told` to `open`, remembering it.
pub(crate) fn patch(told: &mut Told, open: &OpenSession) -> SessionPatch {
    let view: &SessionView = &open.view;
    let entries: Vec<TimelineEntry> = view.timeline.iter().map(entry).collect();
    let order: Vec<String> = entries.iter().map(|e| e.key.clone()).collect();
    let mut changed = Vec::new();
    let mut now = BTreeMap::new();
    for e in entries {
        if told.entries.get(&e.key) != Some(&e) {
            changed.push(e.clone());
        }
        now.insert(e.key.clone(), e);
    }
    let reordered = order != told.order;
    told.entries = now;
    if reordered {
        told.order.clone_from(&order);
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
        title: match view.state.get(&StateKey::Title) {
            Some(StateField::Title(title)) => Some(title.clone()),
            _ => None,
        },
        activity: match view.state.get(&StateKey::Activity) {
            Some(StateField::Activity(a)) => Some(activity(a)),
            _ => None,
        },
        running_turn,
        last_stop,
        order: reordered.then_some(order),
        changed,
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

    fn open(events: &[Persisted]) -> OpenSession {
        let mut reducer = Session::default();
        for e in events {
            reducer = reducer.reduce(e.clone());
        }
        OpenSession {
            host: DeviceId::new("desk").unwrap(),
            session: SessionId([1; 16]),
            view: reducer.view(),
            phase: Phase::Live,
        }
    }

    #[test]
    fn a_patch_carries_only_what_changed() {
        let mut told = Told::default();
        let a = message(1, "a", "one");
        let first = patch(&mut told, &open(std::slice::from_ref(&a)));
        assert_eq!(first.order.as_deref(), Some(&["m:a".to_owned()][..]));
        assert_eq!(first.changed.len(), 1);

        // Nothing new: nothing changed, the order kept.
        let same = patch(&mut told, &open(std::slice::from_ref(&a)));
        assert_eq!((same.order, same.changed), (None, Vec::new()));

        // One message grows, another arrives: both, and the new order.
        let grown = message(2, "a", "one two");
        let b = message(3, "b", "three");
        let next = patch(&mut told, &open(&[grown, b]));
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
}
