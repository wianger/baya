//! ACP v1 → `CanonicalEvent`: the lossless upgrade (design §6).
//!
//! What v1 says differently, and how it is upgraded:
//!
//! - Turns: the blocking `session/prompt` becomes `running` when it is sent
//!   and `idle` with its stop reason when it returns; a permission request
//!   is `requires_action` until answered.
//! - The user's prompt is a user message the adapter writes, under the
//!   prompt's ID ([`prompt_message_id`]); a v2 agent writes it itself.
//! - Chunks without a message ID continue the message they follow, until
//!   anything else arrives; new IDs are `<turn>.<n>`.
//! - A diff's old and new text become a file change and its git patch.
//! - The whole-list `plan` is the plan [`LEGACY_PLAN`].
//! - Session modes are a select config option ([`MODE_OPTION`]) unless the
//!   agent already reports one in the mode category.
//! - Updates of a child session are namespaced as in v2.
//!
//! Anything v1 grows that this does not know is a gap, never dropped.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v1::schema as v1;
use core_schema::event::{
    Activity, ApprovalKind, BlockContent, CommandKind, CompactionStatus, ConfigCategory,
    ConfigChoice, ConfigGroup, ConfigKind, ConfigOption, ContextUsage, Cost, Diff, FileChange,
    FileOp, FileType, Patch, PatchFormat, PlanBody, PlanEntry, PlanPriority, PlanStatus,
    ResourceLink, Role, Severity, SlashCommand, StateField, StopReason, TerminalExit, ToolContent,
    ToolKind, ToolLocation, ToolStatus, Usage,
};
use core_schema::ids::{
    AgentTermId, CompactionId, MessageId, PlanId, PromptId, SubagentId, ToolCallId, TurnId,
};
use serde::Serialize;

use crate::content::{self, Blobs, Unmapped, Wire};
use crate::patch::{
    AgentApproval, ApprovalChoice, ApprovalPatch, Canonical, CompactionPatch, MessageKind,
    SubagentPatch, TerminalPatch, ToolCallPatch,
};

/// The plan a v1 agent's whole-list `plan` update replaces.
pub const LEGACY_PLAN: &str = "plan";
/// The config option v1 session modes become.
pub const MODE_OPTION: &str = "mode";

/// A prompt's ID as a UUID: a v2 agent's idempotency key for it, and the
/// ID of the user's message it becomes.
#[must_use]
pub fn prompt_key(id: PromptId) -> String {
    let h = id.0.iter().fold(String::with_capacity(32), |mut h, b| {
        let _ = write!(h, "{b:02x}");
        h
    });
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The user's message a prompt becomes: the one a v2 agent writes under
/// the prompt's key.
#[must_use]
pub fn prompt_message_id(id: PromptId) -> MessageId {
    MessageId(crate::ids::agent(
        None,
        &MessageKind::User.id(&prompt_key(id)),
    ))
}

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

fn open_name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(e) => format!("<unencodable: {e}>"),
    }
}

fn path(p: &impl AsRef<Path>) -> String {
    p.as_ref().to_string_lossy().into_owned()
}

/// Maps one session's v1 traffic. Keeps what v1 leaves to the client:
/// which message unlabelled chunks continue, the session's modes, the
/// titles of tool calls (a v1 permission request has none of its own).
#[derive(Debug)]
pub struct Mapper {
    session: v1::SessionId,
    cwd: PathBuf,
    /// Set apart the IDs this mapper makes up from any another made: an
    /// agent started again (after a crash, or by another worker) mints
    /// from the same turns.
    mint: String,
    turn: TurnId,
    minted: u32,
    /// The message unlabelled chunks continue, per session (the main one
    /// is `None`) and whether the user or the agent speaks.
    open: BTreeMap<(Option<String>, MessageKind), MessageId>,
    modes: Option<v1::SessionModeState>,
    options: Vec<ConfigOption>,
    titles: BTreeMap<ToolCallId, String>,
}

struct Out<'a> {
    events: Vec<Canonical>,
    blobs: &'a mut Blobs,
    child: Option<String>,
}

