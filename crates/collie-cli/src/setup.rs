//! `collie init` writes a data directory's first `collie.toml` from what
//! this computer has; `collie doctor` checks a host from its configuration
//! to its place on the Tailnet, saying how to fix what is wrong.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use collie_config::status::Network;
use collie_config::{Config, HOST_TAG};

/// The ACP agents `collie init` looks for, as `collie.toml` names them.
const KNOWN: [Known; 4] = [
    Known {
        name: "claude",
        command: &["claude-agent-acp"],
        read_only_mode: Some("plan"),
    },
    Known {
        name: "codex",
        command: &["codex-acp"],
        read_only_mode: None,
    },
    Known {
        name: "pi",
        command: &["pi-acp"],
        read_only_mode: None,
    },
    Known {
        name: "dsh",
        command: &["dsh", "acp"],
        read_only_mode: None,
    },
];

struct Known {
    name: &'static str,
    command: &'static [&'static str],
    read_only_mode: Option<&'static str>,
}

/// An agent as `collie.toml` gets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub command: Vec<String>,
    pub read_only_mode: Option<String>,
}

/// Where `program` runs from, looked up as the worker starts it: a path
/// as it is; a bare name in `path`'s directories, as `<name>.exe` on
/// Windows unless it names its extension (`.cmd` and `.bat` run too, by
/// their full name).
#[must_use]
pub fn find(program: &str, path: &OsStr, windows: bool) -> Option<PathBuf> {
    let given = Path::new(program);
    if given.components().count() > 1 {
        return runnable(given).then(|| given.to_owned());
    }
    let name = if windows && given.extension().is_none() {
        format!("{program}.exe")
    } else {
        program.to_owned()
    };
    std::env::split_paths(path)
        .map(|dir| dir.join(&name))
        .find(|candidate| runnable(candidate))
}

/// Whether `path` is a file that can be run: on Unix, one this user may
/// is marked executable (as the OS looks it up, one that is not is passed
/// over).
fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The agents of [`KNOWN`] found in `path`. On Windows, an npm shim
/// (`.cmd`) is named as such: that is how it runs.
#[must_use]
pub fn found(path: &OsStr, windows: bool) -> Vec<Found> {
    KNOWN
        .iter()
        .filter_map(|known| {
            let program = known.command[0];
            let named = if find(program, path, windows).is_some() {
                program.to_owned()
            } else if windows && find(&format!("{program}.cmd"), path, windows).is_some() {
                format!("{program}.cmd")
            } else {
                return None;
            };
            let mut command = vec![named];
            command.extend(known.command[1..].iter().map(|&a| a.to_owned()));
            Some(Found {
                name: known.name.to_owned(),
                command,
                read_only_mode: known.read_only_mode.map(str::to_owned),
            })
        })
        .collect()
}

fn toml_string(value: &str) -> String {
    let mut quoted = String::from('"');
    for c in value.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(c));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The first `collie.toml`: who the clients are, and the agents found.
#[must_use]
pub fn draft(users: &[(i64, String)], agents: &[Found]) -> String {
    let mut text = String::from(
        "# Collie's configuration of this host; collie doctor checks it.\n\n[tailnet]\n",
    );
    text.push_str("# Whose own devices (the phone) may use this host, by Tailscale user ID.\n");
    for (id, login) in users {
        if !login.is_empty() {
            let _ = writeln!(text, "# {id}: {login}");
        }
    }
    let ids: Vec<String> = users.iter().map(|(id, _)| id.to_string()).collect();
    let _ = writeln!(text, "users = [{}]", ids.join(", "));
    if agents.is_empty() {
        text.push_str(
            "\n# No ACP agent was found on PATH. Add one, for example:\n\
             # [agents.claude]\n# command = [\"claude-agent-acp\"]\n",
        );
    }
    for agent in agents {
        let words: Vec<String> = agent.command.iter().map(|w| toml_string(w)).collect();
        let _ = write!(
            text,
            "\n[agents.{}]\ncommand = [{}]\n",
            agent.name,
            words.join(", ")
        );
        if let Some(mode) = &agent.read_only_mode {
            let _ = writeln!(
                text,
                "read_only_mode = {}   # the mode of read-only sessions",
                toml_string(mode)
            );
        }
    }
    text.push_str(
        "\n# Names other hosts may start sessions in, for example:\n# [repos]\n# web = \"/home/me/src/web\"\n",
    );
    text
}

