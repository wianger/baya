//! A panic is kept for the next start, which says so once it has shown.

use std::process::Command;

use desktop_tui::crash::{Crashes, NOTICE};
use desktop_tui::model::Desk;
use desktop_tui::view::Painter;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// Set in the child this test starts: it panics there.
const CHILD: &str = "COLLIE_TEST_PANIC_ROOT";

/// A desk that panics leaves its message, where it happened and a
/// backtrace in the log, then the marker; a second panic is added after
/// the first.
#[test]
fn a_panic_is_kept_for_the_next_start() {
    if let Some(root) = std::env::var_os(CHILD) {
        Crashes::under(std::path::Path::new(&root)).install();
        panic!("the desk fell over");
    }
    let dir = tempfile::tempdir().unwrap();
    let crashes = Crashes::under(dir.path());
    for _ in 0..2 {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_panic_is_kept_for_the_next_start",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        assert!(!out.status.success(), "the child did not panic");
    }
    let log = std::fs::read_to_string(crashes.log()).unwrap();
    assert_eq!(log.matches("--- panic at").count(), 2, "{log}");
    assert_eq!(log.matches("the desk fell over").count(), 2, "{log}");
    assert!(
        log.contains("tests/crash.rs:") || log.contains("tests\\crash.rs:"),
        "{log}"
    );
    assert!(
        log.contains("a_panic_is_kept_for_the_next_start"),
        "no backtrace: {log}"
    );
    assert!(crashes.previous());
}

/// The notice goes only once a frame showed all of it: not before a
/// frame, nor when the frame was too small for it.
#[test]
fn the_notice_of_a_panic_goes_only_once_it_shows() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("desktop.panicked"), b"").unwrap();
    let crashes = Crashes::under(dir.path());
    assert!(crashes.previous());
    let mut desk = Desk::default();
    desk.trouble(NOTICE.to_owned());
    let mut painter = Painter::default();
    assert!(!crashes.noticed(&painter.painted), "said before any frame");
    for (width, height) in [(10, 3), (40, 10)] {
        draw(&desk, &mut painter, width, height);
        assert!(
            !crashes.noticed(&painter.painted),
            "said at {width}×{height}"
        );
        assert!(crashes.previous());
    }
    draw(&desk, &mut painter, 120, 30);
    assert!(crashes.noticed(&painter.painted));
    assert!(!crashes.previous(), "the marker stayed");
}

fn draw(desk: &Desk, painter: &mut Painter, width: u16, height: u16) {
    Terminal::new(TestBackend::new(width, height))
        .unwrap()
        .draw(|frame| desktop_tui::view::draw(frame, desk, painter))
        .unwrap();
}
