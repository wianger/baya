//! What a path is and what a small file says, for a mention: whether its
//! contents go to the agent or only a link to it.

use std::io::Read as _;
use std::path::Path;

/// What a path names, links followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File {
        size: u64,
    },
    Dir,
    /// A device, socket or pipe: never opened, as reading one may not end.
    Other,
}

/// What `path` is.
///
/// # Errors
/// It is not there, or cannot be looked at.
pub fn kind(path: &Path) -> std::io::Result<Kind> {
    let meta = std::fs::metadata(path)?;
    Ok(if meta.is_file() {
        Kind::File { size: meta.len() }
    } else if meta.is_dir() {
        Kind::Dir
    } else {
        Kind::Other
    })
}

/// `path`'s text if it is a regular file of at most `cap` bytes of UTF-8
/// without NULs; nothing if it is larger or not text.
///
/// # Errors
/// It cannot be read.
pub fn small_text(path: &Path, cap: u64) -> std::io::Result<Option<String>> {
    if !matches!(kind(path)?, Kind::File { .. }) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    // One byte past the cap tells a file that grew past it since it was looked at.
    std::fs::File::open(path)?
        .take(cap + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap || bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

/// The MIME type a file's name suggests, for the few kinds an agent or a
/// viewer treats apart; nothing for the rest.
#[must_use]
pub fn mime_of(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "txt" | "log" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_small_text_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("a.rs");
        std::fs::write(&text, "fn main() {}\n").unwrap();
        assert_eq!(
            small_text(&text, 64).unwrap().as_deref(),
            Some("fn main() {}\n")
        );
        assert_eq!(small_text(&text, 4).unwrap(), None);
        let binary = dir.path().join("b.bin");
        std::fs::write(&binary, [b'a', 0, b'b']).unwrap();
        assert_eq!(small_text(&binary, 64).unwrap(), None);
        let latin = dir.path().join("c.txt");
        std::fs::write(&latin, [0xE9]).unwrap();
        assert_eq!(small_text(&latin, 64).unwrap(), None);
        assert_eq!(small_text(dir.path(), 64).unwrap(), None);
        assert_eq!(kind(dir.path()).unwrap(), Kind::Dir);
        assert_eq!(kind(&text).unwrap(), Kind::File { size: 13 });
        assert!(small_text(&dir.path().join("missing"), 64).is_err());
    }

    #[test]
    fn names_suggest_types() {
        assert_eq!(mime_of("README.MD"), Some("text/markdown"));
        assert_eq!(mime_of("a.rs"), None);
        assert_eq!(mime_of("Makefile"), None);
    }
}
