//! Bulk frames (design §4): cold history pages and blobs, one request
//! after another on the link's bulk connection, so a large transfer never
//! delays Ch0 or Ch2.
//!
//! Each request is answered in order: a [`BulkBody::Page`], the chunks of
//! a blob ending with [`BulkBody::BlobEnd`], [`BulkBody::Stored`] or
//! [`BulkBody::Failed`].

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::Persisted;
use crate::ids::{BlobHash, Seq, SessionId};

/// The most bytes of one [`BulkBody::Chunk`] or [`BulkUp::PutChunk`].
pub const CHUNK: usize = 1 << 20;
/// The most events one page holds, whatever `limit` a client asks for.
pub const MAX_PAGE: u32 = 4096;
/// A page stops growing once its events take this much, `limit` or not.
pub const PAGE_BYTES: usize = 4 << 20;
/// The largest blob a client may store with [`BulkUp::Put`]: an
/// attachment. Announcing more breaks the protocol.
pub const MAX_UPLOAD: u64 = 32 << 20;

/// What a client sends on Bulk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum BulkUp {
    /// The session's events with `updated_seq > after`, ascending, at most
    /// `limit` of them.
    Sync {
        id: u32,
        session: SessionId,
        after: Seq,
        limit: u32,
    },
    /// A blob's bytes, uncompressed. `size` is what the reference says it
    /// is: the host refuses a blob of any other size.
    Blob {
        id: u32,
        hash: BlobHash,
        size: u64,
    },
    /// Starts storing a blob of `size` bytes; its chunks follow, and the
    /// last answers with [`BulkBody::Stored`].
    Put {
        id: u32,
        mime: String,
        size: u64,
    },
    PutChunk {
        id: u32,
        bytes: Vec<u8>,
    },
}

/// What a host sends on Bulk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct BulkDown {
    pub id: u32,
    pub body: BulkBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum BulkBody {
    Page {
        events: Vec<Persisted>,
        /// More events follow `events`' last `updated_seq`.
        more: bool,
    },
    Chunk(Vec<u8>),
    BlobEnd,
    Stored(BlobHash),
    Failed(String),
}
