//! Starting a spawned session (design §6): its workspace, then its worker.
//! The worker detaches itself; collied only reaps the process it started
//! and never holds its lifetime. Also listing an agent's own sessions,
//! with a worker that lives only as long as that.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode};
use core_schema::hex::hex;
use core_schema::ids::SessionId;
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

/// Makes the workspace. Blocking: git and jj run to completion.
///
/// # Errors
/// What git or jj said, or why the plan cannot work.
pub fn prepare(root: &Path, plan: &Plan) -> Result<Workspace, String> {
    let name = format!("collie-{}", hex(&plan.session.0));
    let Some(dir) = workspace_dir(root, plan.mode, plan.session) else {
        // Beside the parent, in its directory: the diff is taken from where
        // it stood at the spawn, when it is a repository at all.
        let base = vcs::resolve(&plan.source, "HEAD").ok();
        return Ok(Workspace {
            mode: WorkspaceMode::Direct,
            path: plan.source.to_string_lossy().into_owned(),
            base,
            dirs: Vec::new(),
        });
    };
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let made = match plan.mode {
        WorkspaceMode::Worktree => vcs::worktree(&plan.source, &dir, &name, plan.base.as_deref()),
        WorkspaceMode::Snapshot => vcs::snapshot(&plan.source, &dir, &name),
        WorkspaceMode::Direct => unreachable!("handled above"),
    }
    .map_err(|e| e.to_string())?;
    Ok(Workspace {
        mode: plan.mode,
        path: dir.to_string_lossy().into_owned(),
        base: Some(made.base),
        dirs: Vec::new(),
    })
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
    if let Some(parent) = launch.parent {
        command.args(["--parent", &parent.text()]);
    }
    if let Some(budget) = launch.budget {
        command.args([
            "--budget",
            &format!("{}:{}", budget.remaining_depth, budget.root.text()),
        ]);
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
const LISTING: std::time::Duration = std::time::Duration::from_secs(45);

/// The sessions the agent run by `command` keeps itself (`only`: those of
/// one directory), as `acp-worker list` finds them, run in `cwd`. The
/// worker is killed if collied stops waiting.
///
/// # Errors
/// The worker could not run, or said nothing that reads as a listing.
pub async fn list(
    worker: &Path,
    cwd: &Path,
    only: Option<&str>,
    command: &[String],
) -> Result<Listing, String> {
    let (program, args) = command.split_first().ok_or("the agent has no command")?;
    let mut list = tokio::process::Command::new(worker);
    list.arg("list").arg("--cwd").arg(cwd);
    if let Some(only) = only {
        list.args(["--only", only]);
    }
    list.arg("--")
        .arg(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // No window of its own on the host's screen.
    #[cfg(windows)]
    list.creation_flags(0x0800_0000);
    let child = list
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", worker.display()))?;
    let out = tokio::time::timeout(LISTING, child.wait_with_output())
        .await
        .map_err(|_| format!("the listing took longer than {LISTING:?}"))?
        .map_err(|e| format!("the listing failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "the listing failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    core_schema::codec::decode(&out.stdout).map_err(|e| format!("the listing is unreadable: {e}"))
}