impl Out<'_> {
    fn gap(&mut self, raw: String) {
        self.events.push(Canonical::Gap { raw });
    }

    /// What the agent named `id`, in this update's session.
    fn id(&self, id: &str) -> String {
        crate::ids::agent(self.child.as_deref(), id)
    }

    /// What this adapter names `id` where the agent named nothing.
    fn minted(&self, id: &str) -> String {
        crate::ids::minted(self.child.as_deref(), id)
    }

    fn content(&mut self, block: &v1::ContentBlock) -> Option<BlockContent> {
        let wire = match block {
            v1::ContentBlock::Text(t) => Wire::Text(&t.text),
            v1::ContentBlock::Image(i) => Wire::Image {
                data: &i.data,
                mime: &i.mime_type,
                uri: i.uri.as_deref(),
            },
            v1::ContentBlock::Audio(a) => Wire::Audio {
                data: &a.data,
                mime: &a.mime_type,
            },
            v1::ContentBlock::ResourceLink(l) => Wire::ResourceLink(ResourceLink {
                uri: l.uri.clone(),
                name: l.name.clone(),
                title: l.title.clone(),
                description: l.description.clone(),
                mime: l.mime_type.clone(),
                size: l.size.and_then(|s| u64::try_from(s).ok()),
            }),
            v1::ContentBlock::Resource(r) => match &r.resource {
                v1::EmbeddedResourceResource::TextResourceContents(t) => Wire::TextResource {
                    uri: &t.uri,
                    mime: t.mime_type.as_deref(),
                    text: &t.text,
                },
                v1::EmbeddedResourceResource::BlobResourceContents(b) => Wire::BlobResource {
                    uri: &b.uri,
                    mime: b.mime_type.as_deref(),
                    blob: &b.blob,
                },
                _ => {
                    self.gap(raw(&block));
                    return None;
                }
            },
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
}

#[must_use]
pub fn tool_kind(kind: v1::ToolKind) -> ToolKind {
    match kind {
        v1::ToolKind::Read => ToolKind::Read,
        v1::ToolKind::Edit => ToolKind::Edit,
        v1::ToolKind::Delete => ToolKind::Delete,
        v1::ToolKind::Move => ToolKind::Move,
        v1::ToolKind::Search => ToolKind::Search,
        v1::ToolKind::Execute => ToolKind::Execute,
        v1::ToolKind::Think => ToolKind::Think,
        v1::ToolKind::Fetch => ToolKind::Fetch,
        v1::ToolKind::SwitchMode => ToolKind::SwitchMode,
        v1::ToolKind::Other => ToolKind::Other,
        other => ToolKind::Unknown(open_name(&other)),
    }
}

#[must_use]
pub fn tool_status(status: v1::ToolCallStatus) -> ToolStatus {
    match status {
        v1::ToolCallStatus::Pending => ToolStatus::Pending,
        v1::ToolCallStatus::InProgress => ToolStatus::InProgress,
        v1::ToolCallStatus::Completed => ToolStatus::Completed,
        v1::ToolCallStatus::Failed => ToolStatus::Failed,
        other => ToolStatus::Other(open_name(&other)),
    }
}

#[must_use]
pub fn stop_reason(stop: v1::StopReason) -> StopReason {
    match stop {
        v1::StopReason::EndTurn => StopReason::EndTurn,
        v1::StopReason::MaxTokens => StopReason::MaxTokens,
        v1::StopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
        v1::StopReason::Refusal => StopReason::Refusal,
        v1::StopReason::Cancelled => StopReason::Cancelled,
        other => StopReason::Other(open_name(&other)),
    }
}

fn idle_stop(stop: v1::IdleStopReason) -> StopReason {
    match stop {
        v1::IdleStopReason::EndTurn => StopReason::EndTurn,
        v1::IdleStopReason::MaxTokens => StopReason::MaxTokens,
        v1::IdleStopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
        v1::IdleStopReason::Refusal => StopReason::Refusal,
        v1::IdleStopReason::Cancelled => StopReason::Cancelled,
        v1::IdleStopReason::Error(e) => StopReason::Error(e.error.map(|e| e.message.clone())),
        other => StopReason::Other(open_name(&other)),
    }
}

#[must_use]
pub fn approval_kind(kind: &v1::PermissionOptionKind) -> ApprovalKind {
    match kind {
        v1::PermissionOptionKind::AllowOnce => ApprovalKind::AllowOnce,
        v1::PermissionOptionKind::AllowAlways => ApprovalKind::AllowAlways,
        v1::PermissionOptionKind::RejectOnce => ApprovalKind::RejectOnce,
        v1::PermissionOptionKind::RejectAlways => ApprovalKind::RejectAlways,
        other => ApprovalKind::Other(open_name(other)),
    }
}

fn activity(state: v1::StateUpdate) -> Activity {
    match state {
        v1::StateUpdate::Running(_) => Activity::Running,
        v1::StateUpdate::Idle(idle) => Activity::Idle {
            stop: idle.stop_reason.map(idle_stop),
        },
        v1::StateUpdate::RequiresAction(_) => Activity::RequiresAction,
        v1::StateUpdate::Unknown(_) => Activity::Unknown,
        other => Activity::Other(open_name(&other)),
    }
}

fn usage(u: &v1::Usage) -> Usage {
    Usage {
        total_tokens: u.total_tokens,
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        thought_tokens: u.thought_tokens,
        cache_read_tokens: u.cached_read_tokens,
        cache_write_tokens: u.cached_write_tokens,
    }
}

fn severity(severity: v1::NoticeSeverity) -> Severity {
    match severity {
        v1::NoticeSeverity::Info => Severity::Info,
        v1::NoticeSeverity::Warning => Severity::Warning,
        v1::NoticeSeverity::Error => Severity::Error,
        other => Severity::Other(open_name(&other)),
    }
}

fn plan_entries(entries: Vec<v1::PlanEntry>) -> Vec<PlanEntry> {
    entries
        .into_iter()
        .map(|e| PlanEntry {
            content: e.content,
            priority: match e.priority {
                v1::PlanEntryPriority::High => PlanPriority::High,
                v1::PlanEntryPriority::Medium => PlanPriority::Medium,
                v1::PlanEntryPriority::Low => PlanPriority::Low,
                other => PlanPriority::Other(open_name(&other)),
            },
            status: match e.status {
                v1::PlanEntryStatus::Pending => PlanStatus::Pending,
                v1::PlanEntryStatus::InProgress => PlanStatus::InProgress,
                v1::PlanEntryStatus::Completed => PlanStatus::Completed,
                other => PlanStatus::Other(open_name(&other)),
            },
        })
        .collect()
}

fn config_options(options: Vec<v1::SessionConfigOption>) -> (Vec<ConfigOption>, Vec<String>) {
    let mut out = Vec::with_capacity(options.len());
    let mut gaps = Vec::new();
    for option in options {
        let kind = match &option.kind {
            v1::SessionConfigKind::Select(select) => ConfigKind::Select {
                current: select.current_value.0.to_string(),
                groups: match &select.options {
                    v1::SessionConfigSelectOptions::Ungrouped(choices) => vec![ConfigGroup {
                        id: None,
                        name: None,
                        choices: choices.iter().map(choice).collect(),
                    }],
                    v1::SessionConfigSelectOptions::Grouped(groups) => groups
                        .iter()
                        .map(|g| ConfigGroup {
                            id: Some(g.group.0.to_string()),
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
            v1::SessionConfigKind::Boolean(b) => ConfigKind::Boolean(b.current_value),
            _ => {
                gaps.push(raw(&option));
                continue;
            }
        };
        out.push(ConfigOption {
            id: option.id.0.to_string(),
            name: option.name,
            description: option.description,
            category: option.category.map(|c| match c {
                v1::SessionConfigOptionCategory::Mode => ConfigCategory::Mode,
                v1::SessionConfigOptionCategory::Model => ConfigCategory::Model,
                v1::SessionConfigOptionCategory::ModelConfig => ConfigCategory::ModelConfig,
                v1::SessionConfigOptionCategory::Speed => ConfigCategory::Speed,
                v1::SessionConfigOptionCategory::ThoughtLevel => ConfigCategory::ThoughtLevel,
                v1::SessionConfigOptionCategory::Other(name) => ConfigCategory::Other(name),
                other => ConfigCategory::Other(open_name(&other)),
            }),
            kind,
        });
    }
    (out, gaps)
}

fn choice(c: &v1::SessionConfigSelectOption) -> ConfigChoice {
    ConfigChoice {
        value: c.value.0.to_string(),
        name: c.name.clone(),
        description: c.description.clone(),
    }
}

fn commands(commands: Vec<v1::AvailableCommand>) -> (Vec<SlashCommand>, Vec<String>) {
    let mut gaps = Vec::new();
    let out = commands
        .into_iter()
        .map(|c| SlashCommand {
            name: c.name,
            description: c.description,
            kind: CommandKind::Command {
                input_hint: match c.input {
                    None => None,
                    Some(v1::AvailableCommandInput::Unstructured(u)) => Some(u.hint),
                    Some(other) => {
                        gaps.push(raw(&other));
                        None
                    }
                },
            },
        })
        .collect();
    (out, gaps)
}

/// A git patch of a whole-file change, paths relative to the worktree
/// when inside it. `old` is `None` for a new file.
#[must_use]
pub fn git_patch(file: &str, old: Option<&str>, new: &str) -> String {
    let header_old = match old {
        Some(_) => format!("a/{file}"),
        None => "/dev/null".to_owned(),
    };
    let mut out = format!("diff --git a/{file} b/{file}\n");
    if old.is_none() {
        out.push_str("new file mode 100644\n");
    }
    let diff = similar::TextDiff::from_lines(old.unwrap_or(""), new);
    let body = diff
        .unified_diff()
        .context_radius(3)
        .header(&header_old, &format!("b/{file}"))
        .to_string();
    if body.is_empty() {
        // Nothing changed: git shows no hunks, only that the file is there.
        let _ = write!(out, "--- {header_old}\n+++ b/{file}\n");
    } else {
        out.push_str(&body);
    }
    out
}

/// What a v1 agent's call on one of its terminals showed: v1 terminals
/// run in Collie, which records them as the agent uses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermSeen {
    Created {
        term: core_schema::ids::TermId,
        command: String,
        cwd: String,
    },
    Output {
        text: String,
        exit: Option<crate::terminal::ExitStatus>,
    },
    Exited(crate::terminal::ExitStatus),
}

impl Mapper {
    /// `mint`: what sets apart the message IDs this mapper makes up; unique
    /// to each agent the session has (random, in practice).
    #[must_use]
    pub fn new(session: v1::SessionId, cwd: PathBuf, mint: String) -> Self {
        Self {
            session,
            cwd,
            mint,
            turn: TurnId(0),
            minted: 0,
            open: BTreeMap::new(),
            modes: None,
            options: Vec::new(),
            titles: BTreeMap::new(),
        }
    }

    fn out<'a>(&self, session: &v1::SessionId, blobs: &'a mut Blobs) -> Out<'a> {
        Out {
            events: Vec::new(),
            blobs,
            child: (*session != self.session).then(|| session.0.to_string()),
        }
    }

    /// The config option standing for the session's modes, unless the
    /// agent reports modes as a config option already.
    fn merged_options(&self) -> Vec<ConfigOption> {
        let mut out = Vec::new();
        let has_mode = self
            .options
            .iter()
            .any(|o| o.category == Some(ConfigCategory::Mode));
        if let (Some(modes), false) = (&self.modes, has_mode) {
            out.push(ConfigOption {
                id: self.mode_option().to_owned(),
                name: "Mode".to_owned(),
                description: None,
                category: Some(ConfigCategory::Mode),
                kind: ConfigKind::Select {
                    current: modes.current_mode_id.0.to_string(),
                    groups: vec![ConfigGroup {
                        id: None,
                        name: None,
                        choices: modes
                            .available_modes
                            .iter()
                            .map(|m| ConfigChoice {
                                value: m.id.0.to_string(),
                                name: m.name.clone(),
                                description: m.description.clone(),
                            })
                            .collect(),
                    }],
                },
            });
        }
        out.extend(self.options.iter().cloned());
        out
    }

    /// The ID the modes option goes by: [`MODE_OPTION`] unless the agent
    /// has an option of that ID.
    #[must_use]
    pub fn mode_option(&self) -> &'static str {
        if self.options.iter().any(|o| o.id == MODE_OPTION) {
            "acp-session-mode"
        } else {
            MODE_OPTION
        }
    }

    /// Whether setting `id` means `session/set_mode`.
    #[must_use]
    pub fn is_mode_option(&self, id: &str) -> bool {
        self.modes.is_some() && id == self.mode_option()
    }

    /// What `session/new` or `session/load` reported.
    pub fn setup(
        &mut self,
        modes: Option<v1::SessionModeState>,
        options: Option<Vec<v1::SessionConfigOption>>,
    ) -> Vec<Canonical> {
        self.modes = modes;
        let (options, gaps) = config_options(options.unwrap_or_default());
        self.options = options;
        let mut out = vec![Canonical::State(StateField::ConfigOptions(
            self.merged_options(),
        ))];
        out.extend(gaps.into_iter().map(|raw| Canonical::Gap { raw }));
        out
    }

    /// `session/prompt` is sent for `turn`: the prompts become user
    /// messages and the agent is running.
    pub fn prompt_sent(
        &mut self,
        turn: TurnId,
        prompts: &[(PromptId, Vec<BlockContent>)],
    ) -> Vec<Canonical> {
        self.turn = turn;
        self.minted = 0;
        self.open.clear();
        let mut out: Vec<Canonical> = prompts
            .iter()
            .map(|(id, blocks)| Canonical::MessageContent {
                id: prompt_message_id(*id),
                role: Role::User,
                blocks: Some(blocks.clone()),
            })
            .collect();
        out.push(Canonical::Activity(Activity::Running));
        out
    }

    /// The record of `terminal`, which `session`'s agent runs, as `seen`.
    pub fn terminal(
        &self,
        session: &v1::SessionId,
        terminal: &str,
        seen: TermSeen,
        blobs: &mut Blobs,
    ) -> Vec<Canonical> {
        let out = self.out(session, blobs);
        let exit = |e: crate::terminal::ExitStatus| TerminalExit {
            code: e.code.map(i64::from),
            signal: e.signal,
        };
        let mut patch = TerminalPatch {
            id: AgentTermId(out.id(terminal)),
            term: None,
            command: None,
            cwd: None,
            output: None,
            exit: None,
        };
        match seen {
            TermSeen::Created { term, command, cwd } => {
                patch.term = Some(Some(term));
                patch.command = Some(Some(command));
                patch.cwd = Some(Some(cwd));
            }
            TermSeen::Output { text, exit: ended } => {
                patch.output = Some(text.into_bytes());
                patch.exit = ended.map(|e| Some(exit(e)));
            }
            TermSeen::Exited(e) => patch.exit = Some(Some(exit(e))),
        }
        vec![Canonical::Terminal(patch)]
    }

    /// `session/prompt` returned: the agent is idle.
    pub fn prompt_returned(
        &mut self,
        result: Result<v1::PromptResponse, String>,
    ) -> Vec<Canonical> {
        self.open.clear();
        match result {
            Ok(response) => {
                let mut out = vec![Canonical::Activity(Activity::Idle {
                    stop: Some(stop_reason(response.stop_reason)),
                })];
                if let Some(u) = response.usage {
                    out.push(Canonical::State(StateField::Usage(usage(&u))));
                }
                out
            }
            Err(message) => vec![Canonical::Activity(Activity::Idle {
                stop: Some(StopReason::Error(Some(message))),
            })],
        }
    }

    /// `session/set_config_option` answered with every option.
    pub fn config_options_set(&mut self, options: Vec<v1::SessionConfigOption>) -> Vec<Canonical> {
        let (options, gaps) = config_options(options);
        self.options = options;
        let mut out = vec![Canonical::State(StateField::ConfigOptions(
            self.merged_options(),
        ))];
        out.extend(gaps.into_iter().map(|raw| Canonical::Gap { raw }));
        out
    }

    /// `session/set_mode` succeeded.
    pub fn mode_set(&mut self, mode: String) -> Vec<Canonical> {
        if let Some(modes) = &mut self.modes {
            modes.current_mode_id = v1::SessionModeId::new(mode);
        }
        vec![Canonical::State(StateField::ConfigOptions(
            self.merged_options(),
        ))]
    }

    /// A permission request was answered (or withdrawn) while the turn
    /// goes on.
    #[must_use]
    pub fn permission_settled(&self) -> Vec<Canonical> {
        vec![Canonical::Activity(Activity::Running)]
    }

    /// The message a chunk of `kind` belongs to: the one it names, or else
    /// the one such chunks of its session are continuing, or else a new
    /// one.
    fn message_id(
        &mut self,
        labelled: Option<v1::MessageId>,
        kind: MessageKind,
        out: &Out<'_>,
    ) -> MessageId {
        let key = (out.child.clone(), kind);
        if let Some(id) = labelled {
            self.open.remove(&key);
            return MessageId(out.id(&kind.id(&id.0)));
        }
        if let Some(open) = self.open.get(&key) {
            return open.clone();
        }
        let minted = format!("{}.{}.{}", self.mint, self.turn.0, self.minted);
        let id = MessageId(out.minted(&kind.id(&minted)));
        self.minted += 1;
        self.open.insert(key, id.clone());
        id
    }

    fn tool_content(&self, content: v1::ToolCallContent, out: &mut Out<'_>) -> Option<ToolContent> {
        match content {
            v1::ToolCallContent::Content(c) => out.content(&c.content).map(ToolContent::Content),
            v1::ToolCallContent::Diff(d) => {
                let file = self.relative(&d.path);
                Some(ToolContent::Diff(Diff {
                    changes: vec![FileChange {
                        op: if d.old_text.is_some() {
                            FileOp::Modify
                        } else {
                            FileOp::Add
                        },
                        path: path(&d.path),
                        file_type: Some(FileType::Text),
                        mime: None,
                    }],
                    patch: Some(Patch {
                        format: PatchFormat::Git,
                        text: git_patch(&file, d.old_text.as_deref(), &d.new_text),
                    }),
                }))
            }
            v1::ToolCallContent::Terminal(t) => {
                Some(ToolContent::Terminal(AgentTermId(out.id(&t.terminal_id.0))))
            }
            v1::ToolCallContent::Session(s) => {
                Some(ToolContent::Session(SubagentId(s.session_id.0.to_string())))
            }
            other => {
                out.gap(raw(&other));
                None
            }
        }
    }

    /// `path` as git names it: relative to the worktree when inside it,
    /// with `/` separators.
    fn relative(&self, file: &Path) -> String {
        let rel = file.strip_prefix(&self.cwd).unwrap_or(file);
        let text = rel.to_string_lossy().replace('\\', "/");
        text.trim_start_matches('/').to_owned()
    }

    fn tool_fields(
        &mut self,
        id: ToolCallId,
        fields: v1::ToolCallUpdateFields,
        out: &mut Out<'_>,
    ) -> ToolCallPatch {
        let mut patch = ToolCallPatch::new(id.clone());
        if let Some(title) = &fields.title {
            self.titles.insert(id, title.clone());
        }
        patch.name = fields.name.map(Some);
        patch.title = fields.title;
        patch.kind = fields.kind.map(tool_kind);
        patch.status = fields.status.map(tool_status);
        patch.locations = fields.locations.map(|l| {
            l.into_iter()
                .map(|l| ToolLocation {
                    path: path(&l.path),
                    line: l.line,
                })
                .collect()
        });
        patch.content = fields.content.map(|c| {
            c.into_iter()
                .filter_map(|c| self.tool_content(c, out))
                .collect()
        });
        patch.raw_input = fields.raw_input.map(|v| Some(raw(&v)));
        patch.raw_output = fields.raw_output.map(|v| Some(raw(&v)));
        patch
    }

    #[expect(clippy::too_many_lines, reason = "one arm per update kind")]
    pub fn update(
        &mut self,
        notification: v1::SessionNotification,
        blobs: &mut Blobs,
    ) -> Vec<Canonical> {
        let mut out = self.out(&notification.session_id, blobs);
        let child = out.child.clone();
        let update = notification.update;
        // Anything else a session says ends the messages it was streaming;
        // a user's chunk ends the agent's, and the other way round.
        let speaking = match update {
            v1::SessionUpdate::AgentMessageChunk(_) => Some(MessageKind::Agent),
            v1::SessionUpdate::AgentThoughtChunk(_) => Some(MessageKind::Thought),
            v1::SessionUpdate::UserMessageChunk(_) => Some(MessageKind::User),
            _ => None,
        };
        self.open
            .retain(|(session, kind), _| *session != child || Some(*kind) == speaking);
        match update {
            v1::SessionUpdate::AgentMessageChunk(c) => {
                let id = self.message_id(c.message_id, MessageKind::Agent, &out);
                if let Some(content) = out.content(&c.content) {
                    out.events.push(Canonical::MessageChunk {
                        id,
                        role: Role::Agent,
                        content,
                    });
                }
            }
            v1::SessionUpdate::AgentThoughtChunk(c) => {
                let id = self.message_id(c.message_id, MessageKind::Thought, &out);
                if let Some(content) = out.content(&c.content) {
                    let content = match content {
                        BlockContent::Text(t) => BlockContent::Thinking(t),
                        other => other,
                    };
                    out.events.push(Canonical::MessageChunk {
                        id,
                        role: Role::Agent,
                        content,
                    });
                }
            }
            v1::SessionUpdate::UserMessageChunk(c) => {
                let id = self.message_id(c.message_id, MessageKind::User, &out);
                if let Some(content) = out.content(&c.content) {
                    out.events.push(Canonical::MessageChunk {
                        id,
                        role: Role::User,
                        content,
                    });
                }
            }
            v1::SessionUpdate::SessionMessage(m) => {
                let id = MessageId(out.id(&MessageKind::Session.id(&m.message_id.0)));
                let role = Role::Session {
                    from: mu(m.sender_session_id).flatten().map(|s| s.0.to_string()),
                    to: mu(m.recipient_session_id)
                        .flatten()
                        .map(|s| s.0.to_string()),
                };
                let blocks = mu(m.content).map(|c| {
                    c.unwrap_or_default()
                        .into_iter()
                        .filter_map(|b| out.content(&b))
                        .collect()
                });
                out.events
                    .push(Canonical::MessageContent { id, role, blocks });
            }
            v1::SessionUpdate::SessionMessageChunk(c) => {
                let id = MessageId(out.id(&MessageKind::Session.id(&c.message_id.0)));
                if let Some(content) = out.content(&c.content) {
                    out.events.push(Canonical::MessageChunk {
                        id,
                        role: Role::Session {
                            from: None,
                            to: None,
                        },
                        content,
                    });
                }
            }
            v1::SessionUpdate::ToolCall(t) => {
                let id = ToolCallId(out.id(&t.tool_call_id.0));
                self.titles.insert(id.clone(), t.title.clone());
                let mut patch = ToolCallPatch::new(id);
                patch.announced = true;
                patch.name = Some(t.name);
                patch.title = Some(t.title);
                patch.kind = Some(tool_kind(t.kind));
                patch.status = Some(tool_status(t.status));
                patch.locations = Some(
                    t.locations
                        .into_iter()
                        .map(|l| ToolLocation {
                            path: path(&l.path),
                            line: l.line,
                        })
                        .collect(),
                );
                patch.content = Some(
                    t.content
                        .into_iter()
                        .filter_map(|c| self.tool_content(c, &mut out))
                        .collect(),
                );
                patch.raw_input = Some(t.raw_input.map(|v| raw(&v)));
                patch.raw_output = Some(t.raw_output.map(|v| raw(&v)));
                out.events.push(Canonical::ToolCall(patch));
            }
            v1::SessionUpdate::ToolCallUpdate(u) => {
                let id = ToolCallId(out.id(&u.tool_call_id.0));
                let patch = self.tool_fields(id, u.fields, &mut out);
                out.events.push(Canonical::ToolCall(patch));
            }
            v1::SessionUpdate::Plan(plan) => out.events.push(Canonical::Plan {
                id: PlanId(out.id(LEGACY_PLAN)),
                body: PlanBody::Items(plan_entries(plan.entries)),
            }),
            v1::SessionUpdate::PlanUpdate(update) => match update.plan {
                v1::PlanUpdateContent::Items(items) => out.events.push(Canonical::Plan {
                    id: PlanId(out.id(&items.plan_id.0)),
                    body: PlanBody::Items(plan_entries(items.entries)),
                }),
                v1::PlanUpdateContent::Markdown(m) => out.events.push(Canonical::Plan {
                    id: PlanId(out.id(&m.plan_id.0)),
                    body: PlanBody::Markdown {
                        text: m.content,
                        path: m.path.as_ref().map(path),
                    },
                }),
                other => out.gap(raw(&other)),
            },
            v1::SessionUpdate::PlanRemoved(removed) => out.events.push(Canonical::Plan {
                id: PlanId(out.id(&removed.plan_id.0)),
                body: PlanBody::Removed,
            }),
            v1::SessionUpdate::AvailableCommandsUpdate(update) => {
                if child.is_none() {
                    let (available, gaps) = commands(update.available_commands);
                    out.events
                        .push(Canonical::State(StateField::Commands(available)));
                    for gap in gaps {
                        out.gap(gap);
                    }
                }
            }
            v1::SessionUpdate::CurrentModeUpdate(update) => {
                if child.is_none() {
                    match &mut self.modes {
                        Some(modes) => modes.current_mode_id = update.current_mode_id,
                        None => out.gap(raw(&update)),
                    }
                    out.events.push(Canonical::State(StateField::ConfigOptions(
                        self.merged_options(),
                    )));
                }
            }
            v1::SessionUpdate::ConfigOptionUpdate(update) => {
                if child.is_none() {
                    let (options, gaps) = config_options(update.config_options);
                    self.options = options;
                    out.events.push(Canonical::State(StateField::ConfigOptions(
                        self.merged_options(),
                    )));
                    for gap in gaps {
                        out.gap(gap);
                    }
                }
            }
            v1::SessionUpdate::SessionInfoUpdate(info) => {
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
            v1::SessionUpdate::UsageUpdate(usage) => {
                if child.is_none() {
                    out.events
                        .push(Canonical::State(StateField::Context(ContextUsage {
                            used: usage.used,
                            size: usage.size,
                            cost: usage.cost.map(|c| Cost {
                                micros: content::micros(c.amount),
                                currency: c.currency,
                            }),
                        })));
                }
            }
            v1::SessionUpdate::Notice(notice) => out.events.push(Canonical::Notice {
                severity: severity(notice.severity),
                title: notice.title,
                description: notice.description,
            }),
            v1::SessionUpdate::CompactionUpdate(c) => {
                let id = CompactionId(out.id(&c.compaction_id.0));
                let summary = mu(c.summary).map(|s| {
                    s.unwrap_or_default()
                        .into_iter()
                        .filter_map(|b| out.content(&b))
                        .collect()
                });
                out.events.push(Canonical::Compaction(CompactionPatch {
                    id,
                    status: Some(match c.status {
                        v1::CompactionStatus::InProgress => CompactionStatus::InProgress,
                        v1::CompactionStatus::Completed => CompactionStatus::Completed,
                        v1::CompactionStatus::Failed => CompactionStatus::Failed,
                        v1::CompactionStatus::Cancelled => CompactionStatus::Cancelled,
                        other => CompactionStatus::Other(open_name(&other)),
                    }),
                    summary,
                    error: mu(c.error),
                }));
            }
            v1::SessionUpdate::CompactionSummaryChunk(c) => {
                let id = CompactionId(out.id(&c.compaction_id.0));
                if let Some(content) = out.content(&c.content) {
                    out.events.push(Canonical::CompactionChunk { id, content });
                }
            }
            v1::SessionUpdate::SubagentUpdate(s) => {
                out.events.push(Canonical::Subagent(SubagentPatch {
                    id: SubagentId(s.session_id.0.to_string()),
                    title: mu(s.title),
                    description: mu(s.description),
                    activity: mu(s.state).map(|s| s.map(activity)),
                    cwd: mu(s.cwd).map(|c| c.map(|c| path(&c))),
                }));
            }
            // Positions for methods that take a cursor (fork, rewind), and
            // Collie calls none of them.
            v1::SessionUpdate::CursorUpdate(_) => {}
            other => out.gap(raw(&other)),
        }
        out.events
    }

    /// A permission request, held open under `handle` until it is answered;
    /// the agent waits, so the session requires action.
    pub fn permission(
        &mut self,
        request: v1::RequestPermissionRequest,
        handle: AgentApproval,
        blobs: &mut Blobs,
    ) -> Vec<Canonical> {
        let mut out = self.out(&request.session_id, blobs);
        self.open.retain(|(session, _), _| *session != out.child);
        let id = ToolCallId(out.id(&request.tool_call.tool_call_id.0));
        let tool = self.tool_fields(id.clone(), request.tool_call.fields, &mut out);
        let title = self
            .titles
            .get(&id)
            .cloned()
            .unwrap_or_else(|| "Permission requested".to_owned());
        out.events.push(Canonical::Approval(ApprovalPatch {
            handle,
            tool: Some(tool),
            tool_call: Some(id),
            command: None,
            title,
            summary: None,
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
            .push(Canonical::Activity(Activity::RequiresAction));
        out.events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_ids_read_as_uuids() {
        let id = PromptId([0xab; 16]);
        assert_eq!(prompt_key(id), "abababab-abab-abab-abab-abababababab");
        assert_eq!(
            prompt_message_id(id).0,
            "a:0::u:abababab-abab-abab-abab-abababababab"
        );
    }

    #[test]
    fn git_patches_of_whole_file_changes() {
        assert_eq!(
            git_patch("src/a.rs", Some("one\ntwo\n"), "one\n2\n"),
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n one\n-two\n+2\n"
        );
        assert_eq!(
            git_patch("new.txt", None, "hi\n"),
            "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hi\n"
        );
        assert_eq!(
            git_patch("same", Some("x\n"), "x\n"),
            "diff --git a/same b/same\n--- a/same\n+++ b/same\n"
        );
    }

    fn update(mapper: &mut Mapper, session: &str, update: v1::SessionUpdate) -> Vec<Canonical> {
        let notification = v1::SessionNotification::new(session.to_owned(), update);
        mapper.update(notification, &mut Blobs::default())
    }

    #[test]
    fn a_subagents_session_wide_state_is_left_out_quietly() {
        let mut mapper = Mapper::new(v1::SessionId::new("s"), PathBuf::from("/w"), "a".to_owned());
        let usage = || v1::SessionUpdate::UsageUpdate(v1::UsageUpdate::new(10, 100));
        assert_eq!(update(&mut mapper, "sub1", usage()), Vec::new());
        assert!(matches!(
            update(&mut mapper, "s", usage()).as_slice(),
            [Canonical::State(StateField::Context(_))]
        ));
    }

    #[test]
    fn a_subagent_is_one_entity_whoever_reports_it() {
        let mut mapper = Mapper::new(v1::SessionId::new("s"), PathBuf::from("/w"), "a".to_owned());
        for by in ["s", "sub1"] {
            let sub = v1::SessionUpdate::SubagentUpdate(v1::SubagentUpdate::new("sub1"));
            match update(&mut mapper, by, sub).as_slice() {
                [Canonical::Subagent(patch)] => assert_eq!(patch.id, SubagentId("sub1".to_owned())),
                other => panic!("{other:?}"),
            }
        }
    }

    /// The message each chunk of `updates` (session, update) went to.
    fn chunked(mapper: &mut Mapper, updates: Vec<(&str, v1::SessionUpdate)>) -> Vec<String> {
        updates
            .into_iter()
            .flat_map(|(session, u)| update(mapper, session, u))
            .filter_map(|c| match c {
                Canonical::MessageChunk { id, .. } => Some(id.0),
                _ => None,
            })
            .collect()
    }

    fn says(text: &str) -> v1::SessionUpdate {
        v1::SessionUpdate::AgentMessageChunk(v1::ContentChunk::new(text.to_owned().into()))
    }

    fn user(text: &str) -> v1::SessionUpdate {
        v1::SessionUpdate::UserMessageChunk(v1::ContentChunk::new(text.to_owned().into()))
    }

    #[test]
    fn unlabelled_chunks_keep_to_their_session_and_speaker() {
        let mut mapper = Mapper::new(v1::SessionId::new("s"), PathBuf::from("/w"), "a".to_owned());
        let ids = chunked(
            &mut mapper,
            vec![
                ("s", says("Hello ")),
                ("sub1", says("from sub")),
                ("s", says("world")),
                ("s", user("one ")),
                ("s", user("message")),
            ],
        );
        assert_eq!(ids[0], ids[2], "the main session's reply was split");
        assert!(ids[1].starts_with("m:4:sub1:"), "{ids:?}");
        assert_eq!(ids[3], ids[4], "one user message became two");
        assert_ne!(ids[3], ids[0]);
    }

    #[test]
    fn another_agent_never_mints_an_id_twice() {
        let mint = |mint: &str| {
            let mut mapper = Mapper::new(
                v1::SessionId::new("s"),
                PathBuf::from("/w"),
                mint.to_owned(),
            );
            chunked(&mut mapper, vec![("s", says("hi"))])
        };
        assert_ne!(mint("a"), mint("b"));
    }

    #[test]
    fn paths_are_relative_to_the_worktree() {
        let mapper = Mapper::new(
            v1::SessionId::new("s"),
            PathBuf::from("/work/tree"),
            "a".to_owned(),
        );
        assert_eq!(
            mapper.relative(Path::new("/work/tree/src/a.rs")),
            "src/a.rs"
        );
        assert_eq!(mapper.relative(Path::new("/etc/hosts")), "etc/hosts");
    }
}
