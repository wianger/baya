//! Landing a session's worktree (design §6, G-2): its work committed on its
//! own branch (jj: its own change), in its own worktree, with the
//! repository's hooks, filters and ignores; then, if asked, brought into
//! the branch (jj: bookmark) it came from without touching any checkout:
//! fast-forwarded where it can be, else merged by a commit made from
//! `merge-tree` (jj: a two-parent change), and moved only if the branch is
//! still where it was. A branch checked out anywhere is never moved.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Error, Kind, describe, fileset_escape, git, jj, kind, output, resolve, run, state};

/// What landing is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// Commit, then bring the commit into the branch the worktree came
    /// from.
    Integrate,
    /// Commit only.
    CommitOnly,
}

/// What landing did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    /// The commit holding the session's work.
    pub commit: String,
    /// The branch it is on; jj's changes are on none.
    pub branch: Option<String>,
    pub integrated: Integration,
}

/// What became of bringing the work into the branch it came from. Every
/// outcome but [`Integration::FastForward`] and [`Integration::Merged`]
/// leaves that branch as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Integration {
    NotAsked,
    /// The branch holds the work already.
    Already,
    /// The branch was moved on to the work's commit.
    FastForward,
    /// The branch was moved on to `merge`, of it and the work.
    Merged {
        merge: String,
    },
    /// There is no branch to bring it into: the worktree came from a
    /// commit, or the branch is gone.
    NoBranch,
    /// The branch is checked out at `worktree`, whose files Collie never
    /// changes: merging it there is the user's.
    CheckedOut {
        worktree: PathBuf,
    },
    /// Merging conflicts in these paths.
    Conflicts {
        paths: Vec<String>,
    },
    /// The branch moved while the work was being brought in.
    Moved,
    /// What was committed is not what was reviewed: a hook changed it.
    Altered,
}

/// Lands the workspace's work, which must still be `reviewed` (a
/// [`state`]): committed with `message` on `own`, the branch the worktree
/// was made with (jj: the workspace's own change, `own` unused), then
/// brought into `into` when `how` asks. Its worker must not be running.
///
/// # Errors
/// [`Error::Changed`] when the workspace is not as reviewed, nothing being
/// done; a git worktree on a branch not its own; git/jj fails.
pub fn land(
    workspace: &Path,
    own: &str,
    reviewed: &str,
    message: &str,
    into: Option<&str>,
    how: Landing,
) -> Result<Landed, Error> {
    if state(workspace)? != reviewed {
        return Err(Error::Changed);
    }
    let (commit, branch, altered) = match kind(workspace) {
        Kind::Git => git_commit(workspace, own, reviewed, message)?,
        Kind::Jj => (jj_commit(workspace, message)?, None, false),
    };
    let integrated = match (how, into) {
        (Landing::CommitOnly, _) => Integration::NotAsked,
        (Landing::Integrate, _) if altered => Integration::Altered,
        (Landing::Integrate, None) => Integration::NoBranch,
        (Landing::Integrate, Some(into)) => match kind(workspace) {
            Kind::Git => {
                let ours = branch.as_deref().unwrap_or(&commit);
                git_integrate(workspace, (&commit, ours), into)?
            }
            Kind::Jj => jj_integrate(workspace, &commit, into, message)?,
        },
    };
    Ok(Landed {
        commit,
        branch,
        integrated,
    })
}

/// Commits what the worktree holds on the branch it is on: the commit,
/// the branch, and whether a hook made it differ from `reviewed`.
fn git_commit(
    workspace: &Path,
    own: &str,
    reviewed: &str,
    message: &str,
) -> Result<(String, Option<String>, bool), Error> {
    // Never another branch the agent switched to: it may be anybody's.
    let head = output(git(workspace).args(["symbolic-ref", "--quiet", "HEAD"])).unwrap_or_default();
    if head.trim() != format!("refs/heads/{own}") {
        return Err(Error::Unresolved(format!(
            "{} is not on its own branch {own}",
            workspace.display()
        )));
    }
    let branch = own.to_owned();
    run(git(workspace).args(["add", "--all"]))?;
    // Nothing staged: the branch holds it all already.
    if !succeeds(git(workspace).args(["diff", "--cached", "--quiet"]))? {
        run(git(workspace).args(["commit", "--quiet", "--message", message]))?;
    }
    let commit = resolve(workspace, "HEAD")?;
    let tree = output(git(workspace).args(["rev-parse", "--verify", "HEAD^{tree}"]))?;
    Ok((commit, Some(branch), tree.trim() != reviewed))
}

