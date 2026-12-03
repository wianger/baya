//! The v1 `fs` capability (design §6): every path is resolved with
//! `realpath` and must lie inside the session's worktree, so neither `..`
//! nor a symbolic link leads out of it.

use std::io;
use std::path::{Path, PathBuf};

/// The worktree the agent may read and write.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("{0} is outside the session's worktree")]
    Outside(String),
    #[error("{0} is not an absolute path")]
    Relative(String),
    #[error("{path}: {source}")]
    Io { path: String, source: io::Error },
}

impl Workspace {
    /// # Errors
    /// The root cannot be resolved.
    pub fn new(root: &Path) -> io::Result<Self> {
        Ok(Self {
            root: std::fs::canonicalize(root)?,
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `path` really is, if that is inside the worktree. A path that
    /// does not exist yet is resolved through its nearest existing
    /// ancestor.
    ///
    /// # Errors
    /// [`FsError::Outside`], [`FsError::Relative`], or the ancestor cannot
    /// be resolved.
    pub fn resolve(&self, path: &Path) -> Result<PathBuf, FsError> {
        let shown = || path.display().to_string();
        if !path.is_absolute() {
            return Err(FsError::Relative(shown()));
        }
        let mut existing = path;
        let mut rest = Vec::new();
        let resolved = loop {
            match std::fs::canonicalize(existing) {
                Ok(real) => break real,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // `..` past a missing directory cannot be resolved
                    // safely (it has no file name).
                    if existing.ends_with("..") {
                        return Err(FsError::Outside(shown()));
                    }
                    let (Some(parent), Some(name)) = (existing.parent(), existing.file_name())
                    else {
                        return Err(FsError::Io {
                            path: shown(),
                            source: e,
                        });
                    };
                    rest.push(name.to_owned());
                    existing = parent;
                }
                Err(source) => {
                    return Err(FsError::Io {
                        path: shown(),
                        source,
                    });
                }
            }
        };
        let mut full = resolved;
        for name in rest.into_iter().rev() {
            full.push(name);
        }
        if full.starts_with(&self.root) {
            Ok(full)
        } else {
            Err(FsError::Outside(shown()))
        }
    }

    /// Reads text, from 1-based `line`, at most `limit` lines.
    ///
    /// # Errors
    /// See [`Self::resolve`]; the file cannot be read as UTF-8.
    pub fn read(
        &self,
        path: &Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, FsError> {
        let real = self.resolve(path)?;
        let text = std::fs::read_to_string(&real).map_err(|source| FsError::Io {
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

    /// Replaces a file's contents, creating it if needed.
    ///
    /// # Errors
    /// See [`Self::resolve`]; the file cannot be written.
    pub fn write(&self, path: &Path, content: &str) -> Result<(), FsError> {
        let real = self.resolve(path)?;
        if let Some(parent) = real.parent() {
            std::fs::create_dir_all(parent).map_err(|source| FsError::Io {
                path: path.display().to_string(),
                source,
            })?;
        }
        std::fs::write(&real, content).map_err(|source| FsError::Io {
            path: path.display().to_string(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        let ws = Workspace::new(&root).unwrap();

        assert_eq!(
            ws.read(&root.join("src/a.rs"), Some(2), Some(1)).unwrap(),
            "two\n"
        );
        assert!(matches!(
            ws.read(&root.join("../secret"), None, None),
            Err(FsError::Outside(_))
        ));
        assert!(matches!(
            ws.read(Path::new("src/a.rs"), None, None),
            Err(FsError::Relative(_))
        ));
        ws.write(&root.join("new/dir/b.txt"), "hi").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("new/dir/b.txt")).unwrap(),
            "hi"
        );
        assert!(matches!(
            ws.write(&root.join("missing/../../escape"), "x"),
            Err(FsError::Outside(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_do_not_lead_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        let ws = Workspace::new(&root).unwrap();
        assert!(matches!(
            ws.read(&root.join("link"), None, None),
            Err(FsError::Outside(_))
        ));
        assert!(matches!(
            ws.write(&root.join("up/planted"), "x"),
            Err(FsError::Outside(_))
        ));
        assert!(!dir.path().join("planted").exists());
    }
}
