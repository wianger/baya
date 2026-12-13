//! A session's files as the phone's picker finds them, and a draft's
//! mentions as the prompt's parts (polish G-4).

use core_schema::bulk::{FileEnd, FileKind};
use core_schema::control::FilesFound;
use core_schema::event::BlockContent;
use core_schema::prompt::{FileRef, Part};

/// A file a mention names.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FileRefArg {
    /// `path` under the session's root `root` (0 its workspace).
    Workspace { root: u8, path: String },
    /// An absolute path of the host.
    Absolute { path: String },
}

/// A mention in a draft: the text from `start` to `end` (UTF-16 code
/// units, as the composer counts) stands for `file`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MentionArg {
    pub start: u32,
    pub end: u32,
    pub file: FileRefArg,
}

/// What a picker's query found.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FilesView {
    /// What names each root, the workspace first.
    pub roots: Vec<String>,
    pub hits: Vec<FileHitView>,
    /// Every root was listed whole.
    pub complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FileHitView {
    pub root: u8,
    pub path: String,
    pub dir: bool,
    /// The matched characters of `path`, as UTF-16 code units, ascending.
    pub matched: Vec<u32>,
}

pub(crate) fn files_view(found: FilesFound) -> FilesView {
    FilesView {
        roots: found.roots,
        hits: found
            .hits
            .into_iter()
            .map(|h| FileHitView {
                matched: utf16_positions(&h.path, &h.matched),
                root: h.root,
                path: h.path,
                dir: h.dir,
            })
            .collect(),
        complete: found.complete,
    }
}

/// Unicode scalar indices of `text` as UTF-16 code unit indices, one per
/// code unit of each character (a character outside the BMP is two).
fn utf16_positions(text: &str, scalars: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(scalars.len());
    let mut wanted = scalars.iter().peekable();
    let mut unit = 0u32;
    for (index, c) in (0u32..).zip(text.chars()) {
        let width = u32::try_from(c.len_utf16()).unwrap_or(1);
        if wanted.peek() == Some(&&index) {
            wanted.next();
            out.extend(unit..unit + width);
        }
        unit += width;
    }
    out
}

/// A draft's text as parts: the text between mentions as it is, each
/// mention's span as the file it stands for.
///
/// # Errors
/// A mention outside the text, overlapping another, or not on character
/// boundaries.
pub(crate) fn draft_parts(text: &str, mentions: Vec<MentionArg>) -> Result<Vec<Part>, String> {
    // UTF-16 offsets to byte offsets, at every character boundary.
    let mut bytes_at = std::collections::BTreeMap::new();
    let mut unit = 0u32;
    for (byte, c) in text.char_indices() {
        bytes_at.insert(unit, byte);
        unit += u32::try_from(c.len_utf16()).unwrap_or(1);
    }
    bytes_at.insert(unit, text.len());
    let mut mentions = mentions;
    mentions.sort_by_key(|m| m.start);
    let mut parts = Vec::new();
    let mut from = 0;
    for m in mentions {
        let (Some(&start), Some(&end)) = (bytes_at.get(&m.start), bytes_at.get(&m.end)) else {
            return Err(format!(
                "a mention at {}..{} is not on the text's characters",
                m.start, m.end
            ));
        };
        if start < from || end <= start {
            return Err(format!(
                "a mention at {}..{} overlaps another or is empty",
                m.start, m.end
            ));
        }
        if start > from {
            parts.push(Part::Block(BlockContent::Text(
                text[from..start].to_owned(),
            )));
        }
        parts.push(Part::Mention(match m.file {
            FileRefArg::Workspace { root, path } => FileRef::Workspace { root, path },
            FileRefArg::Absolute { path } => FileRef::Absolute(path),
        }));
        from = end;
    }
    if from < text.len() {
        parts.push(Part::Block(BlockContent::Text(text[from..].to_owned())));
    }
    Ok(parts)
}

/// A file a viewer opens.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FileSourceArg {
    /// `path` under the session's root `root` (0 its workspace).
    Workspace {
        session: String,
        root: u8,
        path: String,
    },
    /// Any path of the host.
    Absolute { path: String },
    /// `path` as it was in `at`, a state of the session's reviewed changes.
    Revision {
        session: String,
        at: String,
        path: String,
    },
}

/// What a file is, as a viewer shows it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FileContent {
    /// Lines `first_line` on, `cut` short of the file's end.
    Text {
        text: String,
        first_line: u32,
        cut: bool,
    },
    Image {
        bytes: Vec<u8>,
        mime: String,
    },
    /// Nothing of it is shown, only what it is.
    Binary {
        mime: Option<String>,
    },
}

/// A file read for a viewer.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FileView {
    pub content: FileContent,
    /// The whole file's bytes, when the host knows.
    pub size: Option<u64>,
    /// It changed while it was read: what shows may mix two versions.
    pub changed: bool,
}

/// A terminal image's original, as the viewer shows it.
pub(crate) fn png_view(png: Vec<u8>) -> FileView {
    FileView {
        size: Some(png.len() as u64),
        content: FileContent::Image {
            bytes: png,
            mime: "image/png".to_owned(),
        },
        changed: false,
    }
}

pub(crate) fn file_view(bytes: Vec<u8>, end: FileEnd) -> FileView {
    let content = match end.kind {
        FileKind::Text => FileContent::Text {
            // The host sends UTF-8 cut on a character boundary.
            text: String::from_utf8(bytes)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
            first_line: end.first_line,
            cut: end.cut,
        },
        FileKind::Image { mime } => FileContent::Image { bytes, mime },
        FileKind::Binary { mime } => FileContent::Binary { mime },
    };
    FileView {
        content,
        size: end.size,
        changed: end.changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: u32, end: u32, path: &str) -> MentionArg {
        MentionArg {
            start,
            end,
            file: FileRefArg::Workspace {
                root: 0,
                path: path.to_owned(),
            },
        }
    }

    #[test]
    fn mentions_replace_their_spans_in_order() {
        let text = "看 @a.rs and @b.rs!";
        // "看 " is two UTF-16 units; "@a.rs" 2..7; " and " 7..12; "@b.rs" 12..17.
        let parts = draft_parts(text, vec![at(12, 17, "b.rs"), at(2, 7, "a.rs")]).unwrap();
        let text_part = |t: &str| Part::Block(BlockContent::Text(t.to_owned()));
        let mention = |p: &str| {
            Part::Mention(FileRef::Workspace {
                root: 0,
                path: p.to_owned(),
            })
        };
        assert_eq!(
            parts,
            [
                text_part("看 "),
                mention("a.rs"),
                text_part(" and "),
                mention("b.rs"),
                text_part("!")
            ]
        );
        assert_eq!(
            draft_parts("plain", Vec::new()).unwrap(),
            [text_part("plain")]
        );
    }

    #[test]
    fn a_mention_that_does_not_fit_the_text_is_refused() {
        assert!(draft_parts("ab", vec![at(1, 9, "x")]).is_err());
        assert!(draft_parts("abcd", vec![at(0, 3, "x"), at(2, 4, "y")]).is_err());
        assert!(draft_parts("abcd", vec![at(2, 2, "x")]).is_err());
        // Inside a surrogate pair.
        assert!(draft_parts("😀", vec![at(1, 2, "x")]).is_err());
    }

    #[test]
    fn matched_letters_count_as_the_phone_does() {
        assert_eq!(utf16_positions("a😀b", &[0, 1, 2]), [0, 1, 2, 3]);
        assert_eq!(utf16_positions("src/lib.rs", &[4, 5, 6]), [4, 5, 6]);
    }
}
