//! The host's configuration, `<root>/cockpit.toml` (design §7):
//!
//! ```toml
//! [agents.claude]
//! command = ["claude-code-acp"]
//! read_only_mode = "plan"      # optional: the mode a Snapshot session gets
//!
//! [repos]
//! web = "/home/me/src/web"     # aliases other hosts may name in session_spawn
//!
//! [terminal]
//! hc = "/opt/herdr/hc"         # optional: the herdr core for agents' terminals
//!
//! [network]                    # optional, every key too
//! relays = ["https://relay.example.com"]  # our own iroh-relay
//! public_relays = true         # n0's relays as a fallback
//! address_lookup = true        # publish and resolve addresses via n0's DNS
//! bind = "0.0.0.0:7777"        # the UDP socket; any port when absent
//! label = "workstation"        # the name the ticket suggests; the machine's by default
//! ```
//!
//! Parsed strictly: an unknown key is an error, not a warning.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub agents: BTreeMap<String, Agent>,
    /// Repository aliases: name → absolute path on this host.
    #[serde(default)]
    pub repos: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub terminal: Terminal,
    #[serde(default)]
    pub network: Network,
}

/// How the host reaches and is reached by its peers.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Network {
    pub relays: Vec<String>,
    pub public_relays: bool,
    pub address_lookup: bool,
    pub bind: Option<SocketAddr>,
    /// What the enrollment ticket suggests calling this host.
    pub label: Option<String>,
}

impl Default for Network {
    fn default() -> Self {
        Self {
            relays: Vec::new(),
            public_relays: true,
            address_lookup: true,
            bind: None,
            label: None,
        }
    }
}

impl Network {
    #[must_use]
    pub fn to_iroh(&self) -> net_iroh::Network {
        net_iroh::Network {
            relays: self.relays.clone(),
            public_relays: self.public_relays,
            address_lookup: self.address_lookup,
            bind: self.bind,
        }
    }
}

/// Where agents' terminals run (the v1 `terminal` capability).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terminal {
    /// herdr's `hc`; a bare name is looked up on `PATH`.
    pub hc: PathBuf,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            hc: PathBuf::from("hc"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The agent's program and its arguments.
    pub command: Vec<String>,
    /// The value of the agent's mode option for a read-only session, if it
    /// has one.
    pub read_only_mode: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}: {source}", .path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", .path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{}: {why}", .path.display())]
    Invalid { path: PathBuf, why: String },
}

impl Config {
    /// The file under `root`; no file is an empty configuration.
    ///
    /// # Errors
    /// The file is unreadable or invalid.
    pub fn load(root: &Path) -> Result<Self, ConfigError> {
        let path = root.join("cockpit.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        Self::parse(&text).map_err(|e| match e {
            Parsed::Toml(source) => ConfigError::Parse { path, source },
            Parsed::Invalid(why) => ConfigError::Invalid { path, why },
        })
    }

    fn parse(text: &str) -> Result<Self, Parsed> {
        let config: Self = toml::from_str(text).map_err(Parsed::Toml)?;
        for (name, agent) in &config.agents {
            if agent.command.first().is_none_or(String::is_empty) {
                return Err(Parsed::Invalid(format!(
                    "agents.{name}.command needs a program"
                )));
            }
        }
        for (name, path) in &config.repos {
            if !path.is_absolute() {
                return Err(Parsed::Invalid(format!(
                    "repos.{name} must be an absolute path"
                )));
            }
        }
        Ok(config)
    }

    /// A repository named in `session_spawn`: an alias, else an absolute
    /// path on this host.
    #[must_use]
    pub fn repo(&self, name: &str) -> Option<PathBuf> {
        if let Some(path) = self.repos.get(name) {
            return Some(path.clone());
        }
        let path = PathBuf::from(name);
        path.is_absolute().then_some(path)
    }
}

enum Parsed {
    Toml(toml::de::Error),
    Invalid(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_file_parses() {
        let root = if cfg!(windows) {
            r"C:\src\web"
        } else {
            "/src/web"
        };
        let text = format!(
            "[agents.claude]\ncommand = [\"claude-code-acp\", \"--x\"]\nread_only_mode = \"plan\"\n\
             [agents.codex]\ncommand = [\"codex-acp\"]\n[repos]\nweb = {root:?}\n"
        );
        let config = Config::parse(&text).ok().unwrap();
        assert_eq!(
            config.agents["claude"],
            Agent {
                command: vec!["claude-code-acp".to_owned(), "--x".to_owned()],
                read_only_mode: Some("plan".to_owned()),
            }
        );
        assert_eq!(config.agents["codex"].read_only_mode, None);
        assert_eq!(config.repo("web"), Some(PathBuf::from(root)));
        assert_eq!(config.repo("relative/path"), None);
        assert_eq!(config.terminal.hc, PathBuf::from("hc"));
        let config = Config::parse("[terminal]\nhc = \"/opt/hc\"\n")
            .ok()
            .unwrap();
        assert_eq!(config.terminal.hc, PathBuf::from("/opt/hc"));
        assert_eq!(config.network, Network::default());
        let config = Config::parse(
            "[network]\nrelays = [\"https://r.example\"]\npublic_relays = false\n\
             bind = \"127.0.0.1:0\"\nlabel = \"box\"\n",
        )
        .ok()
        .unwrap();
        assert_eq!(
            config.network,
            Network {
                relays: vec!["https://r.example".to_owned()],
                public_relays: false,
                address_lookup: true,
                bind: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
                label: Some("box".to_owned()),
            }
        );
    }

    #[test]
    fn mistakes_are_errors() {
        for text in [
            "[agents.a]\ncommand = [\"x\"]\nmodel = \"y\"\n",
            "[agent.a]\ncommand = [\"x\"]\n",
            "[agents.a]\ncommand = []\n",
            "[agents.a]\nread_only_mode = \"plan\"\n",
            "[repos]\nweb = \"relative\"\n",
            "[network]\nport = 1\n",
            "[network]\nbind = \"nowhere\"\n",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
        assert_eq!(Config::parse("").ok(), Some(Config::default()));
    }
}
