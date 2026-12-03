//! Starting a spawned session (design §6): its workspace, then its worker.
//! The worker detaches itself; cockpitd only reaps the process it started
//! and never holds its lifetime.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode};
use core_schema::hex::hex;
use core_schema::ids::SessionId;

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
    let name = format!("cockpit-{}", hex(&plan.session.0));
    let Some(dir) = workspace_dir(root, plan.mode, plan.session) else {
        // Beside the parent, in its directory: the diff is taken from where
        // it stood at the spawn, when it is a repository at all.
        let base = vcs::resolve(&plan.source, "HEAD").ok();
        return Ok(Workspace {
            mode: WorkspaceMode::Direct,
            path: plan.source.to_string_lossy().into_owned(),
            base,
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
    })
}

/// What a worker is started with.
#[derive(Clone, Debug)]
pub struct Launch {
    pub root: PathBuf,
    pub session: SessionId,
    pub agent: String,
    pub command: Vec<String>,
    pub parent: SessionRef,
    pub budget: SpawnBudget,
    /// The herdr core serving the agent's terminals.
    pub hc: PathBuf,
}

/// The acp-worker beside this program.
fn worker_program() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find cockpitd: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| format!("{} has no directory", exe.display()))?;
    Ok(dir.join(format!("acp-worker{}", std::env::consts::EXE_SUFFIX)))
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
    let mut command = tokio::process::Command::new(worker_program()?);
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
    command
        .args(["--parent", &launch.parent.text()])
        .args([
            "--budget",
            &format!(
                "{}:{}",
                launch.budget.remaining_depth,
                launch.budget.root.text()
            ),
        ])
        .arg("--hc")
        .arg(&launch.hc)
        .arg("--")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .kill_on_drop(false);
    command
        .spawn()
        .map_err(|e| format!("cannot start the worker: {e}"))
}
