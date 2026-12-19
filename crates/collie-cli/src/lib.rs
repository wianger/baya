//! collie command-line tool:
//! - `service` installs collied to start at login and after a crash;
//! - `update` replaces the host's programs with the newest signed release;
//! - `reset-store` deletes the session logs another build wrote, so that
//!   collied starts again (design: P1 fail-fast, zero compatibility);
//! - `screen setup` readies Sunshine for the remote desktop (§8).

pub mod ready;
pub mod screen;
pub mod service;
pub mod setup;
pub mod update;
mod wsl;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use core_schema::hex::hex;
use ipc_local::presence::{self, Found, RootLock};
use store_sqlite::{Mismatch, Stale, StoreRoot};

/// Where this host's programs are installed: the directory holding the
/// launchers when this program runs from a version directory, else its own
/// (a first install, or a build run in place).
///
/// # Errors
/// This program cannot be found.
pub fn programs_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find collie itself: {e}"))?;
    if let Some((dir, _)) = collie_config::install::installed(&exe) {
        return Ok(dir);
    }
    exe.parent()
        .map(Path::to_owned)
        .ok_or_else(|| "collie is not in a directory".to_owned())
}

/// Refuses to change a data directory from a `collie` that is not the
/// version the host runs: another version may read its stores otherwise.
///
/// # Errors
/// What to run instead.
pub fn this_version_runs() -> Result<(), String> {
    use collie_config::install::{Active, installed};
    let exe = std::env::current_exe().map_err(|e| format!("cannot find collie itself: {e}"))?;
    let Some((dir, version)) = installed(&exe) else {
        return Ok(());
    };
    let active = Active::read(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    match active {
        None => Err(format!(
            "this collie runs from a version in {}, which says of none that it runs: run \
             collie update first",
            dir.display()
        )),
        Some(active) if !active.proven => Err(format!(
            "an update to {} is not finished: run collie update first",
            active.version
        )),
        Some(active) if active.version != version => Err(format!(
            "this is collie {version}, and the host runs {}: run {} instead",
            active.version,
            dir.join(collie_config::install::exe("collie")).display()
        )),
        _ => Ok(()),
    }
}

/// What `reset-store` would delete under a data directory, found while
/// holding it: no collied starts until the plan is carried out or dropped.
#[derive(Debug)]
pub struct Plan {
    _held: RootLock,
    pub stale: Vec<Stale>,
    /// `records.db`, when another build wrote it: the runs and the shell
    /// cleanups kept go, the runs' members' sessions stay.
    pub records: Option<Mismatch>,
    /// Snapshots of sessions about to go: deleted with them, a snapshot is
    /// disposable (design §6).
    pub snapshots: Vec<PathBuf>,
    /// Worktrees of sessions about to go: kept, they may hold work.
    pub kept: Vec<PathBuf>,
}

/// Looks at the data directory `root` and says what a reset would delete.
///
/// # Errors
/// collied runs on it, a worker still runs a stale session, or a store
/// cannot be read.
pub fn plan(root: &Path) -> Result<Plan, String> {
    let store = StoreRoot::new(root);
    if !root.is_dir() {
        return Err(format!("{} is not a data directory", root.display()));
    }
    let held =
        RootLock::claim(&root.join("run")).map_err(|e| format!("{e}; stop collied first"))?;
    let stale = store.stale_stores().map_err(|e| e.to_string())?;
    let workers = root.join("run").join("workers");
    let mut running = String::new();
    for session in stale.iter().map(|s| s.session) {
        match presence::probe(&workers, session).map_err(|e| e.to_string())? {
            Found::Live { record, .. } => {
                let _ = write!(
                    running,
                    "\n  session {} (pid {})",
                    hex(&session.0),
                    record.pid
                );
            }
            Found::Starting { .. } => {
                let _ = write!(running, "\n  session {} (pid unknown)", hex(&session.0));
            }
            Found::Dead { .. } => {}
        }
    }
    if !running.is_empty() {
        return Err(format!(
            "workers still run sessions whose logs would be deleted; stop them first:{running}"
        ));
    }
    let workspaces = |kind: &str| -> Vec<PathBuf> {
        stale
            .iter()
            .map(|s| root.join("workspaces").join(kind).join(hex(&s.session.0)))
            .filter(|dir| dir.exists())
            .collect()
    };
    let snapshots = workspaces("snapshots");
    let kept = workspaces("worktrees");
    let records = store.stale_records().map_err(|e| e.to_string())?;
    Ok(Plan {
        _held: held,
        stale,
        records,
        snapshots,
        kept,
    })
}

impl Plan {
    /// Whether every store is this build's: nothing to delete.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stale.is_empty() && self.records.is_none()
    }

    /// What will go and what stays, one store per line.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut text = String::from("Written by another build, to be deleted:\n");
        for stale in &self.stale {
            let _ = writeln!(
                text,
                "  session {}\n    {} ({}, this build: {})",
                hex(&stale.session.0),
                stale.path.display(),
                stale.mismatch.found,
                stale.mismatch.expected
            );
        }
        if let Some(records) = &self.records {
            let _ = writeln!(
                text,
                "  the parallel runs (not their sessions) and deleted sessions' shell cleanups\n    records.db ({}, this build: {})",
                records.found, records.expected
            );
        }
        if !self.snapshots.is_empty() {
            text.push_str("Their snapshots, deleted with them:\n");
            for dir in &self.snapshots {
                let _ = writeln!(text, "  {}", dir.display());
            }
        }
        if !self.kept.is_empty() {
            text.push_str("Their worktrees, kept with any work in them:\n");
            for dir in &self.kept {
                let _ = writeln!(text, "  {}", dir.display());
            }
        }
        text
    }

    /// Deletes the stale stores and their snapshots. collied drops their
    /// sessions from its index when it next starts. How many stores went.
    ///
    /// # Errors
    /// A store or a snapshot cannot be deleted; those before it are gone.
    pub fn carry_out(self, root: &Path) -> Result<usize, String> {
        // While it deletes, the version cannot change, and is still this
        // one (a collie not installed by collie update has none to change).
        let exe = std::env::current_exe().map_err(|e| format!("cannot find collie itself: {e}"))?;
        let _installing = collie_config::install::installed(&exe)
            .map(|(dir, _)| update::Lock::take(&dir))
            .transpose()?;
        this_version_runs()?;
        // Each session's worker presence held, as a worker holds it: none
        // can start on what goes, one that started since is refused.
        let workers = root.join("run").join("workers");
        let _held: Vec<presence::Presence> = self
            .stale
            .iter()
            .map(|s| {
                presence::Presence::claim(&workers, s.session).map_err(|e| {
                    format!("{e}: a worker started on it since; stop it, then reset again")
                })
            })
            .collect::<Result<_, _>>()?;
        // And what goes is still what was shown.
        let store = StoreRoot::new(root);
        let now = store.stale_stores().map_err(|e| e.to_string())?;
        let paths = |stale: &[Stale]| -> Vec<PathBuf> {
            let mut paths: Vec<PathBuf> = stale.iter().map(|s| s.path.clone()).collect();
            paths.sort();
            paths
        };
        let records = store.stale_records().map_err(|e| e.to_string())?;
        if paths(&now) != paths(&self.stale) || records.is_some() != self.records.is_some() {
            return Err(
                "the stores changed since they were shown: nothing deleted; run collie \
                        reset-store again"
                    .to_owned(),
            );
        }
        for stale in &self.stale {
            stale.remove().map_err(|e| e.to_string())?;
        }
        if self.records.is_some() {
            StoreRoot::new(root)
                .remove_records()
                .map_err(|e| e.to_string())?;
        }
        for snapshot in &self.snapshots {
            vcs::discard(snapshot).map_err(|e| format!("the snapshot {e}"))?;
        }
        Ok(self.stale.len() + usize::from(self.records.is_some()))
    }
}
