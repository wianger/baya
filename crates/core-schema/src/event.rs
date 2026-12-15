//! Persisted session events (design §1).
//!
//! Every event is a materialized upsert of one entity, named by
//! [`Event::key`]. The session's only writer (its acp-worker) folds agent
//! patches into these entities, so a later `updated_seq` always carries the
//! complete newer state and replicas converge regardless of duplication or
//! order.
//!
//! The entities follow ACP v2's model; v1 agents are upgraded into it by the
//! worker. Kinds ACP leaves open (`Other(String)`) are kept as text.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::{
    AgentTermId, BlobHash, BlockId, CompactionId, DeviceId, FenceEpoch, MessageId, NoticeId,
    PlanId, PromptId, RequestId, Seq, SubagentId, TermId, ToolCallId, TurnId, UnixMillis,
};

/// An event with its sequence numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Persisted {
    /// Assigned when the entity first appeared; fixes its display position.
    pub created_seq: Seq,
    /// Assigned on every write; the incremental sync cursor.
    pub updated_seq: Seq,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Event {
    MessageUpsert(MessageUpsert),
    ToolCallUpsert(ToolCallUpsert),
    PlanUpsert(PlanUpsert),
    TerminalUpsert(TerminalUpsert),
    CompactionUpsert(CompactionUpsert),
    StateUpdate(StateField),
    /// `at`: the host's wall clock when the turn began.
    TurnStarted {
        turn: TurnId,
        at: UnixMillis,
    },
    /// `stop` is `None` when the agent did not say why. `at`: the host's
    /// wall clock when it ended. `elapsed_ms`: how long it ran, by the
    /// worker's monotonic clock; `None` when the worker that started it is
    /// gone, as when a restart ends a turn left running.
    TurnEnded {
        turn: TurnId,
        stop: Option<StopReason>,
        at: UnixMillis,
        elapsed_ms: Option<u64>,
    },
    PromptQueued(PromptQueued),
    /// The queued prompt will never be sent: an abort dropped it. It takes
    /// the prompt's place, so the prompt stays dropped across a restart
    /// and its attachments can be collected.
    PromptDropped(PromptId),
    ApprovalRequested(ApprovalRequested),
    ApprovalResolved(ApprovalResolved),
    SubagentUpdate(SubagentUpdate),
    Notice(Notice),
    BlobRef(BlobRef),
}

/// Identity of the entity an event upserts; unique within a session.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum EventKey {
    Message(MessageId),
    ToolCall(ToolCallId),
    Plan(PlanId),
    Terminal(AgentTermId),
    Compaction(CompactionId),
    State(StateKey),
    TurnStarted(TurnId),
    TurnEnded(TurnId),
    Prompt(PromptId),
    ApprovalRequest(RequestId),
    ApprovalResolution(RequestId),
    Subagent(SubagentId),
    Notice(NoticeId),
    Blob(BlobHash),
}

impl Event {
    #[must_use]
    pub fn key(&self) -> EventKey {
        match self {
            Self::MessageUpsert(m) => EventKey::Message(m.id.clone()),
            Self::ToolCallUpsert(t) => EventKey::ToolCall(t.id.clone()),
            Self::PlanUpsert(p) => EventKey::Plan(p.id.clone()),
            Self::TerminalUpsert(t) => EventKey::Terminal(t.id.clone()),
            Self::CompactionUpsert(c) => EventKey::Compaction(c.id.clone()),
            Self::StateUpdate(field) => EventKey::State(field.key()),
            Self::TurnStarted { turn, .. } => EventKey::TurnStarted(*turn),
            Self::TurnEnded { turn, .. } => EventKey::TurnEnded(*turn),
            Self::PromptQueued(p) => EventKey::Prompt(p.id),
            Self::PromptDropped(id) => EventKey::Prompt(*id),
            Self::ApprovalRequested(a) => EventKey::ApprovalRequest(a.request_id),
            Self::ApprovalResolved(a) => EventKey::ApprovalResolution(a.request_id),
            Self::SubagentUpdate(s) => EventKey::Subagent(s.id.clone()),
            Self::Notice(n) => EventKey::Notice(n.id),
            Self::BlobRef(b) => EventKey::Blob(b.hash),
        }
    }

