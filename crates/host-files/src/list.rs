//! A root's files as a session would mention them: one walk honouring
//! `.gitignore`, `.ignore` and git's global excludes, `.git` and `.jj`
//! skipped, hidden files kept. Not `git ls-files` (it lists deleted files
//! and conflicted ones twice) nor `jj file list` (it snapshots the working
//! copy, or without that misses new files): the walk sees what is on disk.

use std::path::Path;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;

/// One file or directory of a root.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    /// Relative to the root, with `/` between its parts on every host.
    pub path: String,
    pub dir: bool,
}

/// What a walk found, and whether it saw everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// False once the walk stopped at its bound, or could not read the
    /// root or some directory in it; what lies past its bound is still
    /// found by naming its directory ([`under`]) or itself ([`exact`]).
    pub complete: bool,
    /// The walk could not read everything: a directory it could not
    /// open, the root missing. Such a listing is not kept.
    pub failed: bool,
}

/// How far one walk goes.
#[derive(Clone, Copy, Debug)]
pub struct Bound {
    pub entries: usize,
    pub time: Duration,
}

impl Bound {
    /// What a picker waits for.
    pub const PICKER: Self = Self {
        entries: 100_000,
        time: Duration::from_secs(2),
    };
}

/// Every entry under `root`, as far as `bound` lets the walk go.
#[must_use]
pub fn list(root: &Path, bound: Bound) -> Listing {
    walk(root, root, bound)
}

/// The entries under `dir`, a directory relative to `root` (`a/b`): a walk
/// of that subtree alone, for one the root's listing did not reach.
#[must_use]
pub fn under(root: &Path, dir: &str, bound: Bound) -> Listing {
    let Some(start) = inside(root, dir) else {
        return Listing {
            entries: Vec::new(),
            complete: true,
            failed: false,
        };
    };
    if !start.is_dir() {
        return Listing {
            entries: Vec::new(),
            complete: true,
            failed: false,
        };
    }
    walk(root, &start, bound)
}

/// `path` relative to `root`, if it is there (ignored or not: it was named).
#[must_use]
pub fn exact(root: &Path, path: &str) -> Option<Entry> {
    let full = inside(root, path)?;
    let meta = std::fs::metadata(&full).ok()?;
    Some(Entry {
        path: path.trim_matches('/').to_owned(),
        dir: meta.is_dir(),
    })
}

/// `relative` joined to `root`, refusing a way out (`..`, a drive). Its
/// parts are apart by `/`, and on Windows by `\\` too: elsewhere a
/// backslash is part of a name.
#[must_use]
pub fn inside(root: &Path, relative: &str) -> Option<std::path::PathBuf> {
    let mut out = root.to_path_buf();
    let apart: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    for part in relative.split(apart).filter(|p| !p.is_empty() && *p != ".") {
        // On Windows a colon would name a drive or a stream.
        if part == ".." || (cfg!(windows) && part.contains(':')) {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

fn walk(root: &Path, start: &Path, bound: Bound) -> Listing {
    let began = Instant::now();
    let mut entries = Vec::new();
    let mut complete = true;
    if !start.is_dir() {
        return Listing {
            entries,
            complete: false,
            failed: true,
        };
    }
    let mut failed = false;
    let walker = WalkBuilder::new(start)
        .hidden(false)
        .parents(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        // Honoured outside a repository too: a plain folder's .gitignore says the same.
        .require_git(false)
        // A name that is not UTF-8 can be neither shown as it is nor
        // written into a prompt: it and what is under it are left out.
        .filter_entry(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| !matches!(n, ".git" | ".jj"))
        })
        .build();
    for entry in walker {
        let Ok(entry) = entry else {
            // A directory that could not be read: the listing lacks it.
            failed = true;
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        if entries.len() >= bound.entries || began.elapsed() >= bound.time {
            complete = false;
            break;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let parts: Option<Vec<&str>> = relative
            .components()
            .map(|c| c.as_os_str().to_str())
            .collect();
        let Some(parts) = parts else { continue };
        entries.push(Entry {
            path: parts.join("/"),
            dir: entry.file_type().is_some_and(|t| t.is_dir()),
        });
    }
    entries.sort();
    Listing {
        entries,
        complete: complete && !failed,
        failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for f in files {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        dir
    }

    fn paths(listing: &Listing) -> Vec<&str> {
        listing.entries.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn ignored_files_and_vcs_directories_are_left_out() {
        let dir = tree(&[
            ".gitignore",
            "src/main.rs",
            "target/debug/app",
            ".git/HEAD",
            ".jj/repo/x",
            ".env.example",
            "notes/.ignore",
            "notes/secret.txt",
            "notes/kept.md",
        ]);
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.path().join("notes/.ignore"), "secret.txt\n").unwrap();
        let listing = list(dir.path(), Bound::PICKER);
        assert!(listing.complete);
        assert_eq!(
            paths(&listing),
            [
                ".env.example",
                ".gitignore",
                "notes",
                "notes/.ignore",
                "notes/kept.md",
                "src",
                "src/main.rs"
            ]
        );
        assert!(listing.entries.iter().any(|e| e.path == "src" && e.dir));
    }

    #[test]
    fn past_the_bound_a_subtree_or_a_path_is_still_found() {
        let dir = tree(&["a/1", "a/2", "z/deep/far.rs"]);
        let small = Bound {
            entries: 2,
            time: Duration::from_secs(5),
        };
        let listing = list(dir.path(), small);
        assert!(!listing.complete);
        assert_eq!(listing.entries.len(), 2);
        let sub = under(dir.path(), "z/deep", small);
        assert_eq!(paths(&sub), ["z/deep/far.rs"]);
        assert_eq!(
            exact(dir.path(), "z/deep/far.rs"),
            Some(Entry {
                path: "z/deep/far.rs".to_owned(),
                dir: false
            })
        );
    }

    #[test]
    fn nothing_outside_the_root_is_reached() {
        let dir = tree(&["in/a"]);
        assert_eq!(exact(&dir.path().join("in"), "../in/a"), None);
        assert_eq!(
            under(&dir.path().join("in"), "..", Bound::PICKER).entries,
            []
        );
        assert_eq!(exact(dir.path(), "missing"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_is_part_of_a_unix_name_and_a_name_not_utf8_is_left_out() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tree(&["a\\b.txt", "kept.txt"]);
        let odd = std::ffi::OsStr::from_bytes(b"bad\xff");
        std::fs::create_dir(dir.path().join(odd)).unwrap();
        std::fs::write(dir.path().join(odd).join("inside.txt"), "x").unwrap();
        let listing = list(dir.path(), Bound::PICKER);
        assert_eq!(paths(&listing), ["a\\b.txt", "kept.txt"]);
        assert!(listing.complete);
        assert_eq!(
            exact(dir.path(), "a\\b.txt").map(|e| e.path),
            Some("a\\b.txt".to_owned())
        );
    }
}
