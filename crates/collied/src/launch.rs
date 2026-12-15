//! Starting a spawned session (design §6): its workspace, then its worker.
//! The worker detaches itself; collied only reaps the process it started
//! and never holds its lifetime. Also listing an agent's own sessions,
//! with a worker that lives only as long as that.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode, WorkspaceSource};
use core_schema::control::AgentSession;
use core_schema::event::Closed;
use core_schema::hex::hex;
use core_schema::ids::SessionId;
use core_schema::run::RunMember;
use core_schema::worker::Listing;

/// Where a new session will work, from where its parent works.
#[derive(Clone, Debug)]
pub struct Plan {
    pub session: SessionId,
    pub mode: WorkspaceMode,
    /// Worktree: the repository; Direct and Snapshot: the parent's
    /// workspace.
    pub source: PathBuf,
    /// Worktree: what to start from.
    pub base: Option<String>,
}

/// The directory a spawned session's workspace gets under the data root.
#[must_use]
pub fn workspace_dir(root: &Path, mode: WorkspaceMode, session: SessionId) -> Option<PathBuf> {
    let kind = match mode {
        WorkspaceMode::Direct => return None,
        WorkspaceMode::Worktree => "worktrees",
        WorkspaceMode::Snapshot => "snapshots",
    };
    Some(root.join("workspaces").join(kind).join(hex(&session.0)))
}

/// The directory of `session`'s worktree under the data root.
#[must_use]
pub fn worktree_dir(root: &Path, session: SessionId) -> PathBuf {
    root.join("workspaces")
        .join("worktrees")
        .join(hex(&session.0))
}

/// Makes the workspace. Blocking: git and jj run to completion.
///
/// # Errors
/// What git or jj said, or why the plan cannot work.
pub fn prepare(root: &Path, plan: &Plan) -> Result<Workspace, String> {
    let name = own_branch(plan.session);
    let Some(dir) = workspace_dir(root, plan.mode, plan.session) else {
        // Beside the parent, in its directory: the diff is taken from where
        // it stood at the spawn, when it is a repository at all.
        let base = vcs::head(&plan.source).ok();
        return Ok(Workspace {
            mode: WorkspaceMode::Direct,
            path: plan.source.to_string_lossy().into_owned(),
            base,
            dirs: Vec::new(),
            source: None,
        });
    };
    if plan.mode == WorkspaceMode::Worktree {
        let from =
            vcs::start_point(&plan.source, plan.base.as_deref()).map_err(|e| e.to_string())?;
        return worktree(root, plan.session, &plan.source, &from);
    }
    make_parent(&dir)?;
    let made = vcs::snapshot(&plan.source, &dir, &name).map_err(|e| e.to_string())?;
    Ok(Workspace {
        mode: WorkspaceMode::Snapshot,
        path: dir.to_string_lossy().into_owned(),
        base: Some(made.base),
        dirs: Vec::new(),
        // A snapshot never lands.
        source: None,
    })
}

/// The name of a session's own branch (jj: workspace).
#[must_use]
pub fn own_branch(session: SessionId) -> String {
    format!("collie-{}", hex(&session.0))
}

/// Makes `session`'s worktree of `repo`, from `from`. Blocking.
///
/// # Errors
/// What git or jj said.
pub fn worktree(
    root: &Path,
    session: SessionId,
    repo: &Path,
    from: &vcs::StartPoint,
) -> Result<Workspace, String> {
    let dir = worktree_dir(root, session);
    make_parent(&dir)?;
    let made = vcs::worktree(repo, &dir, &own_branch(session), from).map_err(|e| e.to_string())?;
    Ok(Workspace {
        mode: WorkspaceMode::Worktree,
        path: dir.to_string_lossy().into_owned(),
        base: Some(made.base),
        dirs: Vec::new(),
        source: Some(WorkspaceSource {
            repo: repo.to_string_lossy().into_owned(),
            branch: made.branch,
        }),
    })
}

fn make_parent(dir: &Path) -> Result<(), String> {
    match dir.parent() {
        Some(parent) => {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))
        }
        None => Ok(()),
    }
}

