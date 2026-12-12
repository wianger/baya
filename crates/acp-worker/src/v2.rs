//! ACP v2 → `CanonicalEvent`: one to one, no change of meaning (design §6).
//!
//! Updates for a child session (a subagent's) land in the same session,
//! under IDs prefixed with the child's, and its foreground state is the
//! subagent's activity, never the session's.

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v2::schema as v2;
use core_schema::event::{
    Activity, ApprovalKind, BlockContent, CommandKind, CommandSubject, CompactionStatus,
    ConfigCategory, ConfigChoice, ConfigGroup, ConfigKind, ConfigOption, ContextUsage, Cost, Diff,
    FileChange, FileOp, FileType, Patch, PatchFormat, PlanBody, PlanEntry, PlanPriority,
    PlanStatus, ResourceLink, Role, Severity, SlashCommand, StateField, StopReason, TerminalExit,
    ToolContent, ToolKind, ToolLocation, ToolStatus, Usage,
};
use core_schema::ids::{AgentTermId, CompactionId, MessageId, PlanId, SubagentId, ToolCallId};
use serde::Serialize;

use crate::content::{self, Blobs, Unmapped, Wire};
use crate::patch::{
    AgentApproval, ApprovalChoice, ApprovalPatch, Canonical, CompactionPatch, MessageKind as Kind,
    SubagentPatch, TerminalPatch, ToolCallPatch,
};

/// Maps one session's v2 traffic.
#[derive(Debug)]
pub struct Mapper {
    session: v2::SessionId,
}

/// `Some(None)` for an explicit null.
#[expect(
    clippy::option_option,
    reason = "unchanged, cleared or set: ACP's MaybeUndefined"
)]
fn mu<T>(value: MaybeUndefined<T>) -> Option<Option<T>> {
    match value {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some(None),
        MaybeUndefined::Value(v) => Some(Some(v)),
    }
}

fn raw(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| format!("<unencodable: {e}>"))
}

/// Collects what one update maps to.
struct Out<'a> {
    events: Vec<Canonical>,
    blobs: &'a mut Blobs,
    /// The child session the update is for, if it is not the session's own.
    child: Option<String>,
}

