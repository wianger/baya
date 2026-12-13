//! Ending a session's worktree (design §6, G-2): after its work landed,
//! only if it holds nothing more; or discarded, once what that loses was
//! named.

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
    /// What it ignores, top-level: build output, and files like `.env`.
    pub ignored: Vec<String>,
}

impl AtRisk {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.unlanded == 0 && self.ignored.is_empty()
    }
}

/// What discarding the worktree would lose, its work counted against
/// `into` (the branch it came from) or, with none, `base`.
///
/// # Errors
/// git/jj fails.
pub fn at_risk(workspace: &Path, base: &str, into: Option<&str>) -> Result<AtRisk, Error> {
    match kind(workspace) {
        Kind::Git => {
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
            let count =
                output(git(workspace).args(["rev-list", "--count", &format!("{since}..HEAD")]))?;
            Ok(AtRisk {
                changed,
                unlanded: count.trim().parse().unwrap_or(0),
                ignored,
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
            Ok(AtRisk {
                changed,
                unlanded: u32::try_from(unlanded).unwrap_or(u32::MAX),
                ignored: jj_ignored(workspace)?,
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

/// The workspace's top-level entries jj does not track.
fn jj_ignored(workspace: &Path) -> Result<Vec<String>, Error> {
    let tracked = output(jj(workspace).args(["file", "list", "-r", "@", "-T", r#"path ++ "\n""#]))?;
    let tracked: std::collections::BTreeSet<&str> = tracked
        .lines()
        .filter_map(|path| path.split(['/', '\\']).next())
        .collect();
    let entries = std::fs::read_dir(workspace).map_err(|source| Error::Io {
        path: workspace.to_owned(),
        source,
    })?;
    let mut ignored: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".jj" && name != ".git" && !tracked.contains(name.as_str()))
        .collect();
    ignored.sort();
    Ok(ignored)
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
            if porcelain(workspace, &["--untracked-files=all"])?
                .iter()
                .any(|(code, _)| code != "!!")
            {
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
            if !changed.trim().is_empty() {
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
/// [`at_risk`] named is lost. jj keeps the workspace's changes ([`kept`]),
/// forgetting only the workspace.
///
/// # Errors
/// git/jj fails, or the directory cannot be deleted.
pub fn discard_worktree(workspace: &Path, own: &str) -> Result<(), Error> {
    match kind(workspace) {
        Kind::Git => {
            let common = common_dir(workspace)?;
            run(common_git(&common)
                .args(["worktree", "remove", "--force", "--force"])
                .arg(workspace))?;
            let branch = format!("refs/heads/{own}");
            if run(common_git(&common).args(["rev-parse", "--verify", "--quiet", &branch])).is_ok()
            {
                run(common_git(&common).args(["update-ref", "-d", &branch]))?;
            }
            Ok(())
        }
        Kind::Jj => forget(workspace),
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