/// What a worker is started with.
#[derive(Clone, Debug)]
pub struct Launch {
    pub root: PathBuf,
    /// The acp-worker program.
    pub worker: PathBuf,
    pub session: SessionId,
    pub agent: String,
    pub command: Vec<String>,
    /// `None` for a session a person started: the root of its own tree.
    pub parent: Option<SessionRef>,
    pub budget: Option<SpawnBudget>,
    /// The parallel run it is a member of.
    pub run: Option<RunMember>,
    /// The herdr core serving the agent's terminals.
    pub hc: PathBuf,
}

/// Starts the worker; its stderr goes to `logs/workers/<session>.log`.
///
/// # Errors
/// The program or its log cannot be opened, or it cannot be started.
pub fn start(launch: &Launch, workspace: &Workspace) -> Result<tokio::process::Child, String> {
    let id = hex(&launch.session.0);
    let logs = launch.root.join("logs").join("workers");
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    let log_path = logs.join(format!("{id}.log"));
    let log =
        std::fs::File::create(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    let mode = match workspace.mode {
        WorkspaceMode::Direct => "direct",
        WorkspaceMode::Worktree => "worktree",
        WorkspaceMode::Snapshot => "snapshot",
    };
    let (program, args) = launch
        .command
        .split_first()
        .ok_or("the agent has no command")?;
    let mut command = tokio::process::Command::new(&launch.worker);
    command
        .arg("run")
        .arg("--root")
        .arg(&launch.root)
        .args(["--session", &id, "--agent", &launch.agent, "--cwd"])
        .arg(&workspace.path)
        .args(["--workspace", mode]);
    if let Some(base) = &workspace.base {
        command.args(["--base", base]);
    }
    if let Some(source) = &workspace.source {
        command.arg("--repo").arg(&source.repo);
        if let Some(branch) = &source.branch {
            command.args(["--branch", branch]);
        }
    }
    if let Some(parent) = launch.parent {
        command.args(["--parent", &parent.text()]);
    }
    if let Some(budget) = launch.budget {
        command.args([
            "--budget",
            &format!("{}:{}", budget.remaining_depth, budget.root.text()),
        ]);
    }
    if let Some(run) = launch.run {
        command.args(["--run", &run.text()]);
    }
    command
        .arg("--hc")
        .arg(&launch.hc)
        .arg("--")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .kill_on_drop(false);
    spawn(&mut command).map_err(|e| format!("cannot start the worker: {e}"))
}

#[cfg(unix)]
fn spawn(command: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    // The worker starts its own session (acp-worker's `detach`).
    command.spawn()
}

/// Starts the worker on its own (design §6): no console shared with
/// collied, no Ctrl+C from its group, and out of any job collied runs in,
/// so ending collied's scheduled task leaves the worker running. A job that
/// forbids leaving it refuses with "access denied"; the worker then starts
/// inside it.
#[cfg(windows)]
fn spawn(command: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const ERROR_ACCESS_DENIED: i32 = 5;
    let alone = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    command.creation_flags(alone | CREATE_BREAKAWAY_FROM_JOB);
    match command.spawn() {
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
            command.creation_flags(alone);
            command.spawn()
        }
        spawned => spawned,
    }
}

/// The longest a listing may take: the worker gives up on the agent
/// sooner, and says so.
const LISTING: Duration = Duration::from_secs(45);

/// The longest an import may take: a long history replays for a while.
const IMPORTING: Duration = Duration::from_secs(300);

/// The longest closing a session's log may take.
const CLOSING: Duration = Duration::from_secs(60);