impl Out<'_> {
    fn gap(&mut self, raw: String) {
        self.events.push(Canonical::Gap { raw });
    }

    fn id(&self, id: &str) -> String {
        match &self.child {
            Some(child) => format!("{child}/{id}"),
            None => id.to_owned(),
        }
    }

    /// Each kind of message has IDs of its own: `kind` keeps a user's
    /// message and an answer that share a number apart.
    fn message_id(&self, kind: Kind, id: &v2::MessageId) -> MessageId {
        MessageId(self.id(&kind.id(&id.0)))
    }

    fn tool_id(&self, id: &v2::ToolCallId) -> ToolCallId {
        ToolCallId(self.id(&id.0))
    }

    fn content(&mut self, block: &v2::ContentBlock) -> Option<BlockContent> {
        let wire = match block {
            v2::ContentBlock::Text(t) => Wire::Text(&t.text),
            v2::ContentBlock::Image(i) => Wire::Image {
                data: &i.data,
                mime: &i.mime_type.0,
                uri: i.uri.as_deref(),
            },
            v2::ContentBlock::Audio(a) => Wire::Audio {
                data: &a.data,
                mime: &a.mime_type.0,
            },
            v2::ContentBlock::ResourceLink(l) => Wire::ResourceLink(ResourceLink {
                uri: l.uri.clone(),
                name: l.name.clone(),
                title: l.title.clone(),
                description: l.description.clone(),
                mime: l.mime_type.as_ref().map(ToString::to_string),
                size: l.size,
            }),
            v2::ContentBlock::Resource(r) => match &r.resource {
                v2::EmbeddedResourceResource::TextResourceContents(t) => Wire::TextResource {
                    uri: &t.uri,
                    mime: t.mime_type.as_ref().map(|m| &*m.0),
                    text: &t.text,
                },
                v2::EmbeddedResourceResource::BlobResourceContents(b) => Wire::BlobResource {
                    uri: &b.uri,
                    mime: b.mime_type.as_ref().map(|m| &*m.0),
                    blob: &b.blob,
                },
                _ => {
                    self.gap(raw(&block));
                    return None;
                }
            },
            v2::ContentBlock::Skill(s) => Wire::Skill(&s.name),
            _ => {
                self.gap(raw(&block));
                return None;
            }
        };
        match content::content(wire, self.blobs) {
            Ok(content) => Some(content),
            Err(Unmapped(why)) => {
                self.events.push(Canonical::Gap {
                    raw: format!("{why}: {}", raw(&block)),
                });
                None
            }
        }
    }

    fn contents(&mut self, blocks: Vec<v2::ContentBlock>) -> Vec<BlockContent> {
        blocks
            .into_iter()
            .filter_map(|b| self.content(&b))
            .collect()
    }

    fn tool_content(&mut self, content: v2::ToolCallContent) -> Option<ToolContent> {
        match content {
            v2::ToolCallContent::Content(c) => self.content(&c.content).map(ToolContent::Content),
            v2::ToolCallContent::Diff(d) => {
                let mut changes = Vec::with_capacity(d.changes.len());
                for change in &d.changes {
                    let (op, path) = match &change.operation {
                        v2::DiffChangeOperation::Add(c) => (FileOp::Add, path(&c.path)),
                        v2::DiffChangeOperation::Delete(c) => (FileOp::Delete, path(&c.path)),
                        v2::DiffChangeOperation::Modify(c) => (FileOp::Modify, path(&c.path)),
                        v2::DiffChangeOperation::Move(c) => (
                            FileOp::Move {
                                from: path(&c.old_path),
                            },
                            path(&c.path),
                        ),
                        v2::DiffChangeOperation::Copy(c) => (
                            FileOp::Copy {
                                from: path(&c.old_path),
                            },
                            path(&c.path),
                        ),
                        _ => {
                            self.gap(raw(change));
                            continue;
                        }
                    };
                    changes.push(FileChange {
                        op,
                        path,
                        file_type: change.file_type.as_ref().map(|t| match t {
                            v2::DiffFileType::Text => FileType::Text,
                            v2::DiffFileType::Binary => FileType::Binary,
                            v2::DiffFileType::Directory => FileType::Directory,
                            v2::DiffFileType::Symlink => FileType::Symlink,
                            other => FileType::Other(open_name(other)),
                        }),
                        mime: change.mime_type.as_ref().map(ToString::to_string),
                    });
                }
                Some(ToolContent::Diff(Diff {
                    changes,
                    patch: d.patch.map(|p| Patch {
                        format: match p.format {
                            v2::DiffPatchFormat::GitPatch => PatchFormat::Git,
                            other => PatchFormat::Other(open_name(&other)),
                        },
                        text: p.text,
                    }),
                }))
            }
            v2::ToolCallContent::Terminal(t) => Some(ToolContent::Terminal(AgentTermId(
                self.id(&t.terminal_id.0),
            ))),
            v2::ToolCallContent::Session(s) => {
                Some(ToolContent::Session(SubagentId(s.session_id.0.to_string())))
            }
            other => {
                self.gap(raw(&other));
                None
            }
        }
    }

    fn tool_patch(&mut self, update: v2::ToolCallUpdate) -> ToolCallPatch {
        let mut patch = ToolCallPatch::new(self.tool_id(&update.tool_call_id));
        patch.name = mu(update.name);
        patch.title = mu(update.title).map(Option::unwrap_or_default);
        patch.kind = mu(update.kind).map(|k| k.map_or(ToolKind::Other, tool_kind));
        patch.status = mu(update.status).map(|s| s.map_or(ToolStatus::Pending, tool_status));
        patch.locations = mu(update.locations).map(|l| {
            l.unwrap_or_default()
                .into_iter()
                .map(|l| ToolLocation {
                    path: path(&l.path),
                    line: l.line.map(std::num::NonZeroU32::get),
                })
                .collect()
        });
        patch.content = mu(update.content).map(|c| {
            c.unwrap_or_default()
                .into_iter()
                .filter_map(|c| self.tool_content(c))
                .collect()
        });
        patch.raw_input = mu(update.raw_input).map(|v| v.map(|v| raw(&v)));
        patch.raw_output = mu(update.raw_output).map(|v| v.map(|v| raw(&v)));
        patch
    }
}

