//! `collie`: opens the desk, and sets up, checks and updates a Collie
//! host. `--help` lists the commands.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "usage: collie [<command>] [--root <data dir>]

Opens the desk: this computer's sessions and terminals. Its commands set
up, check and update this Collie host.

  (none)              open the desk (collie-desktop, beside this program)
  init [--user <id>]  write the data directory's first collie.toml: the
                      phone's Tailscale user and the ACP agents on PATH
  doctor              check this host, from collie.toml to the Tailnet
  service install     run collied as this user's service, now and at login
  service uninstall   remove the service; running sessions carry on
  service start|stop  start or stop it; agents keep running while it is stopped
  service status      whether it is installed and running
  service logs        follow its lines
  update [--check]    install the newest signed release
  reset-store [--yes] delete the stores another build wrote, after asking
  screen setup        ready Sunshine for the remote desktop (Windows, as
                      administrator)
  --version           print the version
  -h, --help          print this

--root names the data directory. Without it, collie uses the service's, or
~/.collie (%LOCALAPPDATA%\\Collie on Windows) when there is no service.";

/// The first line of [`HELP`], and where the rest is.
fn usage() -> String {
    format!(
        "{}; --help says more",
        HELP.lines().next().unwrap_or_default()
    )
}

#[expect(clippy::print_stderr, reason = "a command-line tool reports on stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("collie: {message}");
    ExitCode::FAILURE
}

fn say(text: &str) -> ExitCode {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{text}");
    ExitCode::SUCCESS
}

fn outcome(result: Result<String, String>) -> ExitCode {
    match result {
        Ok(text) => say(&text),
        Err(e) => fail(&e),
    }
}

/// `collie update`, or with `check` only what it would do.
fn update(check: bool) -> Result<String, String> {
    use collie_cli::update::{self, Updated, Version};
    use collie_config::install::Active;
    let platform =
        update::platform().ok_or("releases are built for x86-64 Linux and Windows only")?;
    let internet = update::Internet::new()?;
    let dir = collie_cli::programs_dir()?;
    // Not run from a version directory: the download, or a build in place.
    let in_place = std::env::current_exe()
        .ok()
        .and_then(|exe| collie_config::install::installed(&exe))
        .is_none();
    if check {
        // What is installed: nothing, a version, or one on trial (an update
        // stopped before it was decided, which collie update finishes).
        let installed = match Active::read(&dir) {
            Ok(active) => active,
            Err(e) => {
                return Err(format!(
                    "{}: {e}: collie update cannot tell what is installed",
                    dir.join(collie_config::install::MANIFEST).display()
                ));
            }
        };
        let version = |v: &str| Version::parse(collie_config::install::release(v));
        if let Some(trial) = installed.as_ref().filter(|a| !a.proven) {
            return Ok(format!(
                "An update to {} is not finished ({} still runs the commands): collie update finishes it",
                trial.version,
                trial.previous.as_deref().unwrap_or("nothing")
            ));
        }
        let installed = installed.and_then(|active| version(&active.version));
        return Ok(match (update::latest(&internet)?, installed) {
            (None, _) => format!("No {}* release is published yet.", update::TAG),
            (Some(release), Some(installed)) if release.version <= installed => {
                format!("{installed} is the newest.")
            }
            (Some(release), Some(installed)) => format!(
                "{} is out (this host runs {installed}): collie update installs it",
                release.version
            ),
            (Some(release), None) => format!(
                "{} is out, and nothing is installed in {}: collie update installs it",
                release.version,
                dir.display()
            ),
        });
    }
    Ok(
        match update::update(&internet, &dir, platform, &update::KEY, in_place)? {
            Updated::Current(version) => format!("{version} is the newest."),
            Updated::Installed {
                from,
                to,
                restarted,
            } => {
                let service = match restarted {
                    None => "collied is not a service: start it again yourself".to_owned(),
                    Some(back) => collie_cli::ready::told(&back),
                };
                match from {
                    None => format!("Installed {to} in {}; {service}.", dir.display()),
                    Some(from) => format!(
                        "Updated {from} → {to} in {}; {service}. Running sessions keep their worker until they end.",
                        dir.display()
                    ),
                }
            }
        },
    )
}

/// `collie service start`: starts collied unless it runs, and waits for it.
fn start_service() -> Result<String, String> {
    let Some(root) = collie_cli::service::installed_root()? else {
        return collie_cli::service::switch(true);
    };
    if let Some(status) = collie_cli::ready::running(&root.join("run")) {
        return Ok(format!(
            "collied {} already runs (pid {}).",
            status.version, status.pid
        ));
    }
    collie_cli::ready::started(&root, || collie_cli::service::switch(true))
}

/// What was asked: the command's words, `--root`, `--user`, and the
/// flags.
struct Asked {
    words: Vec<String>,
    root: Option<PathBuf>,
    user: Option<i64>,
    flags: Vec<String>,
}

impl Asked {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut asked = Self {
            words: Vec::new(),
            root: None,
            user: None,
            flags: Vec::new(),
        };
        let mut args = args.peekable();
        while let Some(arg) = args.next() {
            if arg == "--root" {
                let dir = args.next().ok_or_else(usage)?;
                if asked.root.replace(PathBuf::from(dir)).is_some() {
                    return Err(usage());
                }
            } else if arg == "--user" {
                let id = args.next().and_then(|id| id.parse().ok());
                if id.is_none() || asked.user.is_some() {
                    return Err(usage());
                }
                asked.user = id;
            } else if arg.starts_with('-') {
                asked.flags.push(arg);
            } else {
                asked.words.push(arg);
            }
        }
        Ok(asked)
    }

    /// The data directory: the one given, else the service's, else the
    /// default.
    fn root(&self) -> Result<PathBuf, String> {
        if self.root.is_none()
            && let Some(root) = collie_cli::service::installed_root()?
        {
            return Ok(root);
        }
        collie_config::root(self.root.clone())
    }
}

