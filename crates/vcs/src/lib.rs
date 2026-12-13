//! Session workspaces (design §6): worktrees, snapshots and diffs, in git
//! repositories and jj repositories alike. Everything runs the standard
//! commands as the current user: the repository's hooks, filters and LFS
//! behave as they always do (design, "安全边界").

mod patch;

use std::path::{Path, PathBuf};
use std::process::Command;

use core_schema::collab::DiffView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Git,
    Jj,
}

/// A workspace that was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub kind: Kind,
    /// The full commit ID it started from.
    pub base: String,
    /// The branch (jj: bookmark) it started from: the one named as its
    /// base, or the one checked out when none was; `None` for a commit,
    /// or a detached head.
    pub branch: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("{0}")]
    Unresolved(String),
    #[error("`{command}` failed: {stderr}")]
    Command { command: String, stderr: String },
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Whether `dir` is in a jj repository (a jj workspace has its own `.jj`).
#[must_use]
pub fn kind(dir: &Path) -> Kind {
    if dir.join(".jj").is_dir() {
        Kind::Jj
    } else {
        Kind::Git
    }
}

/// The full commit ID `rev` names in the repository at `dir`, resolved
/// locally and nowhere else.
///
/// # Errors
/// [`Error::Unresolved`] when it names no single commit.
pub fn resolve(dir: &Path, rev: &str) -> Result<String, Error> {
    let unresolved = || Error::Unresolved(format!("{rev} names no commit in {}", dir.display()));
    let found = match kind(dir) {
        Kind::Git => output(git(dir).args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ])),
        Kind::Jj => {
            output(jj(dir).args(["log", "--no-graph", "-r", rev, "-T", r#"commit_id ++ "\n""#]))
        }
    }
    .map_err(|_| unresolved())?;
    let mut lines = found.lines();
    match (lines.next(), lines.next()) {
        (Some(id), None) if !id.is_empty() => Ok(id.to_owned()),
        _ => Err(unresolved()),
    }
}

/// The full commit ID a workspace in `dir` stands on: git's `HEAD`, jj's
/// working-copy parent (its working copy is a commit of its own).
///
/// # Errors
/// [`Error::Unresolved`] when there is none yet.
pub fn head(dir: &Path) -> Result<String, Error> {
    resolve(dir, default_base(dir))
}

/// The branch (jj: bookmark) `base` names in `repo`, or with no base the
/// one checked out (jj: the one bookmark on the working-copy parent);
/// `None` for a commit, a detached head or more than one bookmark.
fn branch(repo: &Path, base: Option<&str>) -> Option<String> {
    let named = |text: String| {
        let mut names = text.lines().map(str::trim).filter(|l| !l.is_empty());
        match (names.next(), names.next()) {
            (Some(name), None) => Some(name.to_owned()),
            _ => None,
        }
    };
    match (kind(repo), base) {
        (Kind::Git, None) => output(git(repo).args(["symbolic-ref", "--quiet", "--short", "HEAD"]))
            .ok()
            .and_then(named),
        (Kind::Git, Some(base)) => run(git(repo).args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{base}"),
        ]))
        .ok()
        .map(|()| base.to_owned()),
        (Kind::Jj, None) => output(jj(repo).args([
            "log",
            "--no-graph",
            "-r",
            "@-",
            "-T",
            r#"local_bookmarks.map(|b| b.name()).join("\n")"#,
        ]))
        .ok()
        .and_then(named),
        (Kind::Jj, Some(base)) => {
            output(jj(repo).args(["bookmark", "list", "-T", r#"name ++ "\n""#, base]))
                .ok()
                .and_then(named)
                .filter(|name| name == base)
        }
    }
}

/// What a new workspace starts from when no base is given: git's `HEAD`,
/// jj's working-copy parent.
fn default_base(dir: &Path) -> &'static str {
    match kind(dir) {
        Kind::Git => "HEAD",
        Kind::Jj => "@-",
    }
}

/// A worktree of `repo` at `path` on the new branch (jj: workspace)
/// `name`, from `base` or the repository's default.
///
/// # Errors
/// The path exists, the base does not resolve locally, or git/jj fails.
pub fn worktree(
    repo: &Path,
    path: &Path,
    name: &str,
    base: Option<&str>,
) -> Result<Created, Error> {
    if path.exists() {
        return Err(Error::Exists(path.to_owned()));
    }
    let branch = branch(repo, base);
    let base = resolve(repo, base.unwrap_or(default_base(repo)))?;
    match kind(repo) {
        Kind::Git => {
            run(git(repo)
                .args(["worktree", "add", "--quiet", "-b", name])
                .arg(path)
                .arg(&base))?;
            Ok(Created {
                kind: Kind::Git,
                base,
                branch,
            })
        }
        Kind::Jj => {
            run(jj(repo)
                .args(["workspace", "add", "--name", name, "--revision", &base])
                .arg(path))?;
            Ok(Created {
                kind: Kind::Jj,
                base,
                branch,
            })
        }
    }
}

/// A detached worktree at `path` holding the parent workspace's current
/// state, uncommitted and untracked (not ignored) files included. The
/// parent's working tree, index and refs are not touched; in jj the
/// snapshot is a copy, not a descendant of the parent's working copy.
///
/// # Errors
/// The path exists, the parent has no commit yet, or git/jj fails.
pub fn snapshot(parent: &Path, path: &Path, name: &str) -> Result<Created, Error> {
    if path.exists() {
        return Err(Error::Exists(path.to_owned()));
    }
    match kind(parent) {
        Kind::Git => git_snapshot(parent, path),
        Kind::Jj => jj_snapshot(parent, path, name),
    }
}

fn git_snapshot(parent: &Path, path: &Path) -> Result<Created, Error> {
    let head = resolve(parent, "HEAD")?;
    let scratch = tempfile::tempdir().map_err(|source| Error::Io {
        path: std::env::temp_dir(),
        source,
    })?;
    let index = scratch.path().join("index");
    let with_index = |args: &[&str]| {
        let mut command = git(parent);
        command.args(args).env("GIT_INDEX_FILE", &index);
        command
    };
    run(&mut with_index(&["read-tree", &head]))?;
    run(&mut with_index(&["add", "--all"]))?;
    let tree = output(&mut with_index(&["write-tree"]))?.trim().to_owned();
    let commit = output(
        git(parent)
            .args(["commit-tree", &tree, "-p", &head, "-m", "Collie snapshot"])
            .envs([
                ("GIT_AUTHOR_NAME", "Collie"),
                ("GIT_AUTHOR_EMAIL", "collie@localhost"),
                ("GIT_COMMITTER_NAME", "Collie"),
                ("GIT_COMMITTER_EMAIL", "collie@localhost"),
            ]),
    )?
    .trim()
    .to_owned();
    run(git(parent)
        .args(["worktree", "add", "--quiet", "--detach"])
        .arg(path)
        .arg(&commit))?;
    Ok(Created {
        kind: Kind::Git,
        base: commit,
        // A snapshot is of no branch: it never lands.
        branch: None,
    })
}

fn jj_snapshot(parent: &Path, path: &Path, name: &str) -> Result<Created, Error> {
    // Reading `@` records the parent's working copy first.
    let current = resolve(parent, "@")?;
    // jj names the copy it made through `commit_summary`: marked, it is
    // told apart from any other sibling, also one made meanwhile.
    let mut duplicate = jj(parent);
    duplicate.args([
        "--config",
        &format!("templates.commit_summary=\"'{COPY_MARK}' ++ commit_id\""),
        "duplicate",
        &current,
    ]);
    let said = said(&mut duplicate)?;
    let copy = copy_named(&said).ok_or_else(|| Error::Command {
        command: describe(&duplicate),
        stderr: format!("no copy named in: {}", said.trim()),
    })?;
    run(jj(parent)
        .args(["workspace", "add", "--name", name, "--revision", &copy])
        .arg(path))?;
    Ok(Created {
        kind: Kind::Jj,
        base: copy,
        // A snapshot is of no branch: it never lands.
        branch: None,
    })
}

/// The workspace's changes since `base`: committed, staged, unstaged and
/// untracked (not ignored). The workspace's own index is not touched.
///
/// # Errors
/// git/jj fails.
pub fn diff(workspace: &Path, base: &str) -> Result<DiffView, Error> {
    let text = match kind(workspace) {
        Kind::Git => {
            let scratch = tempfile::tempdir().map_err(|source| Error::Io {
                path: std::env::temp_dir(),
                source,
            })?;
            let index = scratch.path().join("index");
            let with_index = |args: &[&str]| {
                let mut command = git(workspace);
                command.args(args).env("GIT_INDEX_FILE", &index);
                command
            };
            run(&mut with_index(&["read-tree", "HEAD"]))?;
            run(&mut with_index(&["add", "--all"]))?;
            output(&mut with_index(&[
                "-c",
                "core.quotePath=false",
                "diff",
                "--cached",
                "--no-ext-diff",
                "--no-color",
                "--find-renames",
                "--binary",
                base,
            ]))?
        }
        Kind::Jj => output(jj(workspace).args(["diff", "--git", "--from", base]))?,
    };
    Ok(DiffView {
        base: base.to_owned(),
        files: patch::files(&text),
        patch: text,
    })
}

/// Removes a workspace made by [`worktree`] or [`snapshot`].
///
/// # Errors
/// git/jj fails.
pub fn remove(workspace: &Path) -> Result<(), Error> {
    match kind(workspace) {
        Kind::Git => {
            let common = output(git(workspace).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ]))?;
            run(hidden("git")
                .arg("--git-dir")
                .arg(common.trim())
                .args(["worktree", "remove", "--force"])
                .arg(workspace))
        }
        Kind::Jj => {
            run(jj(workspace).args(["workspace", "forget"]))?;
            std::fs::remove_dir_all(workspace).map_err(|source| Error::Io {
                path: workspace.to_owned(),
                source,
            })
        }
    }
}

