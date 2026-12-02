//! Workspace tooling. Run through the `cargo xtask` alias.

mod android;
mod layers;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  check-layers             enforce the crate layering rules (design §P2)
  android-build [--release] build mobile-ffi for Android and generate its Kotlin bindings";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["check-layers"] => check_layers(),
        ["android-build"] => android::build(false),
        ["android-build", "--release"] => android::build(true),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            #[expect(clippy::print_stderr, reason = "xtask reports failures on stderr")]
            {
                eprintln!("{message}");
            }
            ExitCode::FAILURE
        }
    }
}

fn check_layers() -> Result<(), String> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .current_dir(workspace_root())
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let graph = layers::Graph::from_metadata(&metadata)?;
    let violations = graph.check();
    if violations.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = violations.iter().map(|v| format!("  {v}")).collect();
    Err(format!(
        "check-layers: {} violation(s)\n{}",
        violations.len(),
        lines.join("\n")
    ))
}

pub(crate) fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives one level below the workspace root")
        .to_path_buf()
}

pub(crate) fn run(command: &mut Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|e| format!("failed to start {}: {e}", command.get_program().display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?} exited with {status}"))
    }
}
