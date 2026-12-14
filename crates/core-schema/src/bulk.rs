//! Bulk frames (design §4, §5): cold history pages, terminal history and
//! blobs, on the link's bulk connection, so a large transfer never delays
//! Ch0 or Ch2.
//!
//! Answers carry their request's `id` and need not come in order: a page
//! of a session's log ([`BulkBody::Page`]) or of a terminal's history
//! ([`BulkBody::Rows`], [`BulkBody::RowsRefused`]) goes out at once, even
//! between the chunks of blobs and patches being sent, which share the
//! connection chunk by chunk and end with [`BulkBody::BlobEnd`],
//! [`BulkBody::PatchEnd`] or [`BulkBody::FileEnd`]. An upload's chunks
//! follow its [`BulkUp::Put`] with nothing between them; it is answered
//! with [`BulkBody::Stored`]. A terminal image goes as PNG chunks ending
//! with [`BulkBody::ImageEnd`], or is [`BulkBody::ImageRefused`]. Anything
//! else that cannot be had is [`BulkBody::Failed`].

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::Persisted;
use crate::ids::{BlobHash, ImageKey, Seq, SessionId, TermId};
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
/// The most of a text file one [`BulkUp::File`] sends: a window of its
/// lines, cut where a character ends.
pub const MAX_FILE_TEXT: usize = 2 << 20;
/// The largest image [`BulkUp::File`] sends whole; a larger one is
/// described, as a binary is.
pub const MAX_FILE_IMAGE: u64 = 16 << 20;
/// The longest side of a terminal image either end takes.
pub const MAX_IMAGE_SIDE: u32 = 16_384;
/// The most pixels a terminal image may have, whatever its format (twice
/// a 4K picture); a larger one is [`ImageRefused::TooLarge`]. Host and
/// phone hold images to the same size, never to bytes, which differ by
/// format.
pub const MAX_IMAGE_PIXELS: u64 = 1 << 24;
/// The most a terminal image's PNG may take: a PNG is at most a little
/// larger than its pixels as RGBA.
pub const MAX_IMAGE_PNG: u64 = MAX_IMAGE_PIXELS * 4 + MAX_IMAGE_PIXELS / 2;

/// Whether a terminal image `width`×`height` is taken, by host and phone.
#[must_use]
pub const fn image_fits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_IMAGE_SIDE
        && height <= MAX_IMAGE_SIDE
        && width as u64 * height as u64 <= MAX_IMAGE_PIXELS
}

/// The most a PNG of a `width`×`height` image may take: what a phone
/// lets come before it stops a fetch.
#[must_use]
pub const fn image_png_bound(width: u32, height: u32) -> u64 {
    let pixels = width as u64 * height as u64;
    pixels * 4 + pixels / 2 + (64 << 10)
}

/// Why a terminal image is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum ImageRefused {
    /// The terminal no longer has it, nor the host a copy: asking again
    /// will not help while the key stays the same.
    Gone,
    /// Past [`image_fits`].
    TooLarge,
}

/// A file a viewer reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FileSource {
    /// `path` under the session's root `root` (0 its workspace).
    Workspace {
        session: SessionId,
        root: u8,
        path: String,
    },
    /// Any path of the host its user can read: what agents name lies
    /// anywhere, toolchains and temporary files included.
    Absolute { path: String },
    /// `path` as it is in `at`, a state of the session's changes (a
    /// [`ChangesPage`]'s `base` or `at`): what was reviewed, which outlives
    /// a worktree landed or discarded while it is kept.
    ///
    /// [`ChangesPage`]: crate::control::ChangesPage
    Revision {
        session: SessionId,
        at: String,
        path: String,
    },
}

/// What a file read with [`BulkUp::File`] turned out to be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FileKind {
    /// UTF-8 text: the chunks are a window of its lines.
    Text,
    /// An image of at most [`MAX_FILE_IMAGE`] bytes: the chunks are all of
    /// it.
    Image { mime: String },
    /// Anything else, or an image too large: nothing of it is sent.
    Binary { mime: Option<String> },
}

/// How a file read went, after its chunks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct FileEnd {
    pub kind: FileKind,
    /// The whole file's bytes, when known: a revision's is known only when
    /// read to its end.
    pub size: Option<u64>,
    /// The line (from 1) the text sent starts at: past 1 when the line
    /// asked for lies beyond [`MAX_FILE_TEXT`] from the file's start.
    pub first_line: u32,
    /// The text sent stops before the file ends.
    pub cut: bool,
    /// The file changed while it was read: what came may mix two versions.
    pub changed: bool,
}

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
    /// A file, for a viewer: its chunks, then [`BulkBody::FileEnd`]. A text
    /// file sends at most [`MAX_FILE_TEXT`] of it: from its start, or, when
    /// line `around` lies past that, a window holding that line. Devices,
    /// sockets and pipes are refused before they are opened.
    File {
        id: u32,
        source: FileSource,
        around: Option<u32>,
    },
    /// The image a terminal's draw list names `key`, as a PNG.
    TermImage {
        id: u32,
        term: TermId,
        key: ImageKey,
    },
    /// Stops sending blob, patch, file or image `id`; nothing more comes
    /// for it. A request already answered, or not one of those, is not
    /// affected.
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
    /// A file's last.
    FileEnd(FileEnd),
    /// A terminal image's last chunk went.
    ImageEnd,
    ImageRefused(ImageRefused),
    Stored(BlobHash),
    Rows(TermRows),
    RowsRefused(RowsRefused),
    Failed(String),
}