/// The wire name of an open kind's unknown value.
fn open_name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(e) => format!("<unencodable: {e}>"),
    }
}

fn path(p: &impl AsRef<std::path::Path>) -> String {
    p.as_ref().to_string_lossy().into_owned()
}

fn thought(content: BlockContent) -> BlockContent {
    match content {
        BlockContent::Text(text) => BlockContent::Thinking(text),
        other => other,
    }
}

#[must_use]
pub fn tool_kind(kind: v2::ToolKind) -> ToolKind {
    match kind {
        v2::ToolKind::Read => ToolKind::Read,
        v2::ToolKind::Edit => ToolKind::Edit,
        v2::ToolKind::Delete => ToolKind::Delete,
        v2::ToolKind::Move => ToolKind::Move,
        v2::ToolKind::Search => ToolKind::Search,
        v2::ToolKind::Execute => ToolKind::Execute,
        v2::ToolKind::Think => ToolKind::Think,
        v2::ToolKind::Fetch => ToolKind::Fetch,
        v2::ToolKind::SwitchMode => ToolKind::SwitchMode,
        v2::ToolKind::Other => ToolKind::Other,
        v2::ToolKind::Unknown(name) => ToolKind::Unknown(name),
        other => ToolKind::Unknown(open_name(&other)),
    }
}

#[must_use]
pub fn tool_status(status: v2::ToolCallStatus) -> ToolStatus {
    match status {
        v2::ToolCallStatus::Pending => ToolStatus::Pending,
        v2::ToolCallStatus::InProgress => ToolStatus::InProgress,
        v2::ToolCallStatus::Paused => ToolStatus::Paused,
        v2::ToolCallStatus::Completed => ToolStatus::Completed,
        v2::ToolCallStatus::Failed => ToolStatus::Failed,
        v2::ToolCallStatus::Cancelled => ToolStatus::Cancelled,
        v2::ToolCallStatus::Other(name) => ToolStatus::Other(name),
        other => ToolStatus::Other(open_name(&other)),
    }
}

#[must_use]
pub fn stop_reason(stop: v2::StopReason) -> StopReason {
    match stop {
        v2::StopReason::EndTurn => StopReason::EndTurn,
        v2::StopReason::MaxTokens => StopReason::MaxTokens,
        v2::StopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
        v2::StopReason::Refusal => StopReason::Refusal,
        v2::StopReason::Cancelled => StopReason::Cancelled,
        v2::StopReason::Error(e) => StopReason::Error(e.error.map(|e| e.message.clone())),
        other => StopReason::Other(open_name(&other)),
    }
}

fn activity(state: v2::StateUpdate) -> (Activity, Option<Usage>) {
    match state {
        v2::StateUpdate::Running(_) => (Activity::Running, None),
        v2::StateUpdate::Idle(idle) => (
            Activity::Idle {
                stop: idle.stop_reason.map(stop_reason),
            },
            idle.usage.map(|u| Usage {
                total_tokens: u.total_tokens,
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                thought_tokens: u.thought_tokens,
                cache_read_tokens: u.cached_read_tokens,
                cache_write_tokens: u.cached_write_tokens,
            }),
        ),
        v2::StateUpdate::RequiresAction(_) => (Activity::RequiresAction, None),
        v2::StateUpdate::Unknown(_) => (Activity::Unknown, None),
        other => (Activity::Other(open_name(&other)), None),
    }
}

