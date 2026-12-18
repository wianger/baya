//! A host's data directory, and its configuration `<root>/collie.toml`
//! (design §7):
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
//! scrollback_mib = 8           # optional: history each terminal keeps, 1 to 1024
//!
//! [tailnet]
//! users = [12345]              # Tailnet user IDs whose untagged devices are clients
//! host_tag = "tag:collie-host"  # optional, this default
//! localapi = "/var/run/tailscale/tailscaled.sock"  # optional, the platform's
//! ```
//!
//! Every Collie program on a host reads it here: collied acts on it,
//! `collie` writes and checks it, `collie-desktop` finds the terminals.
//!
//! What the host is called and which hosts there are both come from the
//! Tailnet; neither is configured here.
//!
//! Parsed strictly: an unknown key is an error, not a warning.

pub mod install;
pub mod status;

use std::collections::BTreeMap;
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
    /// Who is who on the Tailnet; required to go on it.
    pub tailnet: Option<Tailnet>,
}

/// The `[tailnet]` table.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tailnet {
    /// Tailnet user IDs whose untagged devices are clients.
    pub users: Vec<i64>,
    /// Marks the Collie hosts.
    #[serde(default = "default_host_tag")]
    pub host_tag: String,
    /// tailscaled's LocalAPI, if not where the platform puts it: a socket
    /// path on Unix, a pipe name on Windows.
    pub localapi: Option<String>,
}

/// The tag that marks Collie hosts, unless `[tailnet] host_tag` says
/// otherwise.
pub const HOST_TAG: &str = "tag:collie-host";

fn default_host_tag() -> String {
    HOST_TAG.to_owned()
}

/// The configuration's file name under the data directory.
pub const FILE: &str = "collie.toml";

/// The data directory: `given`, else `~/.collie` (`%LOCALAPPDATA%\Collie`
/// on Windows).
///
/// # Errors
/// Nothing was given and the user's home cannot be found.
pub fn root(given: Option<PathBuf>) -> Result<PathBuf, String> {
    root_in(given, cfg!(windows), |var| std::env::var_os(var)).map(|root| canonical(&root))
}

/// `path` as the disk spells it: its longest part that exists resolved
/// (links followed, the case it was made with, no `\\?\` prefix), the
/// rest as given. One data directory then has one name, however it was
/// typed: its pipe and its terminals' labels are named from it.
fn canonical(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = dunce::canonicalize(at) {
            return rest.iter().rev().fold(real, |path, part| path.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn root_in(
    given: Option<PathBuf>,
    windows: bool,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    if let Some(root) = given {
        // Absolute once, here: a worker started elsewhere finds it the same.
        return std::path::absolute(&root)
            .map_err(|e| format!("the data directory {}: {e}", root.display()));
    }
    let (var, under) = if windows {
        ("LOCALAPPDATA", "Collie")
    } else {
        ("HOME", ".collie")
    };
    match env(var) {
        Some(base) if !base.is_empty() => Ok(PathBuf::from(base).join(under)),
        _ => Err(format!(
            "{var} is not set: give the data directory with --root"
        )),
    }
}

/// Where agents' terminals run (the v1 `terminal` capability).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terminal {
    /// herdr's `hc`; a bare name is looked up on `PATH`.
    #[serde(default = "default_hc")]
    pub hc: PathBuf,
    /// The MiB of history each terminal keeps, oldest rows going first.
    #[serde(default = "default_scrollback", deserialize_with = "scrollback")]
    pub scrollback_mib: u32,
    /// The desktop copies a selection made with the mouse as it is let
    /// go; else `y` copies it.
    #[serde(default)]
    pub copy_on_select: bool,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            hc: default_hc(),
            scrollback_mib: default_scrollback(),
            copy_on_select: false,
        }
    }
}

fn default_hc() -> PathBuf {
    PathBuf::from("hc")
}

fn default_scrollback() -> u32 {
    8
}

/// The most `scrollback_mib` may be: every live terminal keeps that much.
pub const MAX_SCROLLBACK_MIB: u32 = 1024;