/// Gets rid of a disposable workspace (a snapshot): as [`remove`] does,
/// or, when git or jj cannot (the repository is gone, or it was never
/// registered), by deleting its directory. What `remove` said is returned
/// with the deletion, so it can be told.
///
/// # Errors
/// The directory is still there.
pub fn discard(workspace: &Path) -> Result<Option<Error>, Error> {
    let Err(refused) = remove(workspace) else {
        return Ok(None);
    };
    match std::fs::remove_dir_all(workspace) {
        Ok(()) => Ok(Some(refused)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(refused)),
        Err(source) => Err(Error::Io {
            path: workspace.to_owned(),
            source,
        }),
    }
}

fn git(dir: &Path) -> Command {
    let mut command = hidden("git");
    command.arg("-C").arg(dir);
    command
}

fn jj(dir: &Path) -> Command {
    let mut command = hidden("jj");
    command.arg("-R").arg(dir).args(["--color", "never"]);
    command
}

/// `program`, which on Windows never opens a window of its own, even when
/// started from a process without a console.
fn hidden(program: &str) -> Command {
    #[allow(unused_mut, reason = "only Windows changes it")]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// Windows' `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn describe(command: &Command) -> String {
    let mut text = command.get_program().to_string_lossy().into_owned();
    for arg in command.get_args() {
        text.push(' ');
        text.push_str(&arg.to_string_lossy());
    }
    text
}

