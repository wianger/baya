//! The launcher as installed: it runs the version `active.json` names,
//! with the arguments it was given, the version pinned all along, and
//! names the descriptor holding the pin for the program to let go of.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use collie_config::install::{Active, version_dir};

/// A program that says which version it is, its arguments, whether its
/// version directory is pinned, and whether `COLLIE_PIN_FD` names a
/// descriptor on its pin file, then exits with 7.
fn program(dir: &Path, version: &str, name: &str) {
    let path = version_dir(dir, version).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             if flock -n -x \"$(dirname \"$0\")/.pin\" true; then pin=unpinned; else pin=pinned; fi\n\
             if [ \"$(readlink /proc/$$/fd/$COLLIE_PIN_FD)\" = \"$(readlink -f \"$(dirname \"$0\")/.pin\")\" ]; \
             then fd=named; else fd=unnamed; fi\n\
             echo \"{version} $pin $fd $*\"\n\
             exit 7\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// [command]'s output. Another test's child, between its fork and its exec,
/// can still hold a program this test just wrote open for writing; running
/// it then fails as busy until that child has exec'd, so it is tried again.
fn output(command: &mut Command) -> std::process::Output {
    let mut tries = 0;
    loop {
        match command.output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 100 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result.unwrap(),
        }
    }
}

fn launcher(dir: &Path, name: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::copy(env!("CARGO_BIN_EXE_collie-launch"), &path).unwrap();
    path
}

#[test]
fn each_program_runs_its_version_pinned() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for version in ["0.1.0", "0.2.0"] {
        program(dir, version, "collie");
        program(dir, version, "collied");
    }
    Active {
        version: "0.2.0".to_owned(),
        previous: Some("0.1.0".to_owned()),
        proven: false,
    }
    .write(dir)
    .unwrap();
    let run = |name: &str| {
        let out = output(Command::new(launcher(dir, name)).args(["doctor", "a b"]));
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    // On trial: collied runs the new version, collie the old.
    assert_eq!(
        run("collied"),
        (Some(7), "0.2.0 pinned named doctor a b\n".to_owned())
    );
    assert_eq!(
        run("collie"),
        (Some(7), "0.1.0 pinned named doctor a b\n".to_owned())
    );
}

#[test]
fn without_an_installation_it_says_what_to_run() {
    let tmp = tempfile::tempdir().unwrap();
    let out = output(&mut Command::new(launcher(tmp.path(), "collie")));
    assert!(!out.status.success());
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("run collie update"), "{said}");
    // As shipped, it only says what it is.
    let out = Command::new(env!("CARGO_BIN_EXE_collie-launch"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("collie-launch {}\n", env!("CARGO_PKG_VERSION"))
    );
}
