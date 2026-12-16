//! Session workspaces (design §6): worktrees, snapshots and diffs, in git
//! repositories and jj repositories alike. Everything runs the standard
//! commands as the current user: the repository's hooks, filters and LFS
//! behave as they always do (design, "安全边界").

mod guard;
mod land;
mod patch;
mod retire;

pub use land::{Integration, Landed, Landing, land};
pub use retire::{AtRisk, at_risk, discard_worktree, kept, retire};

use std::path::{Path, PathBuf};
use std::process::Command;

use core_schema::collab::{DiffView, FileChange};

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
    #[error("the workspace changed since it was reviewed")]
    Changed,
    /// Conflicts not resolved, in these paths: nothing is done.
    #[error("conflicts are not resolved in {}", .0.join(", "))]
    Conflicted(Vec<String>),
    /// Staged content unlike both the commit and the files, in these
    /// paths, which committing the files would lose: nothing is done.
    #[error("staged changes unlike the files themselves in {}", .0.join(", "))]
    Staged(Vec<String>),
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

/// Where worktrees start: a commit, resolved once, and the branch (jj:
/// bookmark) that named it, which their work lands on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartPoint {
    /// The full commit ID.
    pub base: String,
    /// The branch named as the base, or the one checked out when none
    /// was; `None` for a commit, or a detached head.
    pub branch: Option<String>,
}

/// Resolves `base`, or the repository's default, to where worktrees of
/// `repo` start. Nothing is fetched.
///
/// # Errors
/// The base does not resolve locally.
pub fn start_point(repo: &Path, base: Option<&str>) -> Result<StartPoint, Error> {
    Ok(StartPoint {
        branch: branch(repo, base),
        base: resolve(repo, base.unwrap_or(default_base(repo)))?,
    })
}

/// A worktree of `repo` at `path` on the new branch (jj: workspace)
/// `name`, from `from`.
///
/// # Errors
/// The path exists, or git/jj fails.
pub fn worktree(repo: &Path, path: &Path, name: &str, from: &StartPoint) -> Result<Created, Error> {
    if path.exists() {
        return Err(Error::Exists(path.to_owned()));
    }
    let kind = kind(repo);
    match kind {
        Kind::Git => run(git(repo)
            .args(["worktree", "add", "--quiet", "-b", name])
            .arg(path)
            .arg(&from.base))?,
        Kind::Jj => run(jj(repo)
            .args(["workspace", "add", "--name", name, "--revision", &from.base])
            .arg(path))?,
    }
    Ok(Created {
        kind,
        base: from.base.clone(),
        branch: from.branch.clone(),
    })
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

/// The workspace's files as they are, committed or not, untracked ones
/// included (ignored ones not): a tree in git, a commit in jj. What
/// [`changes`] and [`patch`] compare its base with, so the files listed
/// and the patches read later are of one moment. The workspace's index
/// and working copy are not touched; git writes the objects it needs.
///
/// # Errors
/// git/jj fails.
pub fn state(workspace: &Path) -> Result<String, Error> {
    let id = match kind(workspace) {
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
            output(&mut with_index(&["write-tree"]))?
        }
        // Reading the working copy's commit snapshots it.
        Kind::Jj => {
            output(jj(workspace).args(["log", "--no-graph", "-r", "@", "-T", "commit_id"]))?
        }
    };
    let id = id.trim();
    if is_id(id) {
        Ok(id.to_owned())
    } else {
        Err(Error::Unresolved(format!(
            "no state of {}",
            workspace.display()
        )))
    }
}

/// Whether `text` is a full object id, as [`state`] gives: the only thing
/// taken for one, so it is never read as an option or a revset.
#[must_use]
pub fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What changed from `base` to `at` (a [`state`]): renames found, the
/// patch read as it comes and never held.
///
/// # Errors
/// `at` is not an id, or git/jj fails.
pub fn changes(workspace: &Path, base: &str, at: &str) -> Result<Vec<FileChange>, Error> {
    let mut files = patch::Files::default();
    stream(&mut between(workspace, base, at)?, |line| {
        files.line(line);
        true
    })?;
    Ok(files.finish())
}

/// One file's patch from `base` to `at`, renames and copies with where
/// they came from, cut at `limit` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub text: Vec<u8>,
    /// More followed `limit`.
    pub cut: bool,
}