    /// Every blob the event references; what blob GC must keep.
    #[must_use]
    pub fn blob_hashes(&self) -> Vec<BlobHash> {
        let mut out = Vec::new();
        match self {
            Self::MessageUpsert(MessageUpsert { blocks, .. })
            | Self::PromptQueued(PromptQueued {
                content: blocks, ..
            })
            | Self::CompactionUpsert(CompactionUpsert {
                summary: blocks, ..
            }) => {
                for block in blocks {
                    block.content.blobs(&mut out);
                }
            }
            Self::ToolCallUpsert(t) => {
                for content in &t.content {
                    if let ToolContent::Content(c) = content {
                        c.blobs(&mut out);
                    }
                }
            }
            Self::BlobRef(b) => out.push(b.hash),
            Self::PlanUpsert(_)
            | Self::TerminalUpsert(_)
            | Self::StateUpdate(_)
            | Self::TurnStarted { .. }
            | Self::TurnEnded { .. }
            | Self::PromptDropped(_)
            | Self::ApprovalRequested(_)
            | Self::ApprovalResolved(_)
            | Self::SubagentUpdate(_)
            | Self::Notice(_) => {}
        }
        out
    }
}

// ---------------------------------------------------------------- messages

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MessageUpsert {
    pub id: MessageId,
    pub role: Role,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Role {
    User,
    Agent,
    /// A message this session sent to or received from another session.
    Session {
        from: Option<String>,
        to: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Block {
    pub id: BlockId,
    pub content: BlockContent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum BlockContent {
    Thinking(String),
    Text(String),
    Image(ImageRef),
    Audio(MediaRef),
    ResourceLink(ResourceLink),
    Resource(Resource),
    /// A skill the user invoked, by name.
    Skill(String),
}

impl BlockContent {
    /// The block as plain text names it: its text, or `@name` for a file
    /// or link; nothing for what has no name.
    #[must_use]
    pub fn plain(&self) -> Option<String> {
        match self {
            Self::Text(t) => Some(t.clone()),
            Self::ResourceLink(link) => Some(format!("@{}", link.name)),
            Self::Resource(r) => Some(format!(
                "@{}",
                r.name
                    .as_deref()
                    .unwrap_or_else(|| r.uri.rsplit('/').next().unwrap_or(&r.uri))
            )),
            Self::Skill(name) => Some(format!("/{name}")),
            Self::Thinking(_) | Self::Image(_) | Self::Audio(_) => None,
        }
    }

    /// The streamable text of the block, if it has any.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Thinking(t) | Self::Text(t) => Some(t),
            Self::Image(_)
            | Self::Audio(_)
            | Self::ResourceLink(_)
            | Self::Resource(_)
            | Self::Skill(_) => None,
        }
    }

    /// Adds the blobs this block refers to to `out`.
    pub fn blobs(&self, out: &mut Vec<BlobHash>) {
        match self {
            Self::Image(image) => out.push(image.blob),
            Self::Audio(audio) => out.push(audio.blob),
            Self::Resource(Resource {
                body: ResourceBody::Blob { hash, .. },
                ..
            }) => out.push(*hash),
            Self::Thinking(_)
            | Self::Text(_)
            | Self::ResourceLink(_)
            | Self::Resource(_)
            | Self::Skill(_) => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ImageRef {
    pub blob: BlobHash,
    /// Uncompressed size in bytes: what pulling the blob must yield.
    pub size: u64,
    pub mime: String,
    /// Width and height, when the image could be measured.
    pub pixels: Option<(u32, u32)>,
    /// Where the agent says the image came from.
    pub uri: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MediaRef {
    pub blob: BlobHash,
    /// Uncompressed size in bytes: what pulling the blob must yield.
    pub size: u64,
    pub mime: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ResourceLink {
    pub uri: String,
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
}

/// A resource whose contents the agent or user embedded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Resource {
    pub uri: String,
    /// What a person calls it (`src/a.rs` for a mention); an agent's own
    /// resources have none.
    pub name: Option<String>,
    pub mime: Option<String>,
    pub body: ResourceBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ResourceBody {
    Text(String),
    /// Stored apart; `size` is its uncompressed size in bytes.
    Blob {
        hash: BlobHash,
        size: u64,
    },
}

// ---------------------------------------------------------------- tool calls

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ToolCallUpsert {
    pub id: ToolCallId,
    /// The tool's own name, when the agent gives one.
    pub name: Option<String>,
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolStatus,
    pub locations: Vec<ToolLocation>,
    pub content: Vec<ToolContent>,
    /// The agent's raw input, as JSON text.
    pub raw_input: Option<String>,
    /// The agent's raw output, as JSON text.
    pub raw_output: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
    /// A kind newer than this schema, as the agent named it.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Paused,
    Completed,
    Failed,
    Cancelled,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ToolLocation {
    pub path: String,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ToolContent {
    Content(BlockContent),
    Diff(Diff),
    Terminal(AgentTermId),
    /// The child session the tool runs (a subagent).
    Session(SubagentId),
}

/// File changes, with the patch when the agent gives one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Diff {
    pub changes: Vec<FileChange>,
    pub patch: Option<Patch>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FileChange {
    pub op: FileOp,
    pub path: String,
    pub file_type: Option<FileType>,
    pub mime: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FileOp {
    Add,
    Delete,
    Modify,
    Move { from: String },
    Copy { from: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FileType {
    Text,
    Binary,
    Directory,
    Symlink,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Patch {
    pub format: PatchFormat,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PatchFormat {
    Git,
    Other(String),
}

// ---------------------------------------------------------------- plans

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PlanUpsert {
    pub id: PlanId,
    pub body: PlanBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PlanBody {
    Items(Vec<PlanEntry>),
    Markdown {
        text: String,
        path: Option<String>,
    },
    /// The agent removed the plan.
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PlanEntry {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PlanPriority {
    High,
    Medium,
    Low,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
    Other(String),
}

// ---------------------------------------------------------------- terminals

/// A terminal the agent reports on, with the tail of its output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TerminalUpsert {
    pub id: AgentTermId,
    /// The live terminal behind it, when Collie runs it (ACP v1).
    pub term: Option<TermId>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    /// The last [`TERMINAL_OUTPUT_TAIL`] bytes of output, cut at a
    /// character boundary.
    pub output: String,
    /// Output was cut from the front.
    pub truncated: bool,
    pub exit: Option<TerminalExit>,
}

/// How much terminal output an event carries.
pub const TERMINAL_OUTPUT_TAIL: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct TerminalExit {
    pub code: Option<i64>,
    pub signal: Option<String>,
}

// ---------------------------------------------------------------- compaction

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct CompactionUpsert {
    pub id: CompactionId,
    pub status: CompactionStatus,
    /// The retained summary of the compacted context.
    pub summary: Vec<Block>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CompactionStatus {
    InProgress,
    Completed,
    Failed,
    Cancelled,
    Other(String),
}

// ---------------------------------------------------------------- state

/// One independently versioned piece of session state (last writer wins per
/// field).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum StateField {
    /// The title the agent gave the session.
    Title(String),
    /// The title its user gave it, which [`Titles`] shows over the agent's;
    /// `None` once taken back.
    UserTitle(Option<String>),
    /// What the agent is doing in the foreground.
    Activity(Activity),
    /// Token counts the agent reported for its last turn.
    Usage(Usage),
    /// The context window and what the session cost so far.
    Context(ContextUsage),
    Commands(Vec<SlashCommand>),
    /// Everything the user can configure, modes and models included.
    ConfigOptions(Vec<ConfigOption>),
    /// The agent behind the session and the protocol it speaks.
    Agent(AgentInfo),
    /// The worker's current approval fence.
    FenceEpoch(FenceEpoch),
    /// Why the agent would not reopen the session it is bound to, the
    /// last time it was asked; `None` once it has.
    Unopened(Option<Unopened>),
    /// The session's work landed, or its worktree was discarded: it never
    /// runs again.
    Closed(Closed),
}

/// How a session ended for good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Closed {
    /// Its work is `commit`, in branch (jj: bookmark) `into`.
    Landed { commit: String, into: String },
    /// Its worktree was thrown away; in jj, its change `kept` was kept.
    Discarded { kept: Option<String> },
}

/// The agent refused to reopen the session bound to this one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Unopened {
    /// The agent's words.
    pub why: String,
    /// The agent's session is gone, or the agent cannot reopen sessions
    /// at all: asking again will not help, a new session will. Otherwise
    /// (it wants authentication first) resuming may.
    pub gone: bool,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum StateKey {
    Title,
    UserTitle,
    Activity,
    Usage,
    Context,
    Commands,
    ConfigOptions,
    Agent,
    FenceEpoch,
    Unopened,
    Closed,
}

impl StateField {
    #[must_use]
    pub fn key(&self) -> StateKey {
        match self {
            Self::Title(_) => StateKey::Title,
            Self::UserTitle(_) => StateKey::UserTitle,
            Self::Activity(_) => StateKey::Activity,
            Self::Usage(_) => StateKey::Usage,
            Self::Context(_) => StateKey::Context,
            Self::Commands(_) => StateKey::Commands,
            Self::ConfigOptions(_) => StateKey::ConfigOptions,
            Self::Agent(_) => StateKey::Agent,
            Self::FenceEpoch(_) => StateKey::FenceEpoch,
            Self::Unopened(_) => StateKey::Unopened,
            Self::Closed(_) => StateKey::Closed,
        }
    }
}

/// Most characters a title its user gives a session may have.
pub const TITLE_MOST: usize = 200;

/// A session's two titles: the agent's and its user's. Every client and
/// the host show [`Titles::shown`], so they never disagree on a name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Titles {
    pub agent: Option<String>,
    pub user: Option<String>,
}

impl Titles {
    /// Both titles as a session's state holds them.
    #[must_use]
    pub fn of(state: &std::collections::BTreeMap<StateKey, StateField>) -> Self {
        let mut titles = Self::default();
        for key in [StateKey::Title, StateKey::UserTitle] {
            if let Some(field) = state.get(&key) {
                titles.take(field);
            }
        }
        titles
    }

    /// Takes `field` if it is a title; whether it was.
    pub fn take(&mut self, field: &StateField) -> bool {
        match field {
            StateField::Title(title) => self.agent = Some(title.clone()),
            StateField::UserTitle(title) => self.user.clone_from(title),
            _ => return false,
        }
        true
    }

    /// The user's title if they gave one, else the agent's; trimmed, and
    /// `None` when neither says anything.
    #[must_use]
    pub fn shown(&self) -> Option<&str> {
        [&self.user, &self.agent]
            .into_iter()
            .flatten()
            .map(|t| t.trim())
            .find(|t| !t.is_empty())
    }
}

/// What a user typed as a session's title, as it is kept: trimmed, `None`
/// to take it back (nothing typed).
///
/// # Errors
/// It spans lines, holds control characters, or is longer than
/// [`TITLE_MOST`] characters: said as such.
pub fn user_title(typed: &str) -> Result<Option<String>, String> {
    let title = typed.trim();
    if title.is_empty() {
        return Ok(None);
    }
    if title.chars().any(char::is_control) {
        return Err("a title is one line, without control characters".to_owned());
    }
    let count = title.chars().count();
    if count > TITLE_MOST {
        return Err(format!(
            "a title has at most {TITLE_MOST} characters; this has {count}"
        ));
    }
    Ok(Some(title.to_owned()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Activity {
    Running,
    Idle {
        stop: Option<StopReason>,
    },
    /// Foreground work waits for the user (an approval, say).
    RequiresAction,
    /// The agent cannot tell.
    Unknown,
    /// A state newer than this schema, as the agent named it.
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Usage {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thought_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
    pub cost: Option<Cost>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Cost {
    /// Millionths of `currency`.
    pub micros: i64,
    pub currency: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub kind: CommandKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum CommandKind {
    /// Takes free text after the name; the hint says what.
    Command {
        input_hint: Option<String>,
    },
    Skill {
        path: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub category: Option<ConfigCategory>,
    pub kind: ConfigKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ConfigCategory {
    Mode,
    Model,
    ModelConfig,
    Speed,
    ThoughtLevel,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ConfigKind {
    Select {
        current: String,
        groups: Vec<ConfigGroup>,
    },
    Boolean(bool),
}

/// Choices, grouped as the agent groups them (one unnamed group if not).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ConfigGroup {
    pub id: Option<String>,
    pub name: Option<String>,
    pub choices: Vec<ConfigChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct AgentInfo {
    pub name: String,
    pub title: Option<String>,
    pub version: String,
    /// The ACP protocol version negotiated with it.
    pub protocol: u16,
    /// What its prompts may hold besides text and links.
    pub prompt: PromptSupport,
}

/// What an agent takes in a prompt besides text and resource links, which
/// every ACP agent must take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PromptSupport {
    pub image: bool,
    pub audio: bool,
    /// Files' contents embedded in the prompt.
    pub embedded: bool,
}

// ---------------------------------------------------------------- turns

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    /// The turn failed; the agent's message, if any.
    Error(Option<String>),
    Other(String),
}

/// A prompt waiting for `turn_target`; obsolete once that turn has ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PromptQueued {
    pub id: PromptId,
    pub turn_target: TurnId,
    pub content: Vec<Block>,
}

// ---------------------------------------------------------------- approvals

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalRequested {
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub context: ApprovalContext,
}

/// What the user is asked, decoupled from the tool call it may refer to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalContext {
    pub tool_call: Option<ToolCallId>,
    /// A command the agent wants to run, when that is the question.
    pub command: Option<CommandSubject>,
    pub title: String,
    pub summary: Option<String>,
    pub options: Vec<ApprovalOption>,
    pub expires_at: UnixMillis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct CommandSubject {
    pub command: String,
    pub cwd: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub kind: ApprovalKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ApprovalKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalResolved {
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    /// `None` when no device answered: the agent withdrew the question or
    /// its turn ended first.
    pub by_device: Option<DeviceId>,
    pub decision: Decision,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Decision {
    /// The ID of the chosen [`ApprovalOption`].
    Selected(String),
    Cancelled,
}

// ---------------------------------------------------------------- subagents

/// A child session the agent runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SubagentUpdate {
    pub id: SubagentId,
    pub title: Option<String>,
    pub description: Option<String>,
    pub activity: Option<Activity>,
    pub cwd: Option<String>,
}

// ---------------------------------------------------------------- notices

/// Information for the user beside the conversation: the agent's notices,
/// and what the worker could not map from the agent's protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Notice {
    pub id: NoticeId,
    pub severity: Severity,
    pub title: String,
    pub description: Option<String>,
    pub source: NoticeSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Severity {
    Info,
    Warning,
    Error,
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum NoticeSource {
    Agent,
    /// A message the worker had no mapping for, as JSON text. Never
    /// dropped silently.
    AdapterGap {
        raw: String,
    },
}

// ---------------------------------------------------------------- blobs

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct BlobRef {
    pub hash: BlobHash,
    /// Uncompressed size: the hard limit when pulling the blob.
    pub size: u64,
    pub mime: String,
    pub preview: Option<String>,
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn the_users_title_wins_and_taking_it_back_shows_the_agents() {
        let mut titles = Titles::default();
        assert_eq!(titles.shown(), None);
        assert!(titles.take(&StateField::Title("  agent's  ".into())));
        assert_eq!(titles.shown(), Some("agent's"));
        titles.take(&StateField::UserTitle(Some("mine".into())));
        assert_eq!(titles.shown(), Some("mine"));
        titles.take(&StateField::Title("renamed by the agent".into()));
        assert_eq!(titles.shown(), Some("mine"));
        titles.take(&StateField::UserTitle(None));
        assert_eq!(titles.shown(), Some("renamed by the agent"));
        assert!(!titles.take(&StateField::FenceEpoch(FenceEpoch(1))));
        let state = [
            StateField::Title("a".into()),
            StateField::UserTitle(Some("b".into())),
        ]
        .into_iter()
        .map(|f| (f.key(), f))
        .collect();
        assert_eq!(Titles::of(&state).shown(), Some("b"));
    }

    #[test]
    fn a_typed_title_is_one_trimmed_line_or_nothing() {
        assert_eq!(user_title("  x  "), Ok(Some("x".into())));
        assert_eq!(user_title(" \t "), Ok(None));
        assert!(user_title("a\nb").is_err());
        assert!(user_title(&"字".repeat(TITLE_MOST)).is_ok());
        let long = user_title(&"字".repeat(TITLE_MOST + 1)).unwrap_err();
        assert!(long.contains("201"), "{long}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(byte: u8) -> BlockContent {
        BlockContent::Image(ImageRef {
            blob: BlobHash([byte; 32]),
            size: 1,
            mime: "image/png".to_owned(),
            pixels: Some((1, 1)),
            uri: None,
        })
    }

    fn blocks(byte: u8) -> Vec<Block> {
        vec![
            Block {
                id: BlockId(0),
                content: BlockContent::Text("caption".to_owned()),
            },
            Block {
                id: BlockId(1),
                content: image(byte),
            },
        ]
    }

    #[test]
    fn blob_hashes_cover_every_blob_reference() {
        let message = Event::MessageUpsert(MessageUpsert {
            id: MessageId("m".to_owned()),
            role: Role::User,
            blocks: blocks(1),
        });
        let prompt = Event::PromptQueued(PromptQueued {
            id: PromptId([0; 16]),
            turn_target: TurnId(1),
            content: blocks(2),
        });
        let tool = Event::ToolCallUpsert(ToolCallUpsert {
            id: ToolCallId("t".to_owned()),
            name: None,
            title: "screenshot".to_owned(),
            kind: ToolKind::Read,
            status: ToolStatus::Completed,
            locations: Vec::new(),
            content: vec![
                ToolContent::Content(BlockContent::Text("x".to_owned())),
                ToolContent::Content(image(3)),
            ],
            raw_input: None,
            raw_output: None,
        });
        let blob = Event::BlobRef(BlobRef {
            hash: BlobHash([4; 32]),
            size: 1,
            mime: "text/plain".to_owned(),
            preview: None,
        });
        let compaction = Event::CompactionUpsert(CompactionUpsert {
            id: CompactionId("c".to_owned()),
            status: CompactionStatus::Completed,
            summary: vec![Block {
                id: BlockId(0),
                content: BlockContent::Resource(Resource {
                    uri: "file:///a".to_owned(),
                    name: None,
                    mime: None,
                    body: ResourceBody::Blob {
                        hash: BlobHash([5; 32]),
                        size: 1,
                    },
                }),
            }],
            error: None,
        });
        let audio = Event::MessageUpsert(MessageUpsert {
            id: MessageId("a".to_owned()),
            role: Role::Agent,
            blocks: vec![Block {
                id: BlockId(0),
                content: BlockContent::Audio(MediaRef {
                    blob: BlobHash([6; 32]),
                    size: 1,
                    mime: "audio/wav".to_owned(),
                }),
            }],
        });
        for (event, byte) in [
            (message, 1),
            (prompt, 2),
            (tool, 3),
            (blob, 4),
            (compaction, 5),
            (audio, 6),
        ] {
            assert_eq!(event.blob_hashes(), vec![BlobHash([byte; 32])], "{event:?}");
        }
        assert_eq!(
            Event::TurnStarted {
                turn: TurnId(1),
                at: UnixMillis(0),
            }
            .blob_hashes(),
            Vec::new()
        );
    }
}
