//! Ending a session's worktree (design §6, G-2): after its work landed,
//! only if it holds nothing more, files it ignores included (those are
//! the user's to discard, once named); or discarded, once what that loses
//! was named, its own branch only and only where it was shown.

use std::collections::BTreeSet;
use std::path::Path;

use crate::{Error, Kind, fileset_escape, git, hidden, jj, kind, output, run};

/// What discarding a worktree would lose.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtRisk {
    /// Files changed and not committed, untracked ones included.
    pub changed: Vec<String>,
    /// Commits of its own branch (jj: changes) not in the branch it came
    /// from.
    pub unlanded: u32,
    /// What it ignores, an ignored directory as one entry: build output,
    /// and files like `.env`.
    pub ignored: Vec<String>,
    /// Its own branch's commit (git; jj has none).
    pub branch: Option<String>,
    /// Of every file not in version control, untracked or ignored, inside
    /// ignored directories too: its path, kind, size and time changed. Any
    /// of them changing changes this. Their contents are not read: an
    /// ignored tree may be huge, and a write changes its time.
    pub extra: String,
    /// The real index (git): each entry's mode, object, stage and path, so
    /// staging alone changes it. jj has none.
    pub index: String,
}

impl AtRisk {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.unlanded == 0 && self.ignored.is_empty()
    }
}

/// What discarding the worktree would lose, its work (on `own`, its own
/// branch) counted against `into` (the branch it came from) or, with none,
/// `base`.
///
/// # Errors
/// A git worktree off its own branch, or with it checked out elsewhere
/// ([`Error::Unresolved`]); a file cannot be read; git/jj fails.
pub fn at_risk(
    workspace: &Path,
    own: &str,
    base: &str,
    into: Option<&str>,
) -> Result<AtRisk, Error> {
    match kind(workspace) {
        Kind::Git => {
            crate::guard::git_own(workspace, own)?;
            let branch = crate::resolve(workspace, &format!("refs/heads/{own}"))?;
            let changed = porcelain(workspace, &["--untracked-files=all"])?
                .into_iter()
                .filter(|(code, _)| code != "!!")
                .map(|(_, path)| path)
                .collect();
            let ignored = porcelain(workspace, &["--untracked-files=normal", "--ignored"])?
                .into_iter()
                .filter(|(code, _)| code == "!!")
                .map(|(_, path)| path)
                .collect();
            let since = into
                .map(|into| format!("refs/heads/{into}"))
                .filter(|target| crate::resolve(workspace, target).is_ok())
                .unwrap_or_else(|| base.to_owned());
            let count = output(git(workspace).args([
                "rev-list",
                "--count",
                &format!("{since}..{branch}"),
            ]))?;
            let untracked: Vec<String> = porcelain(workspace, &["--untracked-files=all"])?
                .into_iter()
                .filter(|(code, _)| code == "??")
                .map(|(_, path)| path)
                .collect();
            let extra = fingerprint(workspace, untracked.iter().chain(&ignored))?;
            // Read as it is: nothing refreshed or written.
            let index = output(git(workspace).args(["ls-files", "--stage", "-z"]))?;
            Ok(AtRisk {
                changed,
                unlanded: count.trim().parse().unwrap_or(0),
                ignored,
                branch: Some(branch),
                extra,
                index,
            })
        }
        Kind::Jj => {
            let changed = output(jj(workspace).args(["diff", "--name-only", "-r", "@"]))?
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();
            let since = into
                .map(|into| format!("bookmarks(exact:\"{}\")", fileset_escape(into)))
                .filter(|bookmark| crate::resolve(workspace, bookmark).is_ok())
                .unwrap_or_else(|| base.to_owned());
            let unlanded = output(jj(workspace).args([
                "log",
                "--no-graph",
                "-r",
                &format!("({since}..@-) ~ empty()"),
                "-T",
                r#"commit_id ++ "\n""#,
            ]))?
            .lines()
            .count();
            let ignored = jj_ignored(workspace)?;
            let extra = fingerprint(workspace, ignored.iter())?;
            Ok(AtRisk {
                changed,
                unlanded: u32::try_from(unlanded).unwrap_or(u32::MAX),
                ignored,
                branch: None,
                extra,
                index: String::new(),
            })
        }
    }
}

