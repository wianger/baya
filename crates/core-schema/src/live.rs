//! Ch1-Live frames: the persisted tail of subscribed sessions plus transient
//! in-flight text that is never stored.
//!
//! A client watches a live session from the last `updated_seq` its mirror
//! holds: the events after it come first, then [`LiveDown::CaughtUp`],
//! then everything as it happens. History of a session that is not live
//! comes from Bulk. Watching again resynchronizes, with a fresh
//! [`LiveSnapshot`] of the message in flight.
//!
//! Each watch is numbered by the client, and everything sent for it
//! carries that number: what is still on its way for a watch replaced or
//! ended is told from what is for the one that followed it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::{Block, Persisted};
use crate::ids::{BlockId, MessageId, Seq, SessionId};

/// What a client sends on Ch1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum LiveUp {
    /// Replaces any earlier watch of the session; `watch` numbers it.
    Watch {
        session: SessionId,
        after: Seq,
        watch: u32,
    },
    Unwatch {
        session: SessionId,
    },
}

/// What a host sends on Ch1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum LiveDown {
    Frame(Box<LiveFrame>),
    /// Every event up to `seq` was sent; live ones follow.
    CaughtUp {
        session: SessionId,
        watch: u32,
        seq: Seq,
    },
    /// The watch ended, for the reason `ending` gives. Nothing more comes
    /// for it until it is watched again.
    Ended {
        session: SessionId,
        watch: u32,
        ending: Ending,
    },
}

/// Why a watch ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Ending {
    /// Nothing runs the session now: its worker is not live, or went.
    Stopped,
    /// The watch failed while the worker still runs (`why`): watching
    /// again may well work.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct LiveFrame {
    pub session: SessionId,
    /// The watch it is for.
    pub watch: u32,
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
}
