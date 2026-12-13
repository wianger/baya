//! Bulk frames (design §4, §5): cold history pages, terminal history and
//! blobs, on the link's bulk connection, so a large transfer never delays
//! Ch0 or Ch2.
//!
//! Answers carry their request's `id` and need not come in order: a page
//! of a session's log ([`BulkBody::Page`]) or of a terminal's history
//! ([`BulkBody::Rows`], [`BulkBody::RowsRefused`]) goes out at once, even
//! between the chunks of blobs and patches being sent, which share the
//! connection chunk by chunk and end with [`BulkBody::BlobEnd`] or
//! [`BulkBody::PatchEnd`]. An upload's chunks
//! follow its [`BulkUp::Put`] with nothing between them; it is answered
//! with [`BulkBody::Stored`]. Anything that cannot be had is
//! [`BulkBody::Failed`].

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::Persisted;
use crate::ids::{BlobHash, Seq, SessionId, TermId};
use crate::term::{RowId, RowsRefused, TermRows};

/// The most bytes of one [`BulkBody::Chunk`] or [`BulkUp::PutChunk`].
pub const CHUNK: usize = 1 << 20;
/// The most events one page holds, whatever `limit` a client asks for.
pub const MAX_PAGE: u32 = 4096;
/// A page stops growing once its events take this much, `limit` or not.
pub const PAGE_BYTES: usize = 4 << 20;
/// The largest blob a client may store with [`BulkUp::Put`]: an
/// attachment. Announcing more breaks the protocol.
pub const MAX_UPLOAD: u64 = 32 << 20;
/// The most bytes of one file's patch ([`BulkUp::Patch`]).
pub const MAX_PATCH: usize = 4 << 20;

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
    /// Up to `count` rows of a terminal's history from `from`, numbered in
    /// `generation`: what fits in one [`TermRows`] page.
    Rows {
        id: u32,
        term: TermId,
        generation: u64,
        from: RowId,
        count: u16,
    },
    /// The patch of one file of a session's changes ([`ChangesPage`]): from
    /// its base to `at`, the file at `path`, with `from` where it was
    /// renamed or copied from. Sent in chunks as a blob is, cut at
    /// [`MAX_PATCH`] bytes, and ended with [`BulkBody::PatchEnd`].
    ///
    /// [`ChangesPage`]: crate::control::ChangesPage
    Patch {
        id: u32,
        session: SessionId,
        at: String,
        path: String,
        from: Option<String>,
    },
    /// Stops sending blob or patch `id`; nothing more comes for it. A request
    /// already answered, or not a blob's, is not affected.
    Cancel {
        id: u32,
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
    /// A patch's last; `cut` when it went past [`MAX_PATCH`].
    PatchEnd {
        cut: bool,
    },
    Stored(BlobHash),
    Rows(TermRows),
    RowsRefused(RowsRefused),
    Failed(String),
}
