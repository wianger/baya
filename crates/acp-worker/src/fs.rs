//! The v1 `fs` capability (design §6). Paths are resolved the ordinary way:
//! an absolute path as it is, a relative one against the session's working
//! directory. What may be read or written is the OS user's permissions and
//! the agent harness's own approvals: Cockpit draws no boundary of its own
//! (design, "安全边界").

use std::io;
use std::path::{Path, PathBuf};

/// The session's working directory.
#[derive(Clone, Debug)]
pub struct Workspace {
    cwd: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("{path}: {source}")]
pub struct FsError {
    pub path: String,
    pub source: io::Error,
}

impl Workspace {
    #[must_use]
    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_owned(),
        }
    }

    /// `path`, relative ones taken from the working directory.
    #[must_use]
    pub fn resolve(&self, path: &Path) -> PathBuf {
        self.cwd.join(path)
    }

    /// Reads text, from 1-based `line`, at most `limit` lines.
    ///
    /// # Errors
    /// The file cannot be read as UTF-8.
    pub fn read(
        &self,
        path: &Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, FsError> {
        let text = std::fs::read_to_string(self.resolve(path)).map_err(|source| FsError {
            path: path.display().to_string(),
            source,
        })?;
        if line.is_none() && limit.is_none() {
            return Ok(text);
        }
        let skip = line.map_or(0, |l| l.saturating_sub(1) as usize);
        let take = limit.map_or(usize::MAX, |l| l as usize);
        Ok(text.split_inclusive('\n').skip(skip).take(take).collect())
    }

    /// Replaces a file's contents, creating it and its directories if
    /// needed.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn write(&self, path: &Path, content: &str) -> Result<(), FsError> {
        let full = self.resolve(path);
        let failed = |source| FsError {
            path: path.display().to_string(),
            source,
        };
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        std::fs::write(&full, content).map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_resolve_against_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("tree");
        std::fs::create_dir_all(cwd.join("src")).unwrap();
        std::fs::write(cwd.join("src/a.rs"), "one\ntwo\nthree\n").unwrap();
        let ws = Workspace::new(&cwd);

        assert_eq!(
            ws.read(&cwd.join("src/a.rs"), Some(2), Some(1)).unwrap(),
            "two\n"
        );
        assert_eq!(
            ws.read(Path::new("src/a.rs"), None, None).unwrap(),
            "one\ntwo\nthree\n"
        );
        ws.write(Path::new("new/dir/b.txt"), "hi").unwrap();
        assert_eq!(
            std::fs::read_to_string(cwd.join("new/dir/b.txt")).unwrap(),
            "hi"
        );
        // Outside the working directory is the OS's business, not ours.
        ws.write(&dir.path().join("beside.txt"), "x").unwrap();
        assert!(ws.read(Path::new("missing"), None, None).is_err());
    }
}