/// Runs `acp-worker <args>`, then `-- <agent>` when there is one, in `cwd`
/// for at most `limit`: what it wrote on stdout. It is killed if collied
/// stops waiting, and what it wrote on stderr says why it failed.
async fn one_shot(
    worker: &Path,
    cwd: &Path,
    args: &[&OsStr],
    agent: Option<&[String]>,
    limit: Duration,
    what: &str,
) -> Result<Vec<u8>, String> {
    let mut run = tokio::process::Command::new(worker);
    run.args(args);
    if let Some(command) = agent {
        let (program, agent_args) = command.split_first().ok_or("the agent has no command")?;
        run.arg("--").arg(program).args(agent_args);
    }
    run.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // No window of its own on the host's screen.
    #[cfg(windows)]
    run.creation_flags(0x0800_0000);
    let child = run
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", worker.display()))?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| format!("the {what} took longer than {limit:?}"))?
        .map_err(|e| format!("the {what} failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the {what} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// The sessions the agent run by `command` keeps itself (`only`: those of
/// one directory), as `acp-worker list` finds them, run in `cwd`.
///
/// # Errors
/// The worker could not run, or said nothing that reads as a listing.
pub async fn list(
    worker: &Path,
    cwd: &Path,
    only: Option<&str>,
    command: &[String],
) -> Result<Listing, String> {
    let mut args: Vec<&OsStr> = vec!["list".as_ref(), "--cwd".as_ref(), cwd.as_os_str()];
    if let Some(only) = only {
        args.extend([OsStr::new("--only"), OsStr::new(only)]);
    }
    let out = one_shot(worker, cwd, &args, Some(command), LISTING, "listing").await?;
    core_schema::codec::decode(&out).map_err(|e| format!("the listing is unreadable: {e}"))
}

/// Writes in `session`'s log that it ended for good, as `acp-worker close`
/// does; closing a closed session changes nothing. Only while no worker
/// runs it.
///
/// # Errors
/// The worker could not run, or could not write the log.
pub async fn close(
    worker: &Path,
    root: &Path,
    session: SessionId,
    closed: &Closed,
) -> Result<(), String> {
    let session = hex(&session.0);
    let mut args: Vec<&OsStr> = vec![
        "close".as_ref(),
        "--root".as_ref(),
        root.as_os_str(),
        "--session".as_ref(),
        session.as_ref(),
    ];
    match closed {
        Closed::Landed { commit, into } => args.extend([
            OsStr::new("--ended"),
            OsStr::new("landed"),
            OsStr::new("--commit"),
            OsStr::new(commit),
            OsStr::new("--into"),
            OsStr::new(into),
        ]),
        Closed::Discarded { kept } => {
            args.extend([OsStr::new("--ended"), OsStr::new("discarded")]);
            if let Some(kept) = kept {
                args.extend([OsStr::new("--kept"), OsStr::new(kept)]);
            }
        }
    }
    one_shot(worker, root, &args, None, CLOSING, "closing")
        .await
        .map(drop)
}

/// Writes the title its user gave `session` (`None` takes it back), as
/// `acp-worker retitle` does; writing the title it has changes nothing.
/// Only while no worker runs it: the child claims it, and refuses if one
/// does.
///
/// # Errors
/// The worker could not run, or could not write the log.
pub async fn retitle(
    worker: &Path,
    root: &Path,
    session: SessionId,
    title: Option<&str>,
) -> Result<(), String> {
    let session = hex(&session.0);
    let mut args: Vec<&OsStr> = vec![
        "retitle".as_ref(),
        "--root".as_ref(),
        root.as_os_str(),
        "--session".as_ref(),
        session.as_ref(),
    ];
    if let Some(title) = title {
        args.extend([OsStr::new("--title"), OsStr::new(title)]);
    }
    one_shot(worker, root, &args, None, CLOSING, "renaming")
        .await
        .map(drop)
}

/// Makes `session` of the agent's own session `listed`, with its history,
/// as `acp-worker import` does: its log is in the store once this
/// returns, and nowhere if it fails.
///
/// # Errors
/// The worker could not run, or the agent would not replay the session.
pub async fn import(launch: &Launch, listed: &AgentSession) -> Result<(), String> {
    let cwd = Path::new(&listed.cwd);
    let session = hex(&launch.session.0);
    let base = vcs::head(cwd).ok();
    let mut args: Vec<&OsStr> = vec![
        "import".as_ref(),
        "--root".as_ref(),
        launch.root.as_os_str(),
        "--session".as_ref(),
        session.as_ref(),
        "--agent".as_ref(),
        launch.agent.as_ref(),
        "--cwd".as_ref(),
        cwd.as_os_str(),
        "--agent-session".as_ref(),
        listed.id.as_ref(),
    ];
    if let Some(title) = &listed.title {
        args.extend([OsStr::new("--title"), OsStr::new(title)]);
    }
    if let Some(base) = &base {
        args.extend([OsStr::new("--base"), OsStr::new(base)]);
    }
    for dir in &listed.dirs {
        args.extend([OsStr::new("--dir"), OsStr::new(dir)]);
    }
    one_shot(
        &launch.worker,
        cwd,
        &args,
        Some(&launch.command),
        IMPORTING,
        "import",
    )
    .await
    .map(drop)
}