/// The patch of `path` (and `from`, where it came from) between `base`
/// and `at`.
///
/// # Errors
/// `at` is not an id, or git/jj fails.
pub fn patch(
    workspace: &Path,
    (base, at): (&str, &str),
    (path, from): (&str, Option<&str>),
    limit: usize,
) -> Result<Patch, Error> {
    let mut command = between(workspace, base, at)?;
    command.arg("--");
    for path in std::iter::once(path).chain(from) {
        match kind(workspace) {
            Kind::Git => command.arg(path),
            Kind::Jj => command.arg(format!("root-file:\"{}\"", fileset_escape(path))),
        };
    }
    let mut text = Vec::new();
    let mut cut = false;
    stream(&mut command, |line| {
        if text.len() + line.len() + 1 > limit {
            cut = true;
            return false;
        }
        text.extend_from_slice(line);
        text.push(b'\n');
        true
    })?;
    Ok(Patch { text, cut })
}

/// A file as it is in a state of a workspace (a [`state`] or a commit),
/// read as git or jj gives it. Dropped before its end, the reading stops.
#[derive(Debug)]
pub struct FileAt {
    child: std::process::Child,
    out: std::process::ChildStdout,
    said: Option<std::thread::JoinHandle<String>>,
    command: String,
}

impl std::io::Read for FileAt {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.out.read(buf)?;
        if n == 0 && !buf.is_empty() {
            let status = self.child.wait()?;
            let stderr = self
                .said
                .take()
                .and_then(|s| s.join().ok())
                .unwrap_or_default();
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "`{}` failed: {}",
                    self.command,
                    stderr.trim()
                )));
            }
        }
        Ok(n)
    }
}