/// `git status --porcelain -z`'s entries: their code and path.
fn porcelain(workspace: &Path, args: &[&str]) -> Result<Vec<(String, String)>, Error> {
    let said = output(
        git(workspace)
            .args(["status", "--porcelain=v1", "-z"])
            .args(args),
    )?;
    let mut entries = Vec::new();
    let mut fields = said.split('\0').filter(|f| !f.is_empty());
    while let Some(entry) = fields.next() {
        let (code, path) = entry.split_at(entry.len().min(3));
        let code = code.trim_end().to_owned();
        // A rename or copy names where it came from next.
        if code.starts_with(['R', 'C']) {
            fields.next();
        }
        entries.push((code, path.to_owned()));
    }
    Ok(entries)
}

/// What jj does not track in the workspace: each untracked file, or the
/// highest directory holding nothing tracked, as one entry.
fn jj_ignored(workspace: &Path) -> Result<Vec<String>, Error> {
    let listed = output(jj(workspace).args(["file", "list", "-r", "@", "-T", r#"path ++ "\n""#]))?;
    let tracked: BTreeSet<String> = listed
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.replace('\\', "/"))
        .collect();
    // Every directory holding something tracked.
    let mut holding: BTreeSet<String> = BTreeSet::new();
    for path in &tracked {
        let mut at = path.as_str();
        while let Some((dir, _)) = at.rsplit_once('/') {
            holding.insert(dir.to_owned());
            at = dir;
        }
    }
    let mut extra = Vec::new();
    walk_untracked(workspace, "", &tracked, &holding, &mut extra)?;
    extra.sort();
    Ok(extra)
}

fn walk_untracked(
    root: &Path,
    rel: &str,
    tracked: &BTreeSet<String>,
    holding: &BTreeSet<String>,
    out: &mut Vec<String>,
) -> Result<(), Error> {
    let dir = root.join(rel);
    let io = |source| Error::Io {
        path: dir.clone(),
        source,
    };
    for entry in std::fs::read_dir(&dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if rel.is_empty() && (name == ".jj" || name == ".git") {
            continue;
        }
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let kind = entry.file_type().map_err(io)?;
        if kind.is_dir() && !kind.is_symlink() {
            if holding.contains(&path) {
                walk_untracked(root, &path, tracked, holding, out)?;
            } else {
                out.push(format!("{path}/"));
            }
        } else if !tracked.contains(&path) {
            out.push(path);
        }
    }
    Ok(())
}

/// A fingerprint of `entries` (paths in `workspace`; a directory with all
/// it holds): each one's path, kind, size and time changed. A file that
/// cannot be read fails it: what discarding loses must be known.
fn fingerprint<'a>(
    workspace: &Path,
    entries: impl Iterator<Item = &'a String>,
) -> Result<String, Error> {
    fn add(hash: &mut blake3::Hasher, path: &Path, rel: &str) -> Result<(), Error> {
        let io = |source| Error::Io {
            path: path.to_owned(),
            source,
        };
        let meta = std::fs::symlink_metadata(path).map_err(io)?;
        let changed = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        hash.update(rel.as_bytes());
        hash.update(&[u8::from(meta.is_dir()), u8::from(meta.is_symlink())]);
        hash.update(&meta.len().to_le_bytes());
        hash.update(&changed.to_le_bytes());
        if meta.is_dir() {
            let mut names: Vec<_> = std::fs::read_dir(path)
                .map_err(io)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<Result<_, _>>()
                .map_err(io)?;
            names.sort();
            for name in names {
                let rel = format!("{rel}/{}", name.to_string_lossy());
                add(hash, &path.join(&name), &rel)?;
            }
        }
        Ok(())
    }
    let mut hash = blake3::Hasher::new();
    for entry in entries {
        let rel = entry.trim_end_matches('/');
        add(&mut hash, &workspace.join(rel), rel)?;
    }
    Ok(hash.finalize().to_hex().to_string())
}

/// Removes a worktree whose work landed, only if it holds nothing beyond
/// what it ignores; then its branch `own`, only if that is still at
/// `landed` (jj: the workspace is forgotten).
///
/// # Errors
/// It holds changes ([`Error::Changed`]), or git/jj fails.
pub fn retire(workspace: &Path, own: &str, landed: &str) -> Result<(), Error> {
    match kind(workspace) {
        Kind::Git => {
            // Anything at all, ignored files included: kept for the user.
            if !porcelain(workspace, &["--untracked-files=normal", "--ignored"])?.is_empty() {
                return Err(Error::Changed);
            }
            let common = common_dir(workspace)?;
            run(common_git(&common)
                .args(["worktree", "remove"])
                .arg(workspace))?;
            run(common_git(&common).args([
                "update-ref",
                "-d",
                &format!("refs/heads/{own}"),
                landed,
            ]))
        }
        Kind::Jj => {
            let changed = output(jj(workspace).args(["diff", "--name-only", "-r", "@"]))?;
            if !changed.trim().is_empty() || !jj_ignored(workspace)?.is_empty() {
                return Err(Error::Changed);
            }
            forget(workspace)
        }
    }
}

/// The change discarding a jj workspace keeps, if it holds anything: the
/// one it is on. A git worktree keeps nothing.
///
/// # Errors
/// jj fails.
pub fn kept(workspace: &Path) -> Result<Option<String>, Error> {
    match kind(workspace) {
        Kind::Git => Ok(None),
        Kind::Jj => {
            let kept = output(jj(workspace).args([
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                r#"if(empty, "", change_id)"#,
            ]))?;
            let kept = kept.trim();
            Ok((!kept.is_empty()).then(|| kept.to_owned()))
        }
    }
}

/// Discards a worktree and its branch `own`, whatever they hold: what
/// [`at_risk`] named is lost, the branch only while it is still at
/// `branch` (what [`at_risk`] said). jj keeps the workspace's changes
/// ([`kept`]), forgetting only the workspace.
///
/// `unchanged` looks at it once more, last, right before anything is
/// removed: [`Error::Changed`] (or any error) from it keeps it whole.
///
/// # Errors
/// A git worktree off its own branch, or the branch moved; `unchanged`
/// refused; git/jj fails, or the directory cannot be deleted.
pub fn discard_worktree(
    workspace: &Path,
    own: &str,
    branch: Option<&str>,
    unchanged: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    match kind(workspace) {
        Kind::Git => {
            crate::guard::git_own(workspace, own)?;
            let target = format!("refs/heads/{own}");
            let at = crate::resolve(workspace, &target)?;
            if Some(at.as_str()) != branch {
                return Err(Error::Changed);
            }
            let common = common_dir(workspace)?;
            unchanged()?;
            run(common_git(&common)
                .args(["worktree", "remove", "--force", "--force"])
                .arg(workspace))?;
            run(common_git(&common).args(["update-ref", "-d", &target, &at]))
        }
        Kind::Jj => {
            unchanged()?;
            forget(workspace)
        }
    }
}

fn forget(workspace: &Path) -> Result<(), Error> {
    run(jj(workspace).args(["workspace", "forget"]))?;
    std::fs::remove_dir_all(workspace).map_err(|source| Error::Io {
        path: workspace.to_owned(),
        source,
    })
}

/// The repository's own git directory, which outlives the worktree.
fn common_dir(workspace: &Path) -> Result<String, Error> {
    let common =
        output(git(workspace).args(["rev-parse", "--path-format=absolute", "--git-common-dir"]))?;
    Ok(common.trim().to_owned())
}

fn common_git(common: &str) -> std::process::Command {
    let mut command = hidden("git");
    command.arg("--git-dir").arg(common);
    command
}