fn scrollback<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let mib = u32::deserialize(d)?;
    if (1..=MAX_SCROLLBACK_MIB).contains(&mib) {
        Ok(mib)
    } else {
        Err(serde::de::Error::custom(format!(
            "scrollback_mib = {mib}: it must be 1 to {MAX_SCROLLBACK_MIB}"
        )))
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
        let path = root.join(FILE);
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
            // A path is run from the session's own directory: only an
            // absolute one names the same program there.
            let program = Path::new(&agent.command[0]);
            if program.components().count() > 1 && !program.is_absolute() {
                return Err(Parsed::Invalid(format!(
                    "agents.{name}.command names {}: a program with a directory must be an \
                     absolute path (or a bare name, looked up on PATH)",
                    program.display()
                )));
            }
        }
        if config.tailnet.as_ref().is_some_and(|t| t.users.is_empty()) {
            return Err(Parsed::Invalid(
                "tailnet.users needs the user ID of whoever's devices are clients".to_owned(),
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
        assert_eq!(config.terminal.scrollback_mib, 8);
        assert_eq!(config.tailnet, None);
        let config = Config::parse("[tailnet]\nusers = [7]\nhost_tag = \"tag:h\"\n")
            .ok()
            .unwrap();
        let tailnet = config.tailnet.unwrap();
        assert_eq!(tailnet.users, [7]);
        assert_eq!(tailnet.host_tag, "tag:h");
    }

    #[test]
    fn the_data_directory_is_given_or_the_users_own() {
        let env = |var: &str| match var {
            "HOME" => Some("/home/me".into()),
            "LOCALAPPDATA" => Some(r"C:\Users\me\AppData\Local".into()),
            _ => None,
        };
        // Absolute as the platform has it: Windows puts the drive first.
        let given = Some(PathBuf::from("/srv/collie"));
        let absolute = std::path::absolute("/srv/collie").unwrap();
        assert_eq!(root_in(given.clone(), false, env), Ok(absolute.clone()));
        assert_eq!(root_in(given, true, env), Ok(absolute));
        // A relative one is made absolute where it was given.
        assert_eq!(
            root_in(Some(PathBuf::from("data")), false, env),
            Ok(std::env::current_dir().unwrap().join("data"))
        );
        assert_eq!(
            root_in(None, false, env),
            Ok(PathBuf::from("/home/me").join(".collie"))
        );
        assert_eq!(
            root_in(None, true, env),
            Ok(PathBuf::from(r"C:\Users\me\AppData\Local").join("Collie"))
        );
        let empty = |_: &str| Some(std::ffi::OsString::new());
        assert!(root_in(None, false, empty).unwrap_err().contains("--root"));
    }

    #[test]
    fn mistakes_are_errors() {
        for text in [
            "[agents.a]\ncommand = [\"x\"]\nmodel = \"y\"\n",
            "[agent.a]\ncommand = [\"x\"]\n",
            "[agents.a]\ncommand = []\n",
            "[agents.a]\nread_only_mode = \"plan\"\n",
            "[agents.a]\ncommand = [\"bin/agent\"]\n",
            "[repos]\nweb = \"relative\"\n",
            "label = \"box\"\n",
            "[network]\nrelays = []\n",
            "[push]\nrelay = \"abc\"\n",
            "[tailnet]\nusers = []\n",
            "[tailnet]\nhost_tag = \"tag:h\"\n",
            "[tailnet]\nusers = [1]\nport = 1\n",
            "[tailnet]\nusers = [1]\npush_tag = \"tag:p\"\n",
            "[terminal]\nscrollback_mib = 0\n",
            "[terminal]\nscrollback_mib = 1025\n",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
        assert_eq!(Config::parse("").ok(), Some(Config::default()));
        let roomy = Config::parse("[terminal]\nscrollback_mib = 64\n")
            .ok()
            .unwrap();
        assert_eq!(roomy.terminal.scrollback_mib, 64);
    }

    #[test]
    fn a_root_has_one_name_however_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("made")).unwrap();
        let real = canonical(dir.path());
        // Through a step back, and with a part not made yet.
        let roundabout = dir
            .path()
            .join("made")
            .join("..")
            .join("made")
            .join("later")
            .join("deeper");
        assert_eq!(
            canonical(&roundabout),
            real.join("made").join("later").join("deeper")
        );
    }
}