/// Brings `commit`, on `ours`, into branch `into`.
fn git_integrate(
    workspace: &Path,
    (commit, ours): (&str, &str),
    into: &str,
) -> Result<Integration, Error> {
    let target = format!("refs/heads/{into}");
    let Ok(old) = resolve(workspace, &target) else {
        return Ok(Integration::NoBranch);
    };
    // Merged by hand already, checked out or not.
    if succeeds(git(workspace).args(["merge-base", "--is-ancestor", commit, &old]))? {
        return Ok(Integration::Already);
    }
    if let Some(worktree) = checked_out(workspace, &target)? {
        return Ok(Integration::CheckedOut { worktree });
    }
    let new = if succeeds(git(workspace).args(["merge-base", "--is-ancestor", &old, commit]))? {
        commit.to_owned()
    } else {
        let mut merge = git(workspace);
        merge.args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            &old,
            commit,
        ]);
        let (code, said) = exit(&mut merge)?;
        let mut lines = said.lines();
        let tree = lines.next().unwrap_or_default().to_owned();
        match code {
            Some(0) => {}
            Some(1) => {
                let paths = lines.filter(|l| !l.is_empty()).map(str::to_owned).collect();
                return Ok(Integration::Conflicts { paths });
            }
            _ => {
                return Err(Error::Command {
                    command: describe(&merge),
                    stderr: said,
                });
            }
        }
        let message = format!("Merge {ours} into {into}");
        output(git(workspace).args([
            "commit-tree",
            &tree,
            "-p",
            &old,
            "-p",
            commit,
            "-m",
            &message,
        ]))?
        .trim()
        .to_owned()
    };
    // Only if it is still where it was.
    let moved = run(git(workspace).args(["update-ref", "-m", "collie: land", &target, &new, &old]));
    match moved {
        Ok(()) if new == commit => Ok(Integration::FastForward),
        Ok(()) => Ok(Integration::Merged { merge: new }),
        Err(_) if resolve(workspace, &target).ok().as_deref() != Some(&old) => {
            Ok(Integration::Moved)
        }
        Err(e) => Err(e),
    }
}

/// The worktree of the repository that has `target` checked out, if one
/// does.
fn checked_out(workspace: &Path, target: &str) -> Result<Option<PathBuf>, Error> {
    let listed = output(git(workspace).args(["worktree", "list", "--porcelain"]))?;
    let mut at = None;
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            at = Some(PathBuf::from(path));
        } else if line.strip_prefix("branch ") == Some(target) {
            return Ok(at);
        }
    }
    Ok(None)
}

/// Describes the workspace's change with `message` and starts a new one
/// on it; the change described is the commit. A change with nothing in it
/// is left as it is: the work is below it.
fn jj_commit(workspace: &Path, message: &str) -> Result<String, Error> {
    let empty = output(jj(workspace).args([
        "log",
        "--no-graph",
        "-r",
        "@",
        "-T",
        r#"if(empty, "empty")"#,
    ]))?;
    if empty.trim() != "empty" {
        run(jj(workspace).args(["describe", "--quiet", "@", "--message", message]))?;
        run(jj(workspace).args(["new", "--quiet"]))?;
    }
    resolve(workspace, "@-")
}

/// Brings `commit` into bookmark `into`.
fn jj_integrate(
    workspace: &Path,
    commit: &str,
    into: &str,
    message: &str,
) -> Result<Integration, Error> {
    let bookmark = format!("bookmarks(exact:\"{}\")", fileset_escape(into));
    let Ok(old) = resolve(workspace, &bookmark) else {
        return Ok(Integration::NoBranch);
    };
    let holds = |ancestor: &str, of: &str| {
        output(jj(workspace).args([
            "log",
            "--no-graph",
            "-r",
            &format!("{ancestor} & ::{of}"),
            "-T",
            "commit_id",
        ]))
        .map(|found| !found.trim().is_empty())
    };
    if holds(commit, &old)? {
        return Ok(Integration::Already);
    }
    let merge = if holds(&old, commit)? {
        None
    } else {
        // Made as the workspace's own `@`: exactly the change made here,
        // whatever else the repository holds.
        let message = format!("Merge into {into}: {message}");
        run(jj(workspace).args(["new", "--quiet", &old, commit, "--message", &message]))?;
        let merge = resolve(workspace, "@")?;
        let conflicted = output(jj(workspace).args([
            "file",
            "list",
            "-r",
            "@",
            "-T",
            r#"if(conflict, path ++ "\n")"#,
        ]))?;
        let paths: Vec<String> = conflicted
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        if !paths.is_empty() {
            unmerge(workspace, commit, &merge)?;
            return Ok(Integration::Conflicts { paths });
        }
        Some(merge)
    };
    // Only if it is still where it was; and where it was put, after.
    if resolve(workspace, &bookmark).ok().as_deref() != Some(&old) {
        if let Some(merge) = &merge {
            unmerge(workspace, commit, merge)?;
        }
        return Ok(Integration::Moved);
    }
    let to = merge.as_deref().unwrap_or(commit);
    run(jj(workspace).args(["bookmark", "set", "--quiet", "-r", to, "--", into]))?;
    if merge.is_some() {
        // Off the merge: what the workspace holds next is not the branch's.
        run(jj(workspace).args(["new", "--quiet"]))?;
    }
    if resolve(workspace, &bookmark).ok().as_deref() != Some(to) {
        return Ok(Integration::Moved);
    }
    Ok(match merge {
        Some(merge) => Integration::Merged { merge },
        None => Integration::FastForward,
    })
}

/// Takes the workspace back to a new change on `commit` and abandons
/// `merge`, which nothing is on.
fn unmerge(workspace: &Path, commit: &str, merge: &str) -> Result<(), Error> {
    run(jj(workspace).args(["new", "--quiet", commit]))?;
    run(jj(workspace).args(["abandon", "--quiet", merge]))
}

/// Whether a command that answers by its exit status said yes: 0 is yes,
/// 1 no, anything else a failure.
fn succeeds(command: &mut Command) -> Result<bool, Error> {
    let (code, said) = exit(command)?;
    match code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Command {
            command: describe(command),
            stderr: said,
        }),
    }
}

/// A command's exit code and stdout, or its stderr when it failed.
fn exit(command: &mut Command) -> Result<(Option<i32>, String), Error> {
    let out = command.output().map_err(|source| Error::Command {
        command: describe(command),
        stderr: source.to_string(),
    })?;
    let said = if out.status.code().is_some_and(|c| c <= 1) {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&out.stderr).trim().to_owned()
    };
    Ok((out.status.code(), said))
}
