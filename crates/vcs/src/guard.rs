//! What must hold before a worktree's work is committed, landed or
//! discarded (G-2): never act on a state the user would not have meant.
//!
//! - git: the worktree is on its own branch, which no other worktree has
//!   checked out; no merge, rebase, cherry-pick or revert is under way;
//!   nothing is unmerged; and nothing is staged unlike both the commit and
//!   the files (committing the files would lose it).
//! - jj: no change between `since` and the workspace's own has a conflict.

use std::path::{Path, PathBuf};

use crate::{Error, git, jj, output};

/// Checks a git worktree on branch `own`.
///
/// # Errors
/// [`Error::Unresolved`] off its own branch, with it checked out elsewhere
/// or an operation under way; [`Error::Conflicted`]; [`Error::Staged`];
/// git fails.
pub(crate) fn git_ready(workspace: &Path, own: &str) -> Result<(), Error> {
    git_own(workspace, own)?;
    let unmerged = paths(&output(git(workspace).args([
        "diff",
        "--name-only",
        "-z",
        "--diff-filter=U",
    ]))?);
    if !unmerged.is_empty() {
        return Err(Error::Conflicted(unmerged));
    }
    for (head, what) in [
        ("MERGE_HEAD", "a merge"),
        ("REBASE_HEAD", "a rebase"),
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
    ] {
        let at = output(git(workspace).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            head,
        ]))?;
        if Path::new(at.trim()).exists() {
            return Err(Error::Unresolved(format!(
                "{what} is under way in {}: finish or abort it first",
                workspace.display()
            )));
        }
    }
    let staged = paths(&output(git(workspace).args([
        "diff",
        "--cached",
        "--name-only",
        "-z",
        "--no-renames",
    ]))?);
    let unstaged = paths(&output(git(workspace).args([
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
    ]))?);
    let lost: Vec<String> = staged
        .into_iter()
        .filter(|p| unstaged.contains(p))
        .collect();
    if !lost.is_empty() {
        return Err(Error::Staged(lost));
    }
    Ok(())
}

/// Checks that a git worktree is on its own branch `own`, checked out
/// nowhere else: what is done to that branch is the session's alone.
///
/// # Errors
/// [`Error::Unresolved`] when it is not; git fails.
pub(crate) fn git_own(workspace: &Path, own: &str) -> Result<(), Error> {
    let target = format!("refs/heads/{own}");
    let head = output(git(workspace).args(["symbolic-ref", "--quiet", "HEAD"])).unwrap_or_default();
    if head.trim() != target {
        return Err(Error::Unresolved(format!(
            "{} is not on its own branch {own}: switch it back first",
            workspace.display()
        )));
    }
    let here = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_owned());
    if let Some(other) = worktrees_on(workspace, &target)?
        .into_iter()
        .find(|w| std::fs::canonicalize(w).unwrap_or_else(|_| w.clone()) != here)
    {
        return Err(Error::Unresolved(format!(
            "{own} is checked out at {} too",
            other.display()
        )));
    }
    Ok(())
}

/// Checks that no change of a jj workspace's, after `since`, holds a
/// conflict.
///
/// # Errors
/// [`Error::Conflicted`]; jj fails.
pub(crate) fn jj_ready(workspace: &Path, since: &str) -> Result<(), Error> {
    let conflicted = output(jj(workspace).args([
        "log",
        "--no-graph",
        "-r",
        &format!("({since}..@) & conflicts()"),
        "-T",
        r#"commit_id ++ "\n""#,
    ]))?;
    let mut paths = Vec::new();
    for commit in conflicted.lines().filter(|l| !l.is_empty()) {
        let listed = output(jj(workspace).args([
            "file",
            "list",
            "-r",
            commit,
            "-T",
            r#"if(conflict, path ++ "\n")"#,
        ]))?;
        paths.extend(listed.lines().filter(|l| !l.is_empty()).map(str::to_owned));
    }
    if conflicted.trim().is_empty() {
        return Ok(());
    }
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        paths.push(conflicted.lines().next().unwrap_or_default().to_owned());
    }
    Err(Error::Conflicted(paths))
}

/// The worktrees with `target` checked out.
pub(crate) fn worktrees_on(workspace: &Path, target: &str) -> Result<Vec<PathBuf>, Error> {
    let listed = output(git(workspace).args(["worktree", "list", "--porcelain"]))?;
    let (mut at, mut found) = (None, Vec::new());
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            at = Some(PathBuf::from(path));
        } else if line.strip_prefix("branch ") == Some(target)
            && let Some(at) = at.take()
        {
            found.push(at);
        }
    }
    Ok(found)
}

fn paths(z: &str) -> Vec<String> {
    z.split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}
