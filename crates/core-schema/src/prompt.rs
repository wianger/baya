//! What a person writes to an agent (design §7, polish G-4): text,
//! attachments already uploaded, and mentions of the host's files, in the
//! order written. The worker turns a prompt into the blocks it logs and
//! sends, resolving each mention where it runs: a member of a run finds
//! `src/a.rs` in its own worktree.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::event::BlockContent;

/// One piece of a prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Part {
    /// Text, or an attachment by the blob it was uploaded as.
    Block(BlockContent),
    /// A file or directory of the host, as `@name` in the prompt.
    Mention(FileRef),
}

/// A file of the host as a session names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum FileRef {
    /// `path` (`/` between its parts) under one of the session's roots:
    /// 0 its workspace, then its extra directories in order.
    Workspace { root: u8, path: String },
    /// An absolute path of the host, as the host writes it.
    Absolute(String),
}

impl FileRef {
    /// How the prompt shows it: `@src/a.rs`.
    #[must_use]
    pub fn shown(&self) -> String {
        match self {
            Self::Workspace { path, .. } | Self::Absolute(path) => format!("@{path}"),
        }
    }
}

/// A prompt of nothing but `text`.
#[must_use]
pub fn text(text: impl Into<String>) -> Vec<Part> {
    vec![Part::Block(BlockContent::Text(text.into()))]
}

/// A prompt as plain text, each mention as `@path` and each attachment as
/// what names it: for a title, a summary or a search.
#[must_use]
pub fn plain(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Block(BlockContent::Text(text)) => out.push_str(text),
            Part::Block(content) => {
                if let Some(name) = content.plain() {
                    out.push_str(&name);
                }
            }
            Part::Mention(file) => out.push_str(&file.shown()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_reads_as_it_was_written() {
        let parts = vec![
            Part::Block(BlockContent::Text("compare ".to_owned())),
            Part::Mention(FileRef::Workspace {
                root: 0,
                path: "src/a.rs".to_owned(),
            }),
            Part::Block(BlockContent::Text(" with ".to_owned())),
            Part::Mention(FileRef::Absolute("/etc/hosts".to_owned())),
        ];
        assert_eq!(plain(&parts), "compare @src/a.rs with @/etc/hosts");
    }
}
