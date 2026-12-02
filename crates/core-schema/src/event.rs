//! Persisted session events (design §1).
//!
//! Every event is a materialized upsert of one entity, named by
//! [`Event::key`]. The session's only writer (its acp-worker) folds agent
//! patches into these entities, so a later `updated_seq` always carries the
//! complete newer state and replicas converge regardless of duplication or
//! order.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::ids::{
    BlobHash, BlockId, DeviceId, FenceEpoch, MessageId, PromptId, RequestId, Seq, SubagentId,
    TermId, ToolCallId, TurnId, UnixMillis,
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
    StateUpdate(StateField),
    TurnStarted { turn: TurnId },
    TurnEnded { turn: TurnId, stop: StopReason },
    PromptQueued(PromptQueued),
    ApprovalRequested(ApprovalRequested),
    ApprovalResolved(ApprovalResolved),
    SubagentUpdate(SubagentUpdate),
    BlobRef(BlobRef),
}

/// Identity of the entity an event upserts; unique within a session.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum EventKey {
    Message(MessageId),
    ToolCall(ToolCallId),
    Plan,
    State(StateKey),
    TurnStarted(TurnId),
    TurnEnded(TurnId),
    Prompt(PromptId),
    ApprovalRequest(RequestId),
    ApprovalResolution(RequestId),
    Subagent(SubagentId),
    Blob(BlobHash),
}

impl Event {
    #[must_use]
    pub fn key(&self) -> EventKey {
        match self {
            Self::MessageUpsert(m) => EventKey::Message(m.id.clone()),
            Self::ToolCallUpsert(t) => EventKey::ToolCall(t.id.clone()),
            Self::PlanUpsert(_) => EventKey::Plan,
            Self::StateUpdate(field) => EventKey::State(field.key()),
            Self::TurnStarted { turn } => EventKey::TurnStarted(*turn),
            Self::TurnEnded { turn, .. } => EventKey::TurnEnded(*turn),
            Self::PromptQueued(p) => EventKey::Prompt(p.id),
            Self::ApprovalRequested(a) => EventKey::ApprovalRequest(a.request_id),
            Self::ApprovalResolved(a) => EventKey::ApprovalResolution(a.request_id),
            Self::SubagentUpdate(s) => EventKey::Subagent(s.id.clone()),
            Self::BlobRef(b) => EventKey::Blob(b.hash),
        }
    }

    /// Every blob the event references; what blob GC must keep.
    #[must_use]
    pub fn blob_hashes(&self) -> Vec<BlobHash> {
        match self {
            Self::MessageUpsert(MessageUpsert { blocks, .. })
            | Self::PromptQueued(PromptQueued {
                content: blocks, ..
            }) => blocks
                .iter()
                .filter_map(|b| match &b.content {
                    BlockContent::Image(image) => Some(image.blob),
                    _ => None,
                })
                .collect(),
            Self::ToolCallUpsert(t) => t
                .content
                .iter()
                .filter_map(|c| match c {
                    ToolContent::Image(image) => Some(image.blob),
                    _ => None,
                })
                .collect(),
            Self::BlobRef(b) => vec![b.hash],
            Self::PlanUpsert(_)
            | Self::StateUpdate(_)
            | Self::TurnStarted { .. }
            | Self::TurnEnded { .. }
            | Self::ApprovalRequested(_)
            | Self::ApprovalResolved(_)
            | Self::SubagentUpdate(_) => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct MessageUpsert {
    pub id: MessageId,
    pub role: Role,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Role {
    User,
    Agent,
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
    Code { language: String, text: String },
    Image(ImageRef),
}

impl BlockContent {
    /// The streamable text of the block, if it has any.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Thinking(t) | Self::Text(t) | Self::Code { text: t, .. } => Some(t),
            Self::Image(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ImageRef {
    pub blob: BlobHash,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ToolCallUpsert {
    pub id: ToolCallId,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ToolLocation {
    pub path: String,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ToolContent {
    Text(String),
    Diff {
        path: String,
        old_text: Option<String>,
        new_text: String,
    },
    Terminal(TermId),
    Image(ImageRef),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PlanUpsert {
    pub entries: Vec<PlanEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PlanEntry {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PlanPriority {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

/// One independently versioned piece of session state (last writer wins per
/// field).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum StateField {
    Mode(String),
    Model(String),
    Title(String),
    Usage(Usage),
    Commands(Vec<SlashCommand>),
    Config {
        id: String,
        value: String,
    },
    /// The worker's current approval fence.
    FenceEpoch(FenceEpoch),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum StateKey {
    Mode,
    Model,
    Title,
    Usage,
    Commands,
    Config(String),
    FenceEpoch,
}

impl StateField {
    #[must_use]
    pub fn key(&self) -> StateKey {
        match self {
            Self::Mode(_) => StateKey::Mode,
            Self::Model(_) => StateKey::Model,
            Self::Title(_) => StateKey::Title,
            Self::Usage(_) => StateKey::Usage,
            Self::Commands(_) => StateKey::Commands,
            Self::Config { id, .. } => StateKey::Config(id.clone()),
            Self::FenceEpoch(_) => StateKey::FenceEpoch,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub context_used: u64,
    pub context_size: u64,
    /// Cost in millionths of the agent's currency unit, when it reports one.
    pub cost_micros: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

/// A prompt waiting for `turn_target`; obsolete once that turn has ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct PromptQueued {
    pub id: PromptId,
    pub turn_target: TurnId,
    pub content: Vec<Block>,
}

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
    pub title: String,
    pub summary: String,
    pub options: Vec<ApprovalOption>,
    pub expires_at: UnixMillis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub kind: ApprovalKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ApprovalKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct ApprovalResolved {
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub by_device: DeviceId,
    pub decision: Decision,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Decision {
    /// The ID of the chosen [`ApprovalOption`].
    Selected(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct SubagentUpdate {
    pub id: SubagentId,
    pub parent_tool_call: Option<ToolCallId>,
    pub title: String,
    pub status: SubagentStatus,
    pub summary: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct BlobRef {
    pub hash: BlobHash,
    /// Uncompressed size: the hard limit when pulling the blob.
    pub size: u64,
    pub mime: String,
    pub preview: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(byte: u8) -> ImageRef {
        ImageRef {
            blob: BlobHash([byte; 32]),
            mime: "image/png".to_owned(),
            width: 1,
            height: 1,
        }
    }

    fn blocks(byte: u8) -> Vec<Block> {
        vec![
            Block {
                id: BlockId(0),
                content: BlockContent::Text("caption".to_owned()),
            },
            Block {
                id: BlockId(1),
                content: BlockContent::Image(image(byte)),
            },
        ]
    }

    #[test]
    fn blob_hashes_cover_every_image_and_blob_reference() {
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
            title: "screenshot".to_owned(),
            kind: ToolKind::Read,
            status: ToolStatus::Completed,
            locations: Vec::new(),
            content: vec![
                ToolContent::Text("x".to_owned()),
                ToolContent::Image(image(3)),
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
        for (event, byte) in [(message, 1), (prompt, 2), (tool, 3), (blob, 4)] {
            assert_eq!(event.blob_hashes(), vec![BlobHash([byte; 32])], "{event:?}");
        }
        assert_eq!(
            Event::TurnStarted { turn: TurnId(1) }.blob_hashes(),
            Vec::new()
        );
    }
}
