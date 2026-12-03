//! A session's worktree (design §6): the standard `git worktree add`, or
//! `jj workspace add` in a jj repository. The repository's hooks, filters
//! and LFS run as they always do: Cockpit trusts the agent harness and the
//! repositories it works in (design, "安全边界").

use std::path::PathBuf;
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
}

/// Creates the worktree.
///
/// # Errors
/// The path exists, or git/jj fails.
pub fn create(spec: &Spec) -> Result<Kind, Error> {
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
    let mut add = Command::new("git");
    add.arg("-C")
        .arg(&spec.repo)
        .args(["worktree", "add", "--quiet", "-b"])
        .arg(&spec.branch)
        .arg(&spec.path);
    if let Some(base) = &spec.base {
        add.arg(base);
    }
    run(&mut add)?;
    Ok(Kind::Git)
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
