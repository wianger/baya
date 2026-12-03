//! A session's worktree (design §6): created without running anything the
//! repository brings along. No hook runs (`core.hooksPath` points at an
//! empty directory) and no filter driver runs (each one is overridden to
//! pass content through; Git LFS leaves pointers). A jj repository gets a
//! jj workspace instead.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub repo: PathBuf,
    /// Where the worktree goes; must not exist.
    pub path: PathBuf,
    /// The new branch (git) or workspace name (jj).
    pub branch: String,
    /// What the branch starts from; the repository's HEAD if `None`.
    pub base: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Git,
    Jj,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} already exists", .0.display())]
    Exists(PathBuf),
    #[error("`{command}` failed: {stderr}")]
    Command { command: String, stderr: String },
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Creates the worktree. `empty_hooks` is a directory this function keeps
/// empty.
///
/// # Errors
/// The path exists, or git/jj fails.
pub fn create(spec: &Spec, empty_hooks: &Path) -> Result<Kind, Error> {
    if spec.path.exists() {
        return Err(Error::Exists(spec.path.clone()));
    }
    if spec.repo.join(".jj").is_dir() {
        let mut jj = Command::new("jj");
        jj.arg("-R")
            .arg(&spec.repo)
            .args(["workspace", "add", "--name", &spec.branch]);
        if let Some(base) = &spec.base {
            jj.args(["--revision", base]);
        }
        jj.arg(&spec.path);
        run(&mut jj)?;
        return Ok(Kind::Jj);
    }
    empty_dir(empty_hooks)?;
    let hooks = format!("core.hooksPath={}", empty_hooks.display());
    let mut add = Command::new("git");
    add.arg("-C")
        .arg(&spec.repo)
        .args([
            "-c",
            &hooks,
            "worktree",
            "add",
            "--quiet",
            "--no-checkout",
            "-b",
        ])
        .arg(&spec.branch)
        .arg(&spec.path);
    if let Some(base) = &spec.base {
        add.arg(base);
    }
    run(&mut add)?;
    let mut checkout = Command::new("git");
    checkout.arg("-C").arg(&spec.path).args(["-c", &hooks]);
    for name in filters(&spec.path)? {
        checkout.args([
            "-c",
            &format!("filter.{name}.process="),
            "-c",
            &format!("filter.{name}.smudge=cat"),
            "-c",
            &format!("filter.{name}.required=false"),
        ]);
    }
    checkout
        .args(["checkout", "--force", "--quiet"])
        .env("GIT_LFS_SKIP_SMUDGE", "1");
    run(&mut checkout)?;
    Ok(Kind::Git)
}

/// Every filter driver the checkout could run: configured anywhere, or
/// named by an attributes file in the commit or the repository.
fn filters(worktree: &Path) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(worktree).args(args);
        command
    };
    // Exit status 1 means no such keys.
    let configured = output(
        &mut git(&["config", "--get-regexp", r"^filter\..*\..*$"]),
        &[1],
    )?;
    for line in configured.lines() {
        if let Some(name) = line
            .split_whitespace()
            .next()
            .and_then(|key| key.strip_prefix("filter."))
            .and_then(|rest| rest.rsplit_once('.'))
            .map(|(name, _)| name)
        {
            names.insert(name.to_owned());
        }
    }
    let mut texts = Vec::new();
    let listed = output(
        &mut git(&["ls-tree", "-r", "-z", "--name-only", "HEAD"]),
        &[],
    )?;
    for file in listed
        .split('\0')
        .filter(|f| *f == ".gitattributes" || f.ends_with("/.gitattributes"))
    {
        texts.push(output(&mut git(&["show", &format!("HEAD:{file}")]), &[])?);
    }
    let common = output(
        &mut git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
        &[],
    )?;
    let info = Path::new(common.trim()).join("info").join("attributes");
    match std::fs::read_to_string(&info) {
        Ok(text) => texts.push(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(Error::Io { path: info, source }),
    }
    for text in texts {
        for token in text.lines().flat_map(str::split_whitespace) {
            if let Some(name) = token.strip_prefix("filter=") {
                names.insert(name.to_owned());
            }
        }
    }
    Ok(names)
}

fn empty_dir(dir: &Path) -> Result<(), Error> {
    let io = |source| Error::Io {
        path: dir.to_owned(),
        source,
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let path = entry.map_err(io)?.path();
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        removed.map_err(|source| Error::Io { path, source })?;
    }
    Ok(())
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
    output(command, &[]).map(drop)
}

/// Stdout of a command that must succeed (or exit with one of `allowed`).
fn output(command: &mut Command, allowed: &[i32]) -> Result<String, Error> {
    let out = command.output().map_err(|source| Error::Command {
        command: describe(command),
        stderr: source.to_string(),
    })?;
    let fine = out.status.success() || out.status.code().is_some_and(|c| allowed.contains(&c));
    if fine {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Command {
            command: describe(command),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}
