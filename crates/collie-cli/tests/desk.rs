//! Bare `collie` opens the desk: the `collie-desktop` beside it, on the
//! data directory its commands use, pinned as it is.

use std::process::{Command, Stdio};

const COLLIE: &str = env!("CARGO_BIN_EXE_collie");

#[test]
fn without_a_terminal_it_says_so_and_how_it_is_used() {
    let out = Command::new(COLLIE).stdin(Stdio::null()).output().unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.contains("the desk needs a terminal"), "{said}");
    assert!(said.contains("usage: collie [<command>]"), "{said}");
}

/// Run from a version directory, in a terminal (`script` gives it one),
/// `collie` becomes the desk beside it: told the data directory, the
/// version still pinned while it runs, its exit code `collie`'s.
#[cfg(target_os = "linux")]
#[test]
fn in_a_terminal_it_becomes_the_desk_beside_it_still_pinned() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let version = tmp
        .path()
        .join(collie_config::install::VERSIONS)
        .join("0.1.0");
    std::fs::create_dir_all(&version).unwrap();
    let collie = version.join("collie");
    std::fs::copy(COLLIE, &collie).unwrap();
    let desktop = version.join("collie-desktop");
    // What it was given, whether the descriptor it was told of is open,
    // and whether the version can be taken from under it.
    std::fs::write(
        &desktop,
        "#!/bin/sh\n\
         d=$(dirname \"$0\")\n\
         {\n\
           printf '%s\\n' \"$@\"\n\
           [ -n \"$COLLIE_PIN_FD\" ] && [ -e \"/proc/self/fd/$COLLIE_PIN_FD\" ] && echo passed\n\
           flock -n -x \"$d/.pin\" true || echo held\n\
         } > \"$d/ran\"\n\
         exit 7\n",
    )
    .unwrap();
    std::fs::set_permissions(&desktop, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();

    let line = format!("'{}' --root '{}'", collie.display(), root.display());
    let status = Command::new("script")
        .args(["-qec", &line, "/dev/null"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(7));
    let ran = std::fs::read_to_string(version.join("ran")).unwrap();
    assert_eq!(ran, format!("--root\n{}\npassed\nheld\n", root.display()));
}
