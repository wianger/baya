//! Workspace tooling. Run through the `cargo xtask` alias.

mod android;
mod layers;
mod notices;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  check-layers             enforce the crate layering rules (design §P2)
  e2e [<test>…]            build the host binaries and run the tests that start them
  e2e --agent              the same with the real agent in COLLIE_AGENT
  bench                    build optimised and run the streaming benchmark (Linux)
  gen-contracts            regenerate the golden vectors in contracts/
  android-build [--release] build mobile-ffi for Android and generate its Kotlin bindings";

/// The test targets `cargo xtask e2e` runs.
const E2E: &[&str] = &[
    "workers",
    "sessions",
    "approvals",
    "network",
    "hosts",
    "inbox",
    "local",
    "companions",
    "front",
    "engine",
    "screen",
    "desktop",
    "changes",
    "landing",
    "import",
    "runs",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["check-layers"] => check_layers(),
        ["e2e"] => e2e(E2E),
        ["e2e", "--agent"] => e2e(&["agents"]),
        ["bench"] => bench(),
        ["e2e", tests @ ..] if tests.iter().all(|t| E2E.contains(t)) => e2e(tests),
        ["gen-contracts"] => gen_contracts(),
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

/// Builds the host's binaries, then runs the ignored tests of the `tests`
/// targets, which start them as real processes.
fn e2e(tests: &[&str]) -> Result<(), String> {
    ignored(tests, false)
}

/// The streaming benchmark, everything built optimised.
fn bench() -> Result<(), String> {
    ignored(&["stream"], true)
}

/// Builds the host's binaries, then runs the ignored tests of `tests`
/// against them.
fn ignored(tests: &[&str], release: bool) -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let root = workspace_root();
    let run = |args: &[&str], bins: Option<&Path>| {
        let mut command = Command::new(&cargo);
        command.current_dir(&root).args(args);
        if let Some(bins) = bins {
            command.env("COLLIE_BIN_DIR", bins);
        }
        let status = command
            .status()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("cargo {} failed", args.join(" ")))
        }
    };
    let profile: &[&str] = if release { &["--release"] } else { &[] };
    let mut build = vec![
        "build",
        "--locked",
        "--bins",
        "-p",
        "acp-worker",
        "-p",
        "collied",
        "-p",
        "testkit",
    ];
    build.extend(profile);
    run(&build, None)?;
    let bins = root
        .join("target")
        .join(if release { "release" } else { "debug" });
    let mut args = vec!["test", "--locked", "-p", "testkit"];
    args.extend(profile);
    for test in tests {
        args.extend(["--test", test]);
    }
    args.extend(["--", "--ignored", "--nocapture"]);
    run(&args, Some(&bins))
}

fn check_layers() -> Result<(), String> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .current_dir(workspace_root())
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let graph = layers::Graph::from_metadata(&metadata)?;
    let mut violations = graph.check();
    violations.extend(layers::network_mentions(&metadata)?);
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

/// Crates whose `contracts` integration test owns files in `contracts/`.
const CONTRACT_CRATES: &[&str] = &["core-schema"];

/// Reruns the contract tests in bless mode, which rewrites the vectors.
fn gen_contracts() -> Result<(), String> {
    let mut command = Command::new("cargo");
    command
        .current_dir(workspace_root())
        .env("COLLIE_BLESS", "1")
        .args(["test", "--locked"]);
    for package in CONTRACT_CRATES {
        command.args(["--package", package]);
    }
    run(command.args(["--test", "contracts"]))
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
