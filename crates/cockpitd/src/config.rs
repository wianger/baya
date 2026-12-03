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
//!
//! [push]                       # optional: where approvals are pushed from
//! relay = "…64 hex digits…"    # the push relay's node ID, as it prints it
//! relays = ["https://relay.example.com"]  # how to reach it
//! direct = ["203.0.113.7:7778"]
//! ```
//!
//! and, before any table, `label = "workstation"`: the name the
//! enrollment ticket suggests, the machine's by default.
//!
//! Parsed strictly: an unknown key is an error, not a warning.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// What the enrollment ticket suggests calling this host.
    pub label: Option<String>,
    #[serde(default)]
    pub agents: BTreeMap<String, Agent>,
    /// Repository aliases: name → absolute path on this host.
    #[serde(default)]
    pub repos: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub terminal: Terminal,
    #[serde(default)]
    pub network: net_iroh::Network,
    pub push: Option<Push>,
}

/// The push relay this host hands its pushes to.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Push {
    pub relay: String,
    #[serde(default)]
    pub relays: Vec<String>,
    #[serde(default)]
    pub direct: Vec<std::net::SocketAddr>,
}

impl Push {
    /// Where the relay is; `None` if `relay` is not a node ID.
    #[must_use]
    pub fn addr(&self) -> Option<net_iroh::PeerAddr> {
        Some(net_iroh::PeerAddr {
            id: core_schema::ids::DeviceId(core_schema::hex::unhex(&self.relay)?),
            relays: self.relays.clone(),
            direct: self.direct.clone(),
        })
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
        if config.push.as_ref().is_some_and(|p| p.addr().is_none()) {
            return Err(Parsed::Invalid(
                "push.relay must be the relay's node ID, 64 hex digits".to_owned(),
            ));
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
        assert_eq!(config.network, net_iroh::Network::internet(Vec::new()));
        assert_eq!(config.label, None);
        let config = Config::parse(
            "label = \"box\"\n[network]\nrelays = [\"https://r.example\"]\n\
             public_relays = false\nbind = \"127.0.0.1:0\"\n",
        )
        .ok()
        .unwrap();
        assert_eq!(
            config.network,
            net_iroh::Network {
                relays: vec!["https://r.example".to_owned()],
                public_relays: false,
                address_lookup: true,
                bind: Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            }
        );
        assert_eq!(config.label.as_deref(), Some("box"));
        let relay = "cd".repeat(32);
        let config = Config::parse(&format!(
            "[push]\nrelay = \"{relay}\"\ndirect = [\"127.0.0.1:9\"]\n"
        ))
        .ok()
        .unwrap();
        let addr = config.push.unwrap().addr().unwrap();
        assert_eq!(addr.id.0, [0xcd; 32]);
        assert_eq!(
            addr.direct,
            [std::net::SocketAddr::from(([127, 0, 0, 1], 9))]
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
            "[push]\nrelay = \"abc\"\n",
            "[push]\nrelays = []\n",
            "[network]\nbind = \"nowhere\"\n",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
        assert_eq!(Config::parse("").ok(), Some(Config::default()));
    }
}
