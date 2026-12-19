//! How collied stands, for `collie doctor`, `collie update` and `collie
//! service`:
//!
//! - `<root>/run/status.json`: how the collied holding the data directory
//!   stands. collied replaces it whole whenever that changes; it is only
//!   true while that collied holds the directory's lock, which a reader
//!   checks by the pid.
//! - `<root>/run/stopped.json`: why the last collied to start there stopped
//!   before it could run. It outlives that collied, so whoever started it
//!   can still learn why, and is removed by the next collied that runs.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The file's name under the run directory.
pub const FILE: &str = "status.json";
/// [`Stopped`]'s file under the run directory.
pub const STOPPED: &str = "stopped.json";
/// collied's exit code when the data directory holds stores another build
/// wrote: starting it again changes nothing until `collie reset-store`, so
/// the service does not.
pub const STALE_EXIT: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub pid: u32,
    pub version: String,
    /// Unix milliseconds.
    pub started_at: u64,
    /// The agents `collie.toml` names.
    pub agents: Vec<String>,
    pub network: Network,
    /// What collied could not do and said, oldest first: at most
    /// [`WARNINGS_KEPT`], the oldest going first.
    pub warnings: Vec<String>,
}

/// The most warnings [`Status`] keeps.
pub const WARNINGS_KEPT: usize = 20;

/// Where the host stands on the Tailnet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Network {
    /// Waiting for tailscaled.
    Joining,
    /// On the Tailnet, but another program holds `port`: trying again.
    PortTaken { port: u16 },
    /// On the Tailnet as `name`, listening at `addrs`.
    Joined { name: String, addrs: Vec<String> },
    /// Off the network until collied starts again.
    Offline { why: String },
}

/// Why a collied stopped before it could run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stopped {
    pub pid: u32,
    pub version: String,
    /// When it started, Unix milliseconds.
    pub started_at: u64,
    pub why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case", deny_unknown_fields)]
pub enum Why {
    /// `stores` session logs were written by another build: `collie
    /// reset-store` deletes them.
    StaleStores { stores: usize },
    /// Anything else, as collied said it.
    Failed { message: String },
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleStores { stores: 1 } => f.write_str(
                "a session log was written by another build: collie reset-store deletes it",
            ),
            Self::StaleStores { stores } => write!(
                f,
                "{stores} session logs were written by another build: collie reset-store deletes them"
            ),
            Self::Failed { message } => f.write_str(message),
        }
    }
}

impl Stopped {
    /// Replaces the file under `run_dir` whole.
    ///
    /// # Errors
    /// It cannot be written.
    pub fn write(&self, run_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(run_dir)?;
        let staged = run_dir.join(format!("{STOPPED}.{}", self.pid));
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&staged, text)?;
        std::fs::rename(&staged, run_dir.join(STOPPED))
    }

    /// The file under `run_dir`; `None` without one, or with one another
    /// build wrote.
    ///
    /// # Errors
    /// It cannot be read.
    pub fn read(run_dir: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::read_to_string(run_dir.join(STOPPED)) {
            Ok(text) => Ok(serde_json::from_str(&text).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Removes the file under `run_dir`: a collied runs there now.
    ///
    /// # Errors
    /// It is there and cannot be removed.
    pub fn clear(run_dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(run_dir.join(STOPPED)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

impl Status {
    /// Replaces the file under `run_dir` whole.
    ///
    /// # Errors
    /// It cannot be written.
    pub fn write(&self, run_dir: &Path) -> std::io::Result<()> {
        let staged = run_dir.join(format!("{FILE}.{}", self.pid));
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&staged, text)?;
        std::fs::rename(&staged, run_dir.join(FILE))
    }

    /// The file under `run_dir`; `None` without one, or with one another
    /// build wrote.
    ///
    /// # Errors
    /// It cannot be read.
    pub fn read(run_dir: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::read_to_string(run_dir.join(FILE)) {
            Ok(text) => Ok(serde_json::from_str(&text).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_reads_back_as_written() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(Status::read(dir).unwrap(), None);
        let mut status = Status {
            pid: 7,
            version: "1.2.3".to_owned(),
            started_at: 1_700_000_000_000,
            agents: vec!["claude".to_owned()],
            network: Network::Joining,
            warnings: vec!["snapshot /s could not be removed: busy".to_owned()],
        };
        status.write(dir).unwrap();
        assert_eq!(Status::read(dir).unwrap().as_ref(), Some(&status));
        status.network = Network::Joined {
            name: "desk".to_owned(),
            addrs: vec!["100.64.0.1:27310".to_owned()],
        };
        status.write(dir).unwrap();
        assert_eq!(Status::read(dir).unwrap(), Some(status));
        // Another build's is not this one's.
        std::fs::write(dir.join(FILE), r#"{"pid":7,"mood":"fine"}"#).unwrap();
        assert_eq!(Status::read(dir).unwrap(), None);
    }

    #[test]
    fn why_a_collied_stopped_outlives_it_until_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let run = tmp.path().join("run");
        assert_eq!(Stopped::read(&run).unwrap(), None);
        let stopped = Stopped {
            pid: 9,
            version: "1.2.3".to_owned(),
            started_at: 5,
            why: Why::StaleStores { stores: 2 },
        };
        stopped.write(&run).unwrap();
        assert_eq!(Stopped::read(&run).unwrap(), Some(stopped));
        assert!(
            Why::StaleStores { stores: 2 }
                .to_string()
                .starts_with("2 session logs were written by another build")
        );
        Stopped::clear(&run).unwrap();
        Stopped::clear(&run).unwrap();
        assert_eq!(Stopped::read(&run).unwrap(), None);
    }
}