fn main() -> ExitCode {
    // Its programs stay while it runs (design §7, `collie update`), and
    // while the desk it hands over to does.
    let pinned = collie_config::install::pin_self();
    let asked = match Asked::parse(std::env::args().skip(1)) {
        Ok(asked) => asked,
        Err(e) => return fail(&e),
    };
    let words: Vec<&str> = asked.words.iter().map(String::as_str).collect();
    let flags: Vec<&str> = asked.flags.iter().map(String::as_str).collect();
    let rooted = asked.root.is_some();
    if asked.user.is_some() && words != ["init"] {
        return fail(&usage());
    }
    let yes = match (words.as_slice(), flags.as_slice()) {
        ([], []) => return desk(&asked, pinned),
        (["init"], []) => {
            return match asked
                .root()
                .and_then(|root| collie_cli::setup::init(&root, asked.user, &mut std::io::stdout()))
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(&e),
            };
        }
        (["doctor"], []) => {
            return match asked.root() {
                Ok(root) if collie_cli::setup::doctor(&root, &mut std::io::stdout()) => {
                    ExitCode::SUCCESS
                }
                Ok(_) => ExitCode::FAILURE,
                Err(e) => fail(&e),
            };
        }
        ([], ["--version"]) if !rooted => {
            return say(&format!("collie {}", env!("CARGO_PKG_VERSION")));
        }
        ([], ["-h" | "--help"]) if !rooted => return say(HELP),
        (["service", "install"], []) => {
            return outcome(asked.root().and_then(|root| {
                let service = collie_cli::service::Service::here(&root)?;
                collie_cli::ready::started(&root, || collie_cli::service::install(&service))
            }));
        }
        (["service", "uninstall"], []) if !rooted => {
            return outcome(collie_cli::service::uninstall());
        }
        (["service", "start"], []) if !rooted => return outcome(start_service()),
        (["service", "stop"], []) if !rooted => return outcome(collie_cli::service::switch(false)),
        (["service", "status"], []) if !rooted => return say(&collie_cli::service::status()),
        (["service", "logs"], []) if !rooted => {
            return match collie_cli::service::logs() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(&e),
            };
        }
        (["update"], []) if !rooted => return outcome(update(false)),
        (["update"], ["--check"]) if !rooted => return outcome(update(true)),
        (["reset-store"], []) => false,
        (["reset-store"], ["--yes"]) => true,
        (["screen", "setup"], []) => {
            return match asked
                .root()
                .and_then(|root| collie_cli::screen::setup(&root, &mut std::io::stdout()))
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(&e),
            };
        }
        _ => return fail(&usage()),
    };
    match asked.root() {
        Ok(root) => reset_store(&root, yes),
        Err(e) => fail(&e),
    }
}

/// Bare `collie`: the desk on the data directory its commands use, run
/// as the `collie-desktop` beside this program (of its version; never
/// one found on `PATH`), pinned as this program is.
fn desk(asked: &Asked, pin: Option<collie_config::install::Pin>) -> ExitCode {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return fail(&format!(
            "the desk needs a terminal to draw in; {}",
            usage()
        ));
    }
    let root = match asked.root() {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    let desktop = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name(collie_config::install::exe("collie-desktop")),
        Err(e) => return fail(&format!("cannot find this program: {e}")),
    };
    if !desktop.is_file() {
        return fail(&format!(
            "{} is not there: the desk comes with collie (collie update installs both)",
            desktop.display()
        ));
    }
    let args = vec!["--root".into(), root.into_os_string()];
    collie_config::install::hand_over(&desktop, args, pin)
        .unwrap_or_else(|e| fail(&format!("cannot run {}: {e}", desktop.display())))
}

/// `collie reset-store`: shows what another build wrote, asks unless
/// `yes`, deletes it.
fn reset_store(root: &std::path::Path, yes: bool) -> ExitCode {
    if let Err(e) = collie_cli::this_version_runs() {
        return fail(&e);
    }
    let plan = match collie_cli::plan(root) {
        Ok(plan) => plan,
        Err(e) => return fail(&e),
    };
    let mut out = std::io::stdout();
    if plan.is_empty() {
        let _ = writeln!(
            out,
            "Every store under {} is this build's: nothing to reset.",
            root.display()
        );
        return ExitCode::SUCCESS;
    }
    let _ = write!(out, "{}", plan.describe());
    if !yes {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return fail("not asking without a terminal; pass --yes to delete them");
        }
        let _ = write!(out, "Delete them? [y/N] ");
        let _ = out.flush();
        let mut answer = String::new();
        if stdin.lock().read_line(&mut answer).is_err()
            || !matches!(answer.trim(), "y" | "Y" | "yes")
        {
            let _ = writeln!(out, "Nothing deleted.");
            return ExitCode::FAILURE;
        }
    }
    let n = match plan.carry_out(root) {
        Ok(n) => n,
        Err(e) => return fail(&e),
    };
    // The service stopped for these stores: it starts again now.
    let service = collie_cli::service::installed_root()
        .ok()
        .flatten()
        .filter(|installed| collie_cli::service::same_dir(installed, root));
    let Some(root) = service else {
        let _ = writeln!(out, "Deleted {n}. collied can start again.");
        return ExitCode::SUCCESS;
    };
    let _ = writeln!(out, "Deleted {n}.");
    outcome(collie_cli::ready::started(&root, || {
        collie_cli::service::switch(true)
    }))
}