#[must_use]
pub fn config_options(options: Vec<v2::SessionConfigOption>) -> (Vec<ConfigOption>, Vec<String>) {
    let mut out = Vec::with_capacity(options.len());
    let mut gaps = Vec::new();
    for option in options {
        let kind = match &option.kind {
            v2::SessionConfigKind::Select(select) => ConfigKind::Select {
                current: select.current_value.0.to_string(),
                groups: match &select.options {
                    v2::SessionConfigSelectOptions::Ungrouped(choices) => vec![ConfigGroup {
                        id: None,
                        name: None,
                        choices: choices.iter().map(choice).collect(),
                    }],
                    v2::SessionConfigSelectOptions::Grouped(groups) => groups
                        .iter()
                        .map(|g| ConfigGroup {
                            id: Some(g.group_id.0.to_string()),
                            name: Some(g.name.clone()),
                            choices: g.options.iter().map(choice).collect(),
                        })
                        .collect(),
                    _ => {
                        gaps.push(raw(&option));
                        continue;
                    }
                },
            },
            v2::SessionConfigKind::Boolean(b) => ConfigKind::Boolean(b.current_value),
            _ => {
                gaps.push(raw(&option));
                continue;
            }
        };
        out.push(ConfigOption {
            id: option.config_id.0.to_string(),
            name: option.name,
            description: option.description,
            category: option.category.map(|c| match c {
                v2::SessionConfigOptionCategory::Mode => ConfigCategory::Mode,
                v2::SessionConfigOptionCategory::Model => ConfigCategory::Model,
                v2::SessionConfigOptionCategory::ModelConfig => ConfigCategory::ModelConfig,
                v2::SessionConfigOptionCategory::Speed => ConfigCategory::Speed,
                v2::SessionConfigOptionCategory::ThoughtLevel => ConfigCategory::ThoughtLevel,
                v2::SessionConfigOptionCategory::Other(name) => ConfigCategory::Other(name),
                other => ConfigCategory::Other(open_name(&other)),
            }),
            kind,
        });
    }
    (out, gaps)
}

fn choice(c: &v2::SessionConfigSelectOption) -> ConfigChoice {
    ConfigChoice {
        value: c.value.0.to_string(),
        name: c.name.clone(),
        description: c.description.clone(),
    }
}

#[must_use]
pub fn commands(commands: Vec<v2::AvailableCommand>) -> (Vec<SlashCommand>, Vec<String>) {
    let mut out = Vec::with_capacity(commands.len());
    let mut gaps = Vec::new();
    for command in commands {
        match command {
            v2::AvailableCommand::Command(c) => out.push(SlashCommand {
                name: c.name,
                description: c.description,
                kind: CommandKind::Command {
                    input_hint: match c.input {
                        Some(v2::AvailableCommandInput::Text(t)) => Some(t.hint),
                        None => None,
                        Some(other) => {
                            gaps.push(raw(&other));
                            None
                        }
                    },
                },
            }),
            v2::AvailableCommand::Skill(s) => out.push(SlashCommand {
                name: s.name,
                description: s.description,
                kind: CommandKind::Skill {
                    path: s.path.as_ref().map(path),
                },
            }),
            other => gaps.push(raw(&other)),
        }
    }
    (out, gaps)
}

fn severity(severity: v2::NoticeSeverity) -> Severity {
    match severity {
        v2::NoticeSeverity::Info => Severity::Info,
        v2::NoticeSeverity::Warning => Severity::Warning,
        v2::NoticeSeverity::Error => Severity::Error,
        v2::NoticeSeverity::Other(name) => Severity::Other(name),
        other => Severity::Other(open_name(&other)),
    }
}

