//! cockpit command-line tool. So far: `reset-store`, which deletes the
//! authoritative stores another build wrote, so that cockpitd starts
//! again (design: P1 fail-fast, zero compatibility).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use core_schema::hex::hex;
use ipc_local::presence::{self, Found, RootLock};
use store_sqlite::{Stale, StaleStore, StoreRoot};

/// What `reset-store` would delete under a data directory, found while
/// holding it: no cockpitd starts until the plan is carried out or dropped.
#[derive(Debug)]
pub struct Plan {
    _held: RootLock,
    pub stale: Vec<Stale>,
    /// Workspaces of sessions about to go: kept, they may hold work.
    pub kept: Vec<PathBuf>,
}

/// Looks at the data directory `root` and says what a reset would delete.
///
/// # Errors
/// cockpitd runs on it, a worker still runs a stale session, or a store
/// cannot be read.
pub fn plan(root: &Path) -> Result<Plan, String> {
    let store = StoreRoot::new(root);
    if !root.is_dir() {
        return Err(format!("{} is not a data directory", root.display()));
    }
    let held =
        RootLock::claim(&root.join("run")).map_err(|e| format!("{e}; stop cockpitd first"))?;
    let stale = store.stale_stores().map_err(|e| e.to_string())?;
    let workers = root.join("run").join("workers");
    let mut running = String::new();
    for stale in &stale {
        let StaleStore::Session(session) = stale.store else {
            continue;
        };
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
    let kept = stale
        .iter()
        .filter_map(|s| match s.store {
            StaleStore::Session(session) => Some(session),
            StaleStore::Push => None,
        })
        .flat_map(|session| {
            ["worktrees", "snapshots"]
                .map(|kind| root.join("workspaces").join(kind).join(hex(&session.0)))
        })
        .filter(|dir| dir.exists())
        .collect();
    Ok(Plan {
        _held: held,
        stale,
        kept,
    })
}

impl Plan {
    /// What will go and what stays, one store per line.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut text = String::from("Written by another build, to be deleted:\n");
        for stale in &self.stale {
            let what = match stale.store {
                StaleStore::Session(session) => format!("session {}", hex(&session.0)),
                StaleStore::Push => {
                    "push registrations (devices register again when they link)".to_owned()
                }
            };
            let _ = writeln!(
                text,
                "  {what}\n    {} ({}, this build: {})",
                stale.path.display(),
                stale.mismatch.found,
                stale.mismatch.expected
            );
        }
        if !self.kept.is_empty() {
            text.push_str("Kept, with any work in them:\n");
            for dir in &self.kept {
                let _ = writeln!(text, "  {}", dir.display());
            }
        }
        text
    }

    /// Deletes the stale stores. cockpitd drops their sessions from its
    /// index when it next starts.
    ///
    /// # Errors
    /// A store cannot be deleted; those before it are gone.
    pub fn carry_out(self) -> Result<usize, String> {
        for stale in &self.stale {
            stale.remove().map_err(|e| e.to_string())?;
        }
        Ok(self.stale.len())
    }
}
