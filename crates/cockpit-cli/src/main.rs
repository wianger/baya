//! - `cockpit service install --root <data dir>`, `cockpit service
//!   uninstall`, `cockpit service status`: cockpitd as a per-user service.
//! - `cockpit update [--check]`: the newest signed release, installed.
//! - `cockpit reset-store --root <data dir> [--yes]`: deletes the stores
//!   another build wrote, after showing them and asking.
//! - `cockpit screen setup --root <data dir>`: readies Sunshine for the
//!   remote desktop; on Windows, as administrator.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: cockpit service install --root <data dir>
       cockpit service uninstall | status
       cockpit update [--check]
       cockpit reset-store --root <data dir> [--yes]
       cockpit screen setup --root <data dir>
       cockpit --version";

#[expect(clippy::print_stderr, reason = "a command-line tool reports on stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpit: {message}");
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

/// `cockpit update`, or with `check` only what it would do.
fn update(check: bool) -> Result<String, String> {
    use cockpit_cli::update::{self, Updated, Version};
    let platform =
        update::platform().ok_or("releases are built for x86-64 Linux and Windows only")?;
    let internet = update::Internet::new()?;
    let ours = Version::ours();
    if check {
        return Ok(match update::latest(&internet)? {
            Some(release) if release.version > ours => {
                format!(
                    "{} is out (this is {ours}): cockpit update installs it",
                    release.version
                )
            }
            Some(_) | None => format!("{ours} is the newest."),
        });
    }
    let dir = std::env::current_exe()
        .map_err(|e| format!("cannot find cockpit itself: {e}"))?
        .parent()
        .ok_or("cockpit is not in a directory")?
        .to_owned();
    Ok(
        match update::update(&internet, &dir, ours, platform, &update::KEY)? {
            Updated::Current(version) => format!("{version} is the newest."),
            Updated::Installed {
                from,
                to,
                restarted,
            } => {
                let service = if restarted {
                    "cockpitd was restarted"
                } else {
                    "cockpitd is not a service: start it again yourself"
                };
                format!(
                    "Updated {from} → {to} in {}; {service}. Running sessions keep their worker until they end.",
                    dir.display()
                )
            }
        },
    )
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (root, yes) = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version"] => return say(&format!("cockpit {}", env!("CARGO_PKG_VERSION"))),
        ["service", "install", "--root", root] => {
            return outcome(
                cockpit_cli::service::Service::here(&PathBuf::from(root))
                    .and_then(|service| cockpit_cli::service::install(&service)),
            );
        }
        ["service", "uninstall"] => return outcome(cockpit_cli::service::uninstall()),
        ["service", "status"] => return say(&cockpit_cli::service::status()),
        ["update"] => return outcome(update(false)),
        ["update", "--check"] => return outcome(update(true)),
        ["reset-store", "--root", root] => (PathBuf::from(root), false),
        ["reset-store", "--root", root, "--yes"] => (PathBuf::from(root), true),
        ["screen", "setup", "--root", root] => {
            return match cockpit_cli::screen::setup(&PathBuf::from(root), &mut std::io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(&e),
            };
        }
        _ => return fail(USAGE),
    };
    let plan = match cockpit_cli::plan(&root) {
        Ok(plan) => plan,
        Err(e) => return fail(&e),
    };
    let mut out = std::io::stdout();
    if plan.stale.is_empty() {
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
    match plan.carry_out() {
        Ok(n) => {
            let _ = writeln!(out, "Deleted {n}. cockpitd can start again.");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e),
    }
}
