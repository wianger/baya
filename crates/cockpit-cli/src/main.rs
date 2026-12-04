//! - `cockpit reset-store --root <data dir> [--yes]`: deletes the stores
//!   another build wrote, after showing them and asking.
//! - `cockpit screen setup --root <data dir>`: readies Sunshine for the
//!   remote desktop; on Windows, as administrator.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: cockpit reset-store --root <data dir> [--yes]\n       cockpit screen setup --root <data dir>";

#[expect(clippy::print_stderr, reason = "a command-line tool reports on stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpit: {message}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (root, yes) = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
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
