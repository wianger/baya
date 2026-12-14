//! Resizes that cut through a wide character. Ghostty a887df4 left a wide
//! character's head in the last column of a narrowed alternate screen, and
//! inserting blanks on that row then cleared a cell past its end: fixed by
//! the backport in `vendor/libghostty-vt-sys/patches`.

mod common;

use core_ports::VtEngine as _;
use core_reducer::Terminal;
use core_schema::ids::TermId;
use core_schema::term::TermFrame;
use term_vt::GhosttyEngine;

fn text(vt: &mut GhosttyEngine) -> String {
    let mut receiver = Terminal::default();
    common::apply(&mut receiver, TermFrame::Snapshot(vt.snapshot()));
    common::render(receiver.screen().unwrap())
}

#[test]
fn narrowing_the_alternate_screen_clears_a_wide_char_it_cuts() {
    let mut vt = GhosttyEngine::new(TermId(1), 4, 2, term_vt::Config::new(testkit::TERM_PROFILE));
    vt.feed(b"\x1b[?1049h");
    vt.feed("ab\u{4e2d}".as_bytes());
    vt.resize(3, 2);
    assert!(text(&mut vt).starts_with("|ab |\n"), "{}", text(&mut vt));
    // Blanks inserted on that row shift it right, within the row.
    vt.feed(b"\x1b[1;1H\x1b[@");
    assert!(text(&mut vt).starts_with("| ab|\n"), "{}", text(&mut vt));
}