fn plan_entries(entries: Vec<v2::PlanEntry>) -> Vec<PlanEntry> {
    entries
        .into_iter()
        .map(|e| PlanEntry {
            content: e.content,
            priority: match e.priority {
                v2::PlanEntryPriority::High => PlanPriority::High,
                v2::PlanEntryPriority::Medium => PlanPriority::Medium,
                v2::PlanEntryPriority::Low => PlanPriority::Low,
                v2::PlanEntryPriority::Other(name) => PlanPriority::Other(name),
                other => PlanPriority::Other(open_name(&other)),
            },
            status: match e.status {
                v2::PlanEntryStatus::Pending => PlanStatus::Pending,
                v2::PlanEntryStatus::InProgress => PlanStatus::InProgress,
                v2::PlanEntryStatus::Completed => PlanStatus::Completed,
                v2::PlanEntryStatus::Cancelled => PlanStatus::Cancelled,
                v2::PlanEntryStatus::Other(name) => PlanStatus::Other(name),
                other => PlanStatus::Other(open_name(&other)),
            },
        })
        .collect()
}

#[must_use]
pub fn approval_kind(kind: &v2::PermissionOptionKind) -> ApprovalKind {
    match kind {
        v2::PermissionOptionKind::AllowOnce => ApprovalKind::AllowOnce,
        v2::PermissionOptionKind::AllowAlways => ApprovalKind::AllowAlways,
        v2::PermissionOptionKind::RejectOnce => ApprovalKind::RejectOnce,
        v2::PermissionOptionKind::RejectAlways => ApprovalKind::RejectAlways,
        other => ApprovalKind::Other(open_name(other)),
    }
}

impl Mapper {
    #[must_use]
    pub fn new(session: v2::SessionId) -> Self {
        Self { session }
    }

