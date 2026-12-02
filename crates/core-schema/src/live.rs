//! Ch1-Live frames: the persisted tail of subscribed sessions plus transient
//! in-flight text that is never stored.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::{Block, Persisted};
use crate::ids::{BlockId, MessageId, Seq, SessionId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct LiveFrame {
    pub session: SessionId,
    pub body: LiveBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum LiveBody {
    Event(Persisted),
    Snapshot(LiveSnapshot),
    Delta(LiveDelta),
}

/// The in-memory state of one streaming message, sent on subscribe and
/// whenever a receiver asks to resynchronize.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct LiveSnapshot {
    pub message_id: MessageId,
    pub blocks: Vec<Block>,
    pub as_of_seq: Seq,
}

/// Appends `text` to a block that is exactly `byte_offset` bytes long.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct LiveDelta {
    pub message_id: MessageId,
    pub block_id: BlockId,
    /// Kind of the block, used when this delta opens it.
    pub kind: LiveBlockKind,
    pub byte_offset: u32,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum LiveBlockKind {
    Thinking,
    Text,
    Code { language: String },
}
