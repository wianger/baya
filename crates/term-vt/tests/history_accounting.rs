//! Ghostty's history accounting (Collie's patch to the vendored Ghostty):
//! the first row kept is row `pruned_rows` of everything the primary
//! screen ever held, and the revision moves only when rows are renumbered
//! other than by pruning.

use libghostty_vt::Terminal;
use libghostty_vt::terminal::{Options, Point, PointCoordinate};

/// The text of history row `y`.
fn history_row(t: &Terminal<'_, '_>, y: u32) -> String {
    let mut text = String::new();
    for x in 0..12 {
        let cell = t
            .grid_ref(Point::History(PointCoordinate { x, y }))
            .expect("a history cell");
        let mut buf = ['\0'; 8];
        let n = cell.graphemes(&mut buf).expect("graphemes");
        text.extend(&buf[..n]);
    }
    text.trim_end().to_owned()
}

#[test]
fn pruned_rows_name_the_first_row_kept() {
    let mut t = Terminal::new(Options {
        cols: 40,
        rows: 10,
        max_scrollback: 64 << 10,
    })
    .unwrap();
    let mut written = 0;
    let mut pruned_seen = false;
    while written < 20_000 {
        t.vt_write(format!("row {written}\r\n").as_bytes());
        written += 1;
        let history = t.primary_history().unwrap();
        if history.pruned_rows > 0 {
            pruned_seen = true;
        }
        if written % 997 == 0 && history.scrollback_rows > 0 {
            assert_eq!(history_row(&t, 0), format!("row {}", history.pruned_rows));
            let last = u32::try_from(history.scrollback_rows - 1).unwrap();
            let id = history.pruned_rows + u64::from(last);
            assert_eq!(history_row(&t, last), format!("row {id}"));
        }
    }
    assert!(pruned_seen, "the limit never pruned");
    assert_eq!(
        t.primary_history().unwrap().revision,
        0,
        "pruning renumbered"
    );
}

#[test]
fn erasing_history_and_resizing_move_the_revision() {
    let mut t = Terminal::new(Options {
        cols: 40,
        rows: 10,
        max_scrollback: 1 << 20,
    })
    .unwrap();
    for i in 0..100 {
        t.vt_write(format!("row {i}\r\n").as_bytes());
    }
    let before = t.primary_history().unwrap();
    assert_eq!((before.pruned_rows, before.scrollback_rows), (0, 91));
    // The alternate screen leaves the primary's history as it was.
    t.vt_write(b"\x1b[?1049h\x1b[2Jalt\x1b[?1049l");
    assert_eq!(t.primary_history().unwrap().revision, before.revision);
    t.vt_write(b"\x1b[3J");
    let erased = t.primary_history().unwrap();
    assert!(erased.revision > before.revision);
    assert_eq!(erased.scrollback_rows, 0);
    t.resize(30, 10, 1, 1).unwrap();
    assert!(t.primary_history().unwrap().revision > erased.revision);
}