    fn out<'a>(&self, session: &v2::SessionId, blobs: &'a mut Blobs) -> Out<'a> {
        Out {
            events: Vec::new(),
            blobs,
            child: (*session != self.session).then(|| session.0.to_string()),
        }
    }

    /// What the session's set-up response reported.
    #[must_use]
    pub fn setup(
        &self,
        options: Vec<v2::SessionConfigOption>,
        available: Vec<v2::AvailableCommand>,
    ) -> Vec<Canonical> {
        let (options, mut gaps) = config_options(options);
        let (available, more) = commands(available);
        gaps.extend(more);
        let mut out = vec![
            Canonical::State(StateField::ConfigOptions(options)),
            Canonical::State(StateField::Commands(available)),
        ];
        out.extend(gaps.into_iter().map(|raw| Canonical::Gap { raw }));
        out
    }

    #[expect(clippy::too_many_lines, reason = "one arm per update kind")]
    pub fn update(
        &self,
        notification: v2::UpdateSessionNotification,
        blobs: &mut Blobs,
    ) -> Vec<Canonical> {
        let mut out = self.out(&notification.session_id, blobs);
        let child = out.child.clone();
        let update = notification.update;
        match update {
            v2::SessionUpdate::UserMessageChunk(c) => {
                message_chunk(&mut out, Kind::User, &c.message_id, Role::User, &c.content);
            }
            v2::SessionUpdate::AgentMessageChunk(c) => {
                message_chunk(
                    &mut out,
                    Kind::Agent,
                    &c.message_id,
                    Role::Agent,
                    &c.content,
                );
            }
            v2::SessionUpdate::AgentThoughtChunk(c) => {
                message_chunk(
                    &mut out,
                    Kind::Thought,
                    &c.message_id,
                    Role::Agent,
                    &c.content,
                );
            }
            v2::SessionUpdate::UserMessage(m) => {
                message(&mut out, Kind::User, &m.message_id, Role::User, m.content);
            }
            v2::SessionUpdate::AgentMessage(m) => {
                message(&mut out, Kind::Agent, &m.message_id, Role::Agent, m.content);
            }
            v2::SessionUpdate::AgentThought(m) => {
                message(
                    &mut out,
                    Kind::Thought,
                    &m.message_id,
                    Role::Agent,
                    m.content,
                );
            }
            v2::SessionUpdate::SessionMessage(m) => {
                let role = Role::Session {
                    from: mu(m.sender_session_id).flatten().map(|s| s.0.to_string()),
                    to: mu(m.recipient_session_id)
                        .flatten()
                        .map(|s| s.0.to_string()),
                };
                message(&mut out, Kind::Session, &m.message_id, role, m.content);
            }
            v2::SessionUpdate::SessionMessageChunk(c) => {
                let role = Role::Session {
                    from: None,
                    to: None,
                };
                message_chunk(&mut out, Kind::Session, &c.message_id, role, &c.content);
            }
            v2::SessionUpdate::StateUpdate(state) => {
                let (activity, usage) = activity(state);
                if let Some(child) = child {
                    out.events.push(Canonical::Subagent(SubagentPatch {
                        id: SubagentId(child),
                        title: None,
                        description: None,
                        activity: Some(Some(activity)),
                        cwd: None,
                    }));
                } else {
                    out.events.push(Canonical::Activity(activity));
                    if let Some(usage) = usage {
                        out.events.push(Canonical::State(StateField::Usage(usage)));
                    }
                }
            }
            v2::SessionUpdate::ToolCallContentChunk(c) => {
                let id = out.tool_id(&c.tool_call_id);
                if let Some(content) = out.tool_content(c.content) {
                    out.events.push(Canonical::ToolContentChunk { id, content });
                }
            }
            v2::SessionUpdate::ToolCallUpdate(update) => {
                let patch = out.tool_patch(update);
                out.events.push(Canonical::ToolCall(patch));
            }
            v2::SessionUpdate::TerminalUpdate(t) => {
                let id = AgentTermId(out.id(&t.terminal_id.0));
                let output = match mu(t.output) {
                    None => None,
                    Some(None) => Some(Vec::new()),
                    Some(Some(o)) => match content::decode(&o.data, "terminal output") {
                        Ok(bytes) => Some(bytes),
                        Err(Unmapped(why)) => {
                            out.gap(why);
                            None
                        }
                    },
                };
                out.events.push(Canonical::Terminal(TerminalPatch {
                    id,
                    term: None,
                    command: mu(t.command),
                    cwd: mu(t.cwd).map(|c| c.map(|c| path(&c))),
                    output,
                    exit: mu(t.exit_status).map(|e| {
                        e.map(|e| TerminalExit {
                            code: e.exit_code,
                            signal: e.signal,
                        })
                    }),
                }));
            }
            v2::SessionUpdate::TerminalOutputChunk(c) => {
                let id = AgentTermId(out.id(&c.terminal_id.0));
                match content::decode(&c.data, "terminal output") {
                    Ok(data) => out.events.push(Canonical::TerminalOutput { id, data }),
                    Err(Unmapped(why)) => out.gap(why),
                }
            }
            v2::SessionUpdate::PlanUpdate(update) => match update.plan {
                v2::PlanUpdateContent::Items(items) => out.events.push(Canonical::Plan {
                    id: PlanId(out.id(&items.plan_id.0)),
                    body: PlanBody::Items(plan_entries(items.entries)),
                }),
                v2::PlanUpdateContent::Markdown(m) => out.events.push(Canonical::Plan {
                    id: PlanId(out.id(&m.plan_id.0)),
                    body: PlanBody::Markdown {
                        text: m.content,
                        path: m.path.as_ref().map(path),
                    },
                }),
                other => out.gap(raw(&other)),
            },
            v2::SessionUpdate::PlanRemoved(removed) => out.events.push(Canonical::Plan {
                id: PlanId(out.id(&removed.plan_id.0)),
                body: PlanBody::Removed,
            }),
            v2::SessionUpdate::AvailableCommandsUpdate(update) => {
                if child.is_none() {
                    let (available, gaps) = commands(update.available_commands);
                    out.events
                        .push(Canonical::State(StateField::Commands(available)));
                    for gap in gaps {
                        out.gap(gap);
                    }
                }
            }
            v2::SessionUpdate::ConfigOptionUpdate(update) => {
                if child.is_none() {
                    let (options, gaps) = config_options(update.config_options);
                    out.events
                        .push(Canonical::State(StateField::ConfigOptions(options)));
                    for gap in gaps {
                        out.gap(gap);
                    }
                }
            }
            v2::SessionUpdate::SessionInfoUpdate(info) => {
                if let Some(title) = mu(info.title) {
                    match child {
                        Some(child) => out.events.push(Canonical::Subagent(SubagentPatch {
                            id: SubagentId(child),
                            title: Some(title),
                            description: None,
                            activity: None,
                            cwd: None,
                        })),
                        None => out.events.push(Canonical::State(StateField::Title(
                            title.unwrap_or_default(),
                        ))),
                    }
                }
            }
            v2::SessionUpdate::UsageUpdate(usage) => {
                if child.is_none() {
                    out.events
                        .push(Canonical::State(StateField::Context(ContextUsage {
                            used: usage.used,
                            size: usage.size,
                            cost: mu(usage.cost).flatten().map(|c| Cost {
                                micros: content::micros(c.amount),
                                currency: c.currency,
                            }),
                        })));
                }
            }
            v2::SessionUpdate::Notice(notice) => out.events.push(Canonical::Notice {
                severity: severity(notice.severity),
                title: notice.title,
                description: notice.description,
            }),
            v2::SessionUpdate::CompactionUpdate(c) => {
                let id = CompactionId(out.id(&c.compaction_id.0));
                let summary = mu(c.summary).map(|s| out.contents(s.unwrap_or_default()));
                out.events.push(Canonical::Compaction(CompactionPatch {
                    id,
                    status: mu(c.status).map(|s| match s {
                        None | Some(v2::CompactionStatus::InProgress) => {
                            CompactionStatus::InProgress
                        }
                        Some(v2::CompactionStatus::Completed) => CompactionStatus::Completed,
                        Some(v2::CompactionStatus::Failed) => CompactionStatus::Failed,
                        Some(v2::CompactionStatus::Cancelled) => CompactionStatus::Cancelled,
                        Some(other) => CompactionStatus::Other(open_name(&other)),
                    }),
                    summary,
                    error: mu(c.error),
                }));
            }
            v2::SessionUpdate::CompactionSummaryChunk(c) => {
                let id = CompactionId(out.id(&c.compaction_id.0));
                if let Some(content) = out.content(&c.content) {
                    out.events.push(Canonical::CompactionChunk { id, content });
                }
            }
            // The worker resumes without replay: it already has the history.
            // Cursors are positions for methods that take one (fork, rewind),
            // and Collie calls none of them.
            v2::SessionUpdate::ReplayComplete(_) | v2::SessionUpdate::CursorUpdate(_) => {}
            v2::SessionUpdate::SubagentUpdate(s) => {
                let activity = mu(s.state).map(|s| s.map(|s| activity(s).0));
                out.events.push(Canonical::Subagent(SubagentPatch {
                    id: SubagentId(s.session_id.0.to_string()),
                    title: mu(s.title),
                    description: mu(s.description),
                    activity,
                    cwd: mu(s.cwd).map(|c| c.map(|c| path(&c))),
                }));
            }
            other => out.gap(raw(&other)),
        }
        out.events
    }

    /// A permission request, held open under `handle` until it is answered.
    pub fn permission(
        &self,
        request: v2::RequestPermissionRequest,
        handle: AgentApproval,
        blobs: &mut Blobs,
    ) -> Vec<Canonical> {
        let mut out = self.out(&request.session_id, blobs);
        let (tool, tool_call, command) = match request.subject {
            None => (None, None, None),
            Some(v2::RequestPermissionSubject::ToolCall(subject)) => {
                let patch = out.tool_patch(subject.tool_call);
                let id = patch.id.clone();
                (Some(patch), Some(id), None)
            }
            Some(v2::RequestPermissionSubject::Command(c)) => (
                None,
                c.tool_call_id.as_ref().map(|id| out.tool_id(id)),
                Some(CommandSubject {
                    command: c.command,
                    cwd: path(&c.cwd),
                }),
            ),
            Some(other) => {
                out.gap(raw(&other));
                (None, None, None)
            }
        };
        out.events.push(Canonical::Approval(ApprovalPatch {
            handle,
            tool,
            tool_call,
            command,
            title: request.title,
            summary: request.description,
            options: request
                .options
                .iter()
                .map(|o| ApprovalChoice {
                    id: o.option_id.0.to_string(),
                    label: o.name.clone(),
                    kind: approval_kind(&o.kind),
                })
                .collect(),
        }));
        out.events
    }
}

