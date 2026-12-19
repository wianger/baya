//! Keys come in whole, however fast: a burst larger than one read is
//! read to its end without waiting for another key, and a terminal that
//! hangs up ends the reading instead of spinning. Run in a child process
//! on a pseudo-terminal of its own, as the desk runs, with and without the
//! terminal as its controlling one.
#![cfg(target_os = "linux")]

use std::io::{Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind};

/// Set in the child: where it writes what it read.
const CHILD: &str = "COLLIE_TEST_KEYS_OUT";

/// How many plain letters and Kitty-reported letters the burst holds.
const PLAIN: usize = 4_000;
const KITTY: usize = 400;

/// The child: raw mode, then every key the desk's reader gives until Enter
/// (or the end), counted.
fn child(out: &str) {
    crossterm::terminal::enable_raw_mode().unwrap();
    let mut stdout = std::io::stdout();
    stdout.write_all(b"R").unwrap();
    stdout.flush().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    desktop_tui::keys::start(move |read| tx.send(read).is_ok());
    let (mut presses, mut releases, mut enter) = (0usize, 0usize, false);
    let ended = loop {
        match rx.recv() {
            Ok(Ok(Event::Key(key))) if key.code == KeyCode::Enter => {
                enter = true;
                break "enter";
            }
            Ok(Ok(Event::Key(key))) if key.kind == KeyEventKind::Release => releases += 1,
            Ok(Ok(Event::Key(_))) => presses += 1,
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break "error",
        }
    };
    std::fs::write(out, format!("{presses} {releases} {enter} {ended}")).unwrap();
    // A reader that cannot stop ends with the process, as the desk's does.
    std::process::exit(0);
}

/// A pseudo-terminal: its master, and a child reading keys on its other
/// side.
fn start(controlling: bool, out: &std::path::Path) -> (std::fs::File, Child) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let side = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap()
    };
    let exe = std::env::current_exe().unwrap();
    let mut command = if controlling {
        // A session of its own, the terminal its controlling one.
        let mut c = Command::new("setsid");
        c.args(["--ctty", "--wait"]).arg(exe);
        c
    } else {
        Command::new(exe)
    };
    let child = command
        .args(["--exact", "--nocapture", "a_burst_of_keys_comes_whole"])
        .env(CHILD, out)
        .stdin(Stdio::from(side()))
        .stdout(Stdio::from(side()))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut master = std::fs::File::from(master);
    // Ready once raw: anything sent before would meet the line discipline.
    let mut seen = Vec::new();
    let until = Instant::now() + Duration::from_secs(10);
    while !seen.contains(&b'R') {
        assert!(Instant::now() < until, "the child never got ready");
        let mut chunk = [0u8; 64];
        let n = master.read(&mut chunk).unwrap();
        seen.extend_from_slice(&chunk[..n]);
    }
    (master, child)
}

/// The burst: plain letters, then letters reported as Kitty presses and
/// releases, in one write far larger than a read.
fn burst() -> Vec<u8> {
    let mut bytes = vec![b'a'; PLAIN];
    for _ in 0..KITTY {
        bytes.extend_from_slice(b"\x1b[98u\x1b[98;1:3u");
    }
    bytes
}

/// What the child said, once it ended within `within`.
fn said(mut child: Child, out: &std::path::Path, within: Duration) -> String {
    let until = Instant::now() + within;
    loop {
        if child.try_wait().unwrap().is_some() {
            return std::fs::read_to_string(out).unwrap_or_default();
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the child was still reading after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_burst_of_keys_comes_whole() {
    if let Ok(out) = std::env::var(CHILD) {
        child(&out);
        return;
    }
    for controlling in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("said");
        let (mut master, child) = start(controlling, &out);
        master.write_all(&burst()).unwrap();
        master.write_all(b"\r").unwrap();
        master.flush().unwrap();
        let said = said(child, &out, Duration::from_secs(5));
        assert_eq!(
            said,
            format!("{} {KITTY} true enter", PLAIN + KITTY),
            "controlling: {controlling}"
        );
    }
}

/// A terminal that hangs up mid-burst ends the reading: the child neither
/// waits for a key that cannot come nor spins.
#[test]
fn a_terminal_that_hangs_up_ends_the_reading() {
    if std::env::var(CHILD).is_ok() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("said");
    let (mut master, child) = start(false, &out);
    master.write_all(&burst()).unwrap();
    master.flush().unwrap();
    drop(master);
    let said = said(child, &out, Duration::from_secs(5));
    assert!(said.ends_with("false error"), "{said}");
}