fn run(command: &mut Command) -> Result<(), Error> {
    output(command).map(drop)
}

/// What marks the commit id of the copy in `jj duplicate`'s report.
const COPY_MARK: &str = "collie-copy:";

/// The one commit `report` marks with [`COPY_MARK`].
fn copy_named(report: &str) -> Option<String> {
    let mut named = report
        .split_whitespace()
        .filter_map(|word| word.strip_prefix(COPY_MARK))
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let copy = named.next()?;
    named.next().is_none().then(|| copy.to_owned())
}

/// Everything a command that must succeed said, stdout then stderr: jj
/// reports what it did on stderr.
fn said(command: &mut Command) -> Result<String, Error> {
    let out = command.output().map_err(|source| Error::Command {
        command: describe(command),
        stderr: source.to_string(),
    })?;
    if out.status.success() {
        let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
        said.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok(said)
    } else {
        Err(Error::Command {
            command: describe(command),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// Stdout of a command that must succeed.
fn output(command: &mut Command) -> Result<String, Error> {
    let out = command.output().map_err(|source| Error::Command {
        command: describe(command),
        stderr: source.to_string(),
    })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Command {
            command: describe(command),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

#[cfg(test)]
mod copy_tests {
    use super::copy_named;

    #[test]
    fn the_copy_is_the_one_commit_marked() {
        let id = "fbbeca1a1b51deb0f7c658f0bff38895ecb33a51";
        assert_eq!(
            copy_named(&format!("Duplicated aaaeeb238327 as collie-copy:{id}\n")).as_deref(),
            Some(id)
        );
        assert_eq!(copy_named("Duplicated aaaeeb238327 as kxyz 9abc\n"), None);
        assert_eq!(
            copy_named(&format!("collie-copy:{id} collie-copy:{id}")),
            None,
            "two marked: which is unclear"
        );
        assert_eq!(copy_named("collie-copy: x"), None);
    }
}
