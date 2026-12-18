//! `CanonicalEvent` (design §6): what an agent reports, in ACP v2's terms,
//! as patches to entities. A field left `None` is unchanged; nothing ever
//! overwrites a whole entity with a partial one. Both protocol adapters
//! produce these, and only these, so a v1 agent and a v2 agent saying the
//! same thing fold into the same state.

use core_schema::event::{
    Activity, ApprovalKind, BlockContent, CommandSubject, CompactionStatus, PlanBody, Role,
    Severity, StateField, ToolContent, ToolKind, ToolLocation, ToolStatus,
};
use core_schema::ids::{
    AgentTermId, CompactionId, MessageId, PlanId, SubagentId, TermId, ToolCallId, TurnId,
};

/// The adapter's handle for a permission request it holds open; given back
/// with the decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentApproval(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Canonical {
    /// One streamed piece of a message: text joins the message's last
    /// block of the same kind, anything else starts a block. Thought text
    /// arrives as [`BlockContent::Thinking`].
    MessageChunk {
        id: MessageId,
        role: Role,
        content: BlockContent,
    },
    /// The whole of a message, replacing what it had; `None` only
    /// establishes the message (and so its place).
    MessageContent {
        id: MessageId,
        role: Role,
        blocks: Option<Vec<BlockContent>>,
    },
    ToolCall(ToolCallPatch),
    /// One more piece of a tool call's content.
    ToolContentChunk {
        id: ToolCallId,
        content: ToolContent,
    },
    Plan {
        id: PlanId,
        body: PlanBody,
    },
    Terminal(TerminalPatch),
    TerminalOutput {
        id: AgentTermId,
        data: Vec<u8>,
    },
    Compaction(CompactionPatch),
    CompactionChunk {
        id: CompactionId,
        content: BlockContent,
    },
    /// Title, usage, context, commands or config options.
    State(StateField),
    /// The agent's foreground state; its transitions delimit turns.
    Activity(Activity),
    Approval(ApprovalPatch),
    /// The agent no longer waits for the answer.
    ApprovalWithdrawn(AgentApproval),
    /// The agent refused to start the work of turn `turn`: it ends that
    /// turn, if it is still the one running, and no other.
    TurnFailed {
        message: String,
        turn: TurnId,
    },
    Subagent(SubagentPatch),
    Notice {
        severity: Severity,
        title: String,
        description: Option<String>,
    },
    /// What the adapter had no mapping for, as JSON text.
    Gap {
        raw: String,
    },
}

/// The kinds of message an agent numbers apart (ACP v2 says so; a v1
/// agent's IDs are unique across them, so keeping them apart changes
/// nothing there). What an agent thinks is a message of its own, of
/// thinking blocks, in both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MessageKind {
    User,
    Agent,
    Thought,
    /// One session's message to another.
    Session,
}

impl MessageKind {
    /// The message ID for the agent's `id` of this kind.
    #[must_use]
    pub fn id(self, id: &str) -> String {
        let tag = match self {
            Self::User => "u",
            Self::Agent => "a",
            Self::Thought => "t",
            Self::Session => "s",
        };
        format!("{tag}:{id}")
    }
}

/// `Some(None)` clears a field that can be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallPatch {
    pub id: ToolCallId,
    /// The agent announced the call as new (ACP v1's `tool_call`), not an
    /// update of one: an ID a turn before had is then reused.
    pub announced: bool,
    pub name: Option<Option<String>>,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolStatus>,
    pub locations: Option<Vec<ToolLocation>>,
    pub content: Option<Vec<ToolContent>>,
    pub raw_input: Option<Option<String>>,
    pub raw_output: Option<Option<String>>,
}

impl ToolCallPatch {
    #[must_use]
    pub fn new(id: ToolCallId) -> Self {
        Self {
            id,
            announced: false,
            name: None,
            title: None,
            kind: None,
            status: None,
            locations: None,
            content: None,
            raw_input: None,
            raw_output: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalPatch {
    pub id: AgentTermId,
    /// The live terminal behind it, when Collie runs it.
    pub term: Option<Option<TermId>>,
    pub command: Option<Option<String>>,
    pub cwd: Option<Option<String>>,
    /// The whole output so far, replacing what was known.
    pub output: Option<Vec<u8>>,
    pub exit: Option<Option<core_schema::event::TerminalExit>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionPatch {
    pub id: CompactionId,
    pub status: Option<CompactionStatus>,
    pub summary: Option<Vec<BlockContent>>,
    pub error: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentPatch {
    pub id: SubagentId,
    pub title: Option<Option<String>>,
    pub description: Option<Option<String>>,
    pub activity: Option<Option<Activity>>,
    pub cwd: Option<Option<String>>,
}

/// A permission request. The tool call it concerns may come with it, as
/// a patch applied before the request is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalPatch {
    pub handle: AgentApproval,
    /// Applied before the question is asked.
    pub tool: Option<ToolCallPatch>,
    /// The tool call the question is about, when there is one.
    pub tool_call: Option<ToolCallId>,
    pub command: Option<CommandSubject>,
    pub title: String,
    pub summary: Option<String>,
    pub options: Vec<ApprovalChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalChoice {
    pub id: String,
    pub label: String,
    pub kind: ApprovalKind,
}
