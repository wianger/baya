//! `collie-launch`: installed as `collie`, `collied` and `collie-desktop`
//! in a host's program directory, it runs the version of that program
//! `active.json` names (design §7, `collie update`), holding the version
//! directory's pin for as long as the program runs.
//!
//! Installed once and never replaced, so what it does is kept to the
//! least: find its name, resolve, run. Linux runs the program in its place
//! (systemd sees collied itself), the pin's descriptor passed on and
//! named in `COLLIE_PIN_FD`, for the program to close once it holds its
//! own; Windows runs it and waits, its exit code passed back.

use std::ffi::OsString;
use std::process::ExitCode;

use collie_config::install::{self, LAUNCHED};

fn fail(message: &str) -> ExitCode {
    #[expect(clippy::print_stderr, reason = "a command-line program's error")]
    {
        eprintln!("collie: {message}");
    }
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return fail(&format!("cannot find this program: {e}")),
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let name = exe
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let (Some(program), Some(dir)) = (LAUNCHED.iter().find(|p| **p == name), exe.parent()) else {
        // As it is shipped, in a version directory.
        if args == ["--version"] {
            #[expect(clippy::print_stdout, reason = "what --version prints")]
            {
                println!("{} {}", install::LAUNCHER, env!("CARGO_PKG_VERSION"));
            }
            return ExitCode::SUCCESS;
        }
        return fail(&format!(
            "{} is installed by collie update as {}",
            install::LAUNCHER,
            LAUNCHED.join(", ")
        ));
    };
    match install::resolve(dir, program) {
        Ok((path, pin)) => install::hand_over(&path, args, Some(pin))
            .unwrap_or_else(|e| fail(&format!("cannot run {}: {e}", path.display()))),
        Err(e) => fail(&e.to_string()),
    }
}
