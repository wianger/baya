//! `<root>/run/status.json`: how the collied holding the data directory
//! stands, for `collie doctor` and `collie update`. collied replaces it
//! whole whenever that changes; it is only true while that collied holds
//! the directory's lock, which a reader checks by the pid.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The file's name under the run directory.
pub const FILE: &str = "status.json";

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
}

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
}