fn message_chunk(
    out: &mut Out<'_>,
    kind: Kind,
    id: &v2::MessageId,
    role: Role,
    block: &v2::ContentBlock,
) {
    let id = out.message_id(kind, id);
    if let Some(content) = out.content(block) {
        let content = if kind == Kind::Thought {
            thought(content)
        } else {
            content
        };
        out.events
            .push(Canonical::MessageChunk { id, role, content });
    }
}

fn message(
    out: &mut Out<'_>,
    kind: Kind,
    id: &v2::MessageId,
    role: Role,
    content: MaybeUndefined<Vec<v2::ContentBlock>>,
) {
    let id = out.message_id(kind, id);
    let blocks = mu(content).map(|c| {
        let blocks = out.contents(c.unwrap_or_default());
        if kind == Kind::Thought {
            blocks.into_iter().map(thought).collect()
        } else {
            blocks
        }
    });
    out.events
        .push(Canonical::MessageContent { id, role, blocks });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(mapper: &Mapper, session: &str, update: v2::SessionUpdate) -> Vec<Canonical> {
        let notification = v2::UpdateSessionNotification::new(session.to_owned(), update);
        mapper.update(notification, &mut Blobs::default())
    }

    /// ACP v2 numbers users' messages, answers and thoughts apart: the
    /// same number in two of them is two messages.
    #[test]
    fn each_kind_of_message_has_its_own_ids() {
        let mapper = Mapper::new(v2::SessionId::new("s"));
        let chunk = |text: &str, id: &str| {
            v2::ContentChunk::new(
                v2::ContentBlock::Text(v2::TextContent::new(text.to_owned())),
                id.to_owned(),
            )
        };
        let id_of = |u: v2::SessionUpdate| match update(&mapper, "s", u).as_slice() {
            [Canonical::MessageChunk { id, .. }] => id.clone(),
            other => panic!("{other:?}"),
        };
        let asked = id_of(v2::SessionUpdate::UserMessageChunk(chunk("fix it", "1")));
        let answer = id_of(v2::SessionUpdate::AgentMessageChunk(chunk("done", "1")));
        let thought = id_of(v2::SessionUpdate::AgentThoughtChunk(chunk("hm", "1")));
        assert_ne!(asked, answer);
        assert_ne!(answer, thought);
        assert_ne!(asked, thought);
    }

    #[test]
    fn a_subagents_session_wide_state_is_left_out_quietly() {
        let mapper = Mapper::new(v2::SessionId::new("s"));
        let usage = || v2::SessionUpdate::UsageUpdate(v2::UsageUpdate::new(10, 100));
        assert_eq!(update(&mapper, "sub1", usage()), Vec::new());
        assert!(matches!(
            update(&mapper, "s", usage()).as_slice(),
            [Canonical::State(StateField::Context(_))]
        ));
    }

    #[test]
    fn a_subagent_is_one_entity_whoever_reports_it() {
        let mapper = Mapper::new(v2::SessionId::new("s"));
        let told = |by| {
            let sub = v2::SubagentUpdate::new("sub1").title("research".to_owned());
            match update(&mapper, by, v2::SessionUpdate::SubagentUpdate(sub)).as_slice() {
                [Canonical::Subagent(patch)] => patch.id.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(told("s"), SubagentId("sub1".to_owned()));
        assert_eq!(told("sub1"), SubagentId("sub1".to_owned()));
    }
}
