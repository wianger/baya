//! A screen too large for one frame goes in parts, each within the budget,
//! and is drawn whole as the engine has it; a cell's text is cut to what a
//! frame carries.

mod common;

use std::fmt::Write as _;

use core_ports::VtEngine as _;
use core_reducer::{TermOutcome, Terminal};
use core_schema::codec;
use core_schema::ids::TermId;
use core_schema::term::{MAX_CELL_TEXT, TermFrame};
use term_vt::{Config, GhosttyEngine};

/// What the parts of a 200×100 screen of coloured cells are cut to.
const BUDGET: usize = 64 << 10;

#[test]
fn a_screen_too_large_comes_in_parts_and_is_drawn_whole() {
    let mut vt = GhosttyEngine::new(TermId(1), 200, 100, Config::new(testkit::TERM_PROFILE));
    // Every cell a colour of its own beside its neighbours: no run is
    // longer than a cell, and the screen's styles are many.
    let mut screen = String::new();
    for (i, letter) in (0..200 * 100).zip((b'a'..=b'z').cycle()) {
        let _ = write!(screen, "\x1b[38;5;{}m{}", i % 251, char::from(letter));
    }
    vt.feed(screen.as_bytes());
    let snapshot = vt.snapshot();
    let whole = {
        let mut receiver = Terminal::default();
        common::apply(&mut receiver, TermFrame::Snapshot(snapshot.clone()));
        common::drawn(receiver.screen().unwrap())
    };
    let frames = snapshot.into_parts(BUDGET);
    assert!(frames.len() > 2, "{} frames", frames.len());
    let mut receiver = Terminal::default();
    let last = frames.len() - 1;
    for (i, frame) in frames.into_iter().enumerate() {
        let size = codec::encode(&frame).len();
        assert!(size <= BUDGET, "part {i} of {size} bytes");
        let (next, outcome) = std::mem::take(&mut receiver).apply(frame);
        receiver = next;
        if i < last {
            assert_eq!(outcome, TermOutcome::Held, "part {i}");
            assert!(receiver.screen().is_none(), "drawn before it was whole");
        } else {
            assert_eq!(outcome, TermOutcome::Applied);
        }
    }
    assert_eq!(common::drawn(receiver.screen().unwrap()), whole);
}

#[test]
fn a_cells_text_is_cut_at_a_character() {
    let mut vt = GhosttyEngine::new(TermId(1), 10, 2, Config::new(testkit::TERM_PROFILE));
    vt.feed(format!("e{}", "\u{302}".repeat(40)).as_bytes());
    let snapshot = vt.snapshot();
    let first = &snapshot.lines[0].runs[0].cell.grapheme;
    assert!(first.starts_with("e\u{302}"), "{first:?}");
    assert!(first.len() <= MAX_CELL_TEXT, "{} bytes", first.len());
    let mut receiver = Terminal::default();
    common::apply(&mut receiver, TermFrame::Snapshot(snapshot));
}