/// Asks this computer's tailscaled how it stands.
fn this_node(endpoint: &str) -> Result<net_tailscale::ThisNode, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the async runtime: {e}"))?;
    runtime
        .block_on(net_tailscale::this_node(endpoint))
        .map_err(|e| e.to_string())
}

/// Writes `bytes` to `file` whole, and only if there is no `file`: written
/// beside it first, then linked to its name, which fails if a file came
/// there meanwhile (another init, an editor) and leaves that one as it is.
fn publish(file: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let said = |e: std::io::Error| format!("{}: {e}", file.display());
    let draft = file.with_extension(format!("toml.{}.draft", std::process::id()));
    let written = (|| {
        let mut out = std::fs::File::create_new(&draft)?;
        out.write_all(bytes)?;
        out.sync_all()
    })();
    let linked = written.and_then(|()| std::fs::hard_link(&draft, file));
    let _ = std::fs::remove_file(&draft);
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} was written meanwhile: collie doctor checks it",
            file.display()
        )),
        Err(e) => Err(said(e)),
    }
}

/// Writes `<root>/collie.toml` for this computer; `user` picks who the
/// clients are when the Tailnet has more than one person.
///
/// # Errors
/// It exists, tailscaled does not answer, or who the clients are is not
/// clear.
pub fn init(root: &Path, user: Option<i64>, out: &mut impl std::io::Write) -> Result<(), String> {
    let file = root.join(collie_config::FILE);
    if file.exists() {
        return Err(format!(
            "{} exists: collie doctor checks it",
            file.display()
        ));
    }
    let node = this_node(&net_tailscale::default_endpoint()).map_err(|e| {
        format!("{e}\nStart Tailscale and sign this computer in, then run collie init again.")
    })?;
    let people: Vec<(i64, String)> = node
        .people
        .iter()
        .map(|p| (p.id, p.login.clone()))
        .collect();
    let users = match (user, people.as_slice()) {
        (Some(id), _) => vec![
            people
                .iter()
                .find(|(p, _)| *p == id)
                .cloned()
                .unwrap_or((id, String::new())),
        ],
        (None, [one]) => vec![one.clone()],
        (None, []) => {
            return Err(
                "this computer sees no one's own devices on the Tailnet: sign the phone in to \
                 Tailscale first, or name the user with --user <id>"
                    .to_owned(),
            );
        }
        (None, many) => {
            let list: Vec<String> = many
                .iter()
                .map(|(id, login)| format!("  {id}  {login}"))
                .collect();
            return Err(format!(
                "more than one person's devices are on the Tailnet; name whose phone uses \
                 this host with --user <id>:\n{}",
                list.join("\n")
            ));
        }
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let agents = found(&path, cfg!(windows));
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    publish(&file, draft(&users, &agents).as_bytes())?;
    let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    let said = (|| {
        writeln!(out, "Wrote {}.", file.display())?;
        if names.is_empty() {
            writeln!(
                out,
                "  No ACP agent was found on PATH: add one to it before starting a session."
            )?;
        } else {
            writeln!(out, "  Agents: {}.", names.join(", "))?;
        }
        if !node.tags.iter().any(|t| t == HOST_TAG) {
            writeln!(
                out,
                "  This computer is not tagged {HOST_TAG}: tag it in the Tailscale admin \
                 console, or the phone will not see it as a host."
            )?;
        }
        writeln!(
            out,
            "Next: collie service install, then add this host on the phone as {}.",
            node.name
        )
    })();
    said.map_err(|e| e.to_string())
}

/// One finding of `collie doctor`.
struct Check {
    ok: bool,
    text: String,
}

fn ok(text: impl Into<String>) -> Check {
    Check {
        ok: true,
        text: text.into(),
    }
}

fn problem(text: impl Into<String>) -> Check {
    Check {
        ok: false,
        text: text.into(),
    }
}

/// Checks the host whose data directory is `root`, one line a finding;
/// whether all is well.
pub fn doctor(root: &Path, out: &mut impl std::io::Write) -> bool {
    let checks = checks(root);
    for check in &checks {
        let mark = if check.ok { "✓" } else { "✗" };
        let _ = writeln!(out, "{mark} {}", check.text);
    }
    checks.iter().all(|c| c.ok)
}

fn checks(root: &Path) -> Vec<Check> {
    let mut checks = vec![installation(), worker()];
    if let Err(e) = ipc_local::workers_can_listen(&root.join("run").join("workers")) {
        checks.push(problem(e));
    }
    let file = root.join(collie_config::FILE);
    if !file.exists() {
        checks.push(problem(format!(
            "{} is missing: collie init writes one",
            file.display()
        )));
        return checks;
    }
    let config = match Config::load(root) {
        Ok(config) => {
            checks.push(ok(format!("{} reads", file.display())));
            config
        }
        Err(e) => {
            checks.push(problem(e.to_string()));
            return checks;
        }
    };
    // What collied finds is what its service runs with.
    let path = match crate::service::installed_path() {
        Some(path) => Lookup {
            path,
            whose: "the service's PATH",
        },
        None => Lookup {
            path: std::env::var_os("PATH").unwrap_or_default(),
            whose: "PATH",
        },
    };
    checks.extend(agents(&config, &path));
    checks.push(hc(&config, &path));
    checks.extend(tailnet(&config));
    checks.extend(service(root));
    checks
}

/// Which version is installed, and whether an update was left undecided.
fn installation() -> Check {
    use collie_config::install::Active;
    let dir = match crate::programs_dir() {
        Ok(dir) => dir,
        Err(e) => return problem(e),
    };
    match Active::read(&dir) {
        Ok(Some(active)) if active.proven => ok(format!(
            "collie {} is installed in {}",
            active.version,
            dir.display()
        )),
        Ok(Some(active)) => problem(format!(
            "the update to {} in {} is not finished: collie update finishes it",
            active.version,
            dir.display()
        )),
        Ok(None) => ok(format!(
            "collie {} runs from {}, not installed by collie update",
            env!("CARGO_PKG_VERSION"),
            dir.display()
        )),
        Err(e) => problem(format!("{}: {e}", dir.display())),
    }
}

/// The acp-worker beside the collied the installation runs: sessions run
/// in it.
fn worker() -> Check {
    use collie_config::install::{Active, exe, version_dir};
    let dir = match crate::programs_dir() {
        Ok(dir) => dir,
        Err(e) => return problem(e),
    };
    let beside = match Active::read(&dir) {
        Ok(Some(active)) => version_dir(&dir, active.of("collied")),
        Ok(None) => dir,
        Err(e) => return problem(format!("{}: {e}", dir.display())),
    };
    let worker = beside.join(exe("acp-worker"));
    if worker.is_file() {
        ok(format!("acp-worker: {}", worker.display()))
    } else {
        problem(format!(
            "{} is missing: no session can start (collie update installs it)",
            worker.display()
        ))
    }
}

/// The `PATH` collied looks programs up in, and whose it is.
struct Lookup {
    path: std::ffi::OsString,
    whose: &'static str,
}

/// herdr's `hc`, which runs every terminal.
fn hc(config: &Config, path: &Lookup) -> Check {
    let hc = &config.terminal.hc;
    match find(&hc.to_string_lossy(), &path.path, cfg!(windows)) {
        Some(at) => ok(format!("hc: {}", at.display())),
        None if hc.components().count() > 1 => problem(format!(
            "hc: {} is not there: no terminal can run ([terminal] hc in collie.toml)",
            hc.display()
        )),
        None => problem(format!(
            "hc is not on {}: no terminal can run (install herdr, or set [terminal] hc in \
             collie.toml)",
            path.whose
        )),
    }
}

fn agents(config: &Config, path: &Lookup) -> Vec<Check> {
    if config.agents.is_empty() {
        return vec![problem(
            "no agents in collie.toml: add one under [agents.<name>]",
        )];
    }
    let Lookup { path, whose } = path;
    config
        .agents
        .iter()
        .map(|(name, agent)| {
            let program = &agent.command[0];
            if let Some(at) = find(program, path, cfg!(windows)) {
                return ok(format!("agent {name}: {}", at.display()));
            }
            if cfg!(windows) && find(&format!("{program}.cmd"), path, true).is_some() {
                return problem(format!(
                    "agent {name}: {program} is an npm shim: write \"{program}.cmd\" in its command"
                ));
            }
            problem(format!(
                "agent {name}: {program} is not on {whose} (the service keeps the PATH \
                 collie service install saw: install again after changing it)"
            ))
        })
        .collect()
}

fn tailnet(config: &Config) -> Vec<Check> {
    let Some(tailnet) = &config.tailnet else {
        return vec![problem(
            "collie.toml has no [tailnet]: the host stays off the network (collie init writes one)",
        )];
    };
    let endpoint = tailnet
        .localapi
        .clone()
        .unwrap_or_else(net_tailscale::default_endpoint);
    let node = match this_node(&endpoint) {
        Ok(node) => node,
        Err(e) => return vec![problem(format!("Tailscale: {e}"))],
    };
    let mut checks = Vec::new();
    checks.push(if node.state == "Running" {
        ok(format!("on the Tailnet as {}", node.name))
    } else {
        problem(format!(
            "Tailscale is {}: sign this computer in",
            node.state
        ))
    });
    checks.push(if node.tags.contains(&tailnet.host_tag) {
        ok(format!("tagged {}", tailnet.host_tag))
    } else {
        problem(format!(
            "not tagged {}: tag this computer in the Tailscale admin console",
            tailnet.host_tag
        ))
    });
    for id in &tailnet.users {
        match node.people.iter().find(|p| p.id == *id) {
            Some(person) if !person.login.is_empty() => {
                checks.push(ok(format!("client devices of {}", person.login)));
            }
            Some(_) => checks.push(ok(format!("client devices of user {id}"))),
            None => checks.push(problem(format!(
                "user {id} has no devices this computer sees: is it the phone's user?"
            ))),
        }
    }
    checks
}

fn service(root: &Path) -> Vec<Check> {
    let mut checks = Vec::new();
    match crate::service::installed_root() {
        Ok(Some(served)) if crate::service::same_dir(&served, root) => {
            checks.push(ok("collied is this user's service"));
        }
        Ok(Some(served)) => checks.push(problem(format!(
            "the service runs on {}, not this data directory",
            served.display()
        ))),
        Ok(None) => checks.push(problem("collied is not a service: collie service install")),
        Err(e) => checks.push(problem(e)),
    }
    let ours = env!("CARGO_PKG_VERSION");
    let status = match crate::ready::seen(&root.join("run")) {
        crate::ready::Seen::Running(status) => Some(status),
        crate::ready::Seen::Stopped(stopped) => {
            checks.push(problem(format!(
                "collied {} stopped: {}",
                stopped.version, stopped.why
            )));
            return checks;
        }
        crate::ready::Seen::Nothing => None,
    };
    let shown_warnings = status.as_ref().map(|s| s.warnings.clone());
    checks.push(match status {
        None => problem("collied is not running: collie service start, or collie service logs"),
        Some(status) if status.version != ours => problem(format!(
            "collied {} runs, but this collie is {ours}: collie service stop, then start",
            status.version
        )),
        Some(status) => match status.network {
            Network::Joined { name, addrs } => ok(format!(
                "collied {} runs (pid {}), reachable as {name} at {}",
                status.version,
                status.pid,
                addrs.join(", ")
            )),
            Network::Joining => problem(format!(
                "collied {} runs (pid {}) but is not on the Tailnet yet",
                status.version, status.pid
            )),
            Network::PortTaken { port } => problem(format!(
                "collied {} runs (pid {}) on the Tailnet, but {}",
                status.version,
                status.pid,
                crate::wsl::port_taken(port)
            )),
            Network::Offline { why } => problem(format!(
                "collied {} runs (pid {}) off the network: {why}",
                status.version, status.pid
            )),
        },
    });
    if let Some(status) = shown_warnings {
        checks.extend(
            status
                .into_iter()
                .map(|w| problem(format!("collied said: {w}"))),
        );
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_written_meanwhile_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("collie.toml");
        publish(&file, b"first").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        let refused = publish(&file, b"second").unwrap_err();
        assert!(refused.contains("written meanwhile"), "{refused}");
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        // No draft is left beside it.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