impl Drop for FileAt {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `path` (from the workspace's root) as it is in `at`.
///
/// # Errors
/// `at` is not an id, or is no longer kept; or git/jj cannot start. That
/// `path` is not in `at` shows when it is read.
pub fn file_at(workspace: &Path, at: &str, path: &str) -> Result<FileAt, Error> {
    use std::io::Read as _;
    use std::process::Stdio;
    if !is_id(at) {
        return Err(Error::Unresolved(format!("{at} is not a commit id")));
    }
    let mut command = match kind(workspace) {
        Kind::Git => {
            // Gone once collected: said so, apart from a path not in it.
            let mut exists = git(workspace);
            exists.args(["cat-file", "-e", at]);
            if output(&mut exists).is_err() {
                return Err(Error::Unresolved(format!("{at} is no longer kept")));
            }
            let mut command = git(workspace);
            command
                .args(["cat-file", "blob"])
                .arg(format!("{at}:{path}"));
            command
        }
        Kind::Jj => {
            let mut command = jj(workspace);
            command
                .args(["file", "show", "-r", at])
                .arg(format!("root-file:\"{}\"", fileset_escape(path)));
            command
        }
    };
    let described = describe(&command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Command {
            command: described.clone(),
            stderr: e.to_string(),
        })?;
    let (Some(mut stderr), Some(out)) = (child.stderr.take(), child.stdout.take()) else {
        unreachable!("both were piped");
    };
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    Ok(FileAt {
        child,
        out,
        said: Some(said),
        command: described,
    })
}

/// The workspace's changes since `base`, with their patch, file by file
/// as long as it stays within `budget` bytes: what an agent reads of
/// another session's work. Every file is listed; one whose part does not
/// fit is left out of the patch, and those after it still go in if they
/// fit. Read a line at a time: no more than the budget is held.
///
/// # Errors
/// git/jj fails.
pub fn diff(workspace: &Path, base: &str, budget: usize) -> Result<DiffView, Error> {
    let at = state(workspace)?;
    let mut files = patch::Files::default();
    let mut kept = Vec::new();
    // The file's part being read, while it may still fit.
    let mut part = Some(Vec::new());
    let mut cut = false;
    let mut close = |part: &mut Option<Vec<u8>>, kept: &mut Vec<u8>| {
        match part.take() {
            Some(whole) => kept.extend_from_slice(&whole),
            None => cut = true,
        }
        *part = Some(Vec::new());
    };
    stream(&mut between(workspace, base, &at)?, |line| {
        files.line(line);
        if line.starts_with(b"diff --git ") {
            close(&mut part, &mut kept);
        }
        if let Some(bytes) = &mut part {
            bytes.extend_from_slice(line);
            bytes.push(b'\n');
            if kept.len() + bytes.len() > budget {
                part = None;
            }
        }
        true
    })?;
    close(&mut part, &mut kept);
    let files = files.finish();
    let left_out = if cut {
        let given: std::collections::BTreeSet<String> =
            patch::files(&kept).into_iter().map(|f| f.path).collect();
        files
            .iter()
            .filter(|f| !given.contains(&f.path))
            .map(|f| f.path.clone())
            .collect()
    } else {
        Vec::new()
    };
    Ok(DiffView {
        base: base.to_owned(),
        files,
        patch: String::from_utf8_lossy(&kept).into_owned(),
        left_out,
    })
}

/// The command writing the git-format patch from `base` to `at`: paths
/// after it are literal, never patterns.
fn between(workspace: &Path, base: &str, at: &str) -> Result<Command, Error> {
    if !is_id(base) || !is_id(at) {
        return Err(Error::Unresolved(format!(
            "{base}..{at} are not commit ids"
        )));
    }
    Ok(match kind(workspace) {
        Kind::Git => {
            // At the repository's root: a workspace below it (a session
            // started in a subdirectory) reads and names paths from there.
            let top = output(git(workspace).args(["rev-parse", "--show-toplevel"]))?;
            let mut command = git(Path::new(top.trim()));
            command.args([
                "--literal-pathspecs",
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--find-renames",
                // Whatever the repository's settings: paths from its root,
                // under the prefixes read.
                "--no-relative",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                base,
                at,
            ]);
            command
        }
        Kind::Jj => {
            let mut command = jj(workspace);
            command.args(["diff", "--git", "--from", base, "--to", at]);
            command
        }
    })
}

/// `path` as the inside of a jj string literal.
pub(crate) fn fileset_escape(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '"' | '\\' => {
                escaped.push('\\');
                escaped.push(c);
            }
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Runs `command`, handing `each` its stdout a line at a time, without
/// the newline, until it returns false: the command is then stopped, and
/// what it would have said after is not wanted.
fn stream(command: &mut Command, mut each: impl FnMut(&[u8]) -> bool) -> Result<(), Error> {
    use std::io::{BufRead as _, Read as _};
    use std::process::Stdio;
    let failed = |command: &Command, stderr: String| Error::Command {
        command: describe(command),
        stderr,
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| failed(command, e.to_string()))?;
    // Read apart, so a command saying much on stderr never stalls.
    let mut stderr = child.stderr.take().expect("piped");
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("piped"));
    let mut line = Vec::new();
    let mut stopped = false;
    loop {
        line.clear();
        match stdout.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let text = line.strip_suffix(b"\n").unwrap_or(&line);
                if !each(text) {
                    stopped = true;
                    break;
                }
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(command, e.to_string()));
            }
        }
    }
    if stopped {
        let _ = child.kill();
    }
    drop(stdout);
    let status = child.wait().map_err(|e| failed(command, e.to_string()))?;
    let stderr = said.join().unwrap_or_default();
    if stopped || status.success() {
        Ok(())
    } else {
        Err(failed(command, stderr.trim().to_owned()))
    }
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

pub(crate) fn git(dir: &Path) -> Command {
    let mut command = hidden("git");
    command.arg("-C").arg(dir);
    command
}

pub(crate) fn jj(dir: &Path) -> Command {
    let mut command = hidden("jj");
    // Run in the workspace too: the paths jj prints are relative to where
    // it runs.
    command
        .current_dir(dir)
        .arg("-R")
        .arg(dir)
        .args(["--color", "never"]);
    command
}

/// `program`, which on Windows never opens a window of its own, even when
/// started from a process without a console.
pub(crate) fn hidden(program: &str) -> Command {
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

pub(crate) fn describe(command: &Command) -> String {
    let mut text = command.get_program().to_string_lossy().into_owned();
    for arg in command.get_args() {
        text.push(' ');
        text.push_str(&arg.to_string_lossy());
    }
    text
}

pub(crate) fn run(command: &mut Command) -> Result<(), Error> {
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
pub(crate) fn output(command: &mut Command) -> Result<String, Error> {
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
