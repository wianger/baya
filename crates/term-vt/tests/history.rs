//! History through the engine: where it is, its rows by number, links,
//! repaints that must not add to it, and reading it without disturbing the
//! live frames.

use core_ports::VtEngine as _;
use core_schema::ids::TermId;
use core_schema::term::{CellWidth, History, Row, RowId, RowsRefused, TermFrame};
use term_vt::{Config, GhosttyEngine};
use testkit::contract::row_text;

const CONFIG: Config = Config {
    profile: testkit::TERM_PROFILE,
    scrollback: 1 << 20,
    generation: 100,
    capture: false,
};

fn engine(cols: u16, rows: u16) -> GhosttyEngine {
    GhosttyEngine::new(TermId(1), cols, rows, CONFIG)
}

fn history(vt: &mut GhosttyEngine) -> History {
    vt.snapshot().history
}

fn text(row: &Row) -> String {
    row_text(row).trim_end().to_owned()
}

#[test]
fn rows_scrolled_off_are_numbered_and_served() {
    let mut vt = engine(20, 5);
    for i in 0..50 {
        vt.feed(format!("line {i}\r\n").as_bytes());
    }
    let h = history(&mut vt);
    assert_eq!(h.generation, CONFIG.generation);
    assert_eq!((h.first, h.top), (RowId(0), RowId(46)));
    let page = vt.rows(h.generation, RowId(10), 7).unwrap();
    assert_eq!(page.from, RowId(10));
    let texts: Vec<String> = page.rows.iter().map(text).collect();
    assert_eq!(
        texts,
        (10..17).map(|i| format!("line {i}")).collect::<Vec<_>>()
    );
    // A page never runs into the screen.
    let tail = vt.rows(h.generation, RowId(44), 100).unwrap();
    assert_eq!(tail.rows.len(), 2);
    assert_eq!(text(&tail.rows[1]), "line 45");
    // The screen is untouched by reading.
    assert_eq!(text(&vt.snapshot().lines[0]), "line 46");
}

#[test]
fn identical_lines_scrolling_still_make_frames() {
    let mut vt = engine(20, 3);
    for _ in 0..5 {
        vt.feed(b"same\r\n");
    }
    let before = vt.frame_no();
    let top = history(&mut vt).top;
    vt.feed(b"same\r\n");
    assert!(vt.frame_no() > before, "history moved without a frame");
    match vt.frame_since(before) {
        Some(TermFrame::Diff(diff)) => assert_eq!(diff.history.top.0, top.0 + 1),
        other => panic!("{other:?}"),
    }
}

#[test]
fn page_styles_are_the_pages_own() {
    let mut vt = engine(20, 3);
    vt.feed(b"\x1b[1;31mbold red\x1b[0m\r\n\x1b[4mlined\x1b[0m\r\n");
    for _ in 0..5 {
        vt.feed(b"\r\n");
    }
    let live_styles = vt.snapshot().styles;
    let h = history(&mut vt);
    let page = vt.rows(h.generation, RowId(0), 2).unwrap();
    let first = &page.rows[0].runs[0];
    let style = page
        .styles
        .iter()
        .find(|e| e.id == first.cell.style)
        .expect("the page names its styles")
        .style;
    assert_eq!(
        style.attrs & core_schema::term::Style::BOLD,
        core_schema::term::Style::BOLD
    );
    // Reading left the live table as it was.
    assert_eq!(vt.snapshot().styles, live_styles);
}

#[test]
fn hyperlinks_are_spans_on_screen_and_in_history() {
    let mut vt = engine(30, 3);
    vt.feed(b"see \x1b]8;;https://example.org/a\x1b\\the docs\x1b]8;;\x1b\\ here\r\n");
    let row = &vt.snapshot().lines[0];
    assert_eq!(row.links.len(), 1);
    assert_eq!((row.links[0].from, row.links[0].to), (4, 12));
    assert_eq!(row.links[0].uri, "https://example.org/a");
    for _ in 0..5 {
        vt.feed(b"\r\n");
    }
    let h = history(&mut vt);
    let page = vt.rows(h.generation, RowId(0), 1).unwrap();
    assert_eq!(page.rows[0].links, row.links);
}

#[test]
fn a_wide_character_that_wraps_leaves_a_pad() {
    let mut vt = engine(5, 3);
    vt.feed("abcd好".as_bytes());
    let lines = vt.snapshot().lines;
    assert!(lines[0].wrapped);
    let last = lines[0].runs.last().expect("cells");
    assert_eq!(last.cell.width, CellWidth::WrapPad);
    assert_eq!(lines[1].runs[0].cell.grapheme, "好");
    assert_eq!(lines[1].runs[0].cell.width, CellWidth::Wide);
}

#[test]
fn a_repaint_does_not_add_the_screen_it_replaces_to_history() {
    let prompt = b"\x1b]133;A\x07$ \x1b]133;B\x07";
    let paint = |vt: &mut GhosttyEngine, repaint: bool| {
        let mut bytes = b"\x18\x1b[!p\x1b[H\x1b[2J".to_vec();
        for i in 46..50 {
            bytes.extend_from_slice(format!("line {i}\r\n").as_bytes());
        }
        bytes.extend_from_slice(b"$ ");
        if repaint {
            vt.repaint(&bytes);
        } else {
            vt.feed(&bytes);
        }
    };
    let mut fed = engine(20, 5);
    let mut repainted = engine(20, 5);
    for vt in [&mut fed, &mut repainted] {
        for i in 0..50 {
            vt.feed(format!("line {i}\r\n").as_bytes());
        }
        vt.feed(prompt);
    }
    let before = history(&mut repainted).top;
    // As output, a full erase at a prompt keeps the screen in history:
    // what a shell's clear should do.
    paint(&mut fed, false);
    assert!(history(&mut fed).top > before);
    paint(&mut repainted, true);
    assert_eq!(history(&mut repainted).top, before);
    assert_eq!(text(&repainted.snapshot().lines[0]), "line 46");
}

#[test]
fn rows_of_another_generation_or_outside_are_refused() {
    let mut vt = engine(20, 5);
    for i in 0..30 {
        vt.feed(format!("line {i}\r\n").as_bytes());
    }
    let h = history(&mut vt);
    assert!(matches!(
        vt.rows(h.generation, h.top, 1),
        Err(RowsRefused::Outside(now)) if now == h
    ));
    vt.resize(15, 5);
    let after = history(&mut vt);
    assert_ne!(after.generation, h.generation);
    assert!(matches!(
        vt.rows(h.generation, RowId(0), 1),
        Err(RowsRefused::Stale(now)) if now == after
    ));
    vt.feed(b"\x1b[?1049h");
    assert!(matches!(
        vt.rows(after.generation, after.first, 1),
        Err(RowsRefused::Unavailable(_))
    ));
}

#[test]
fn erasing_history_starts_a_new_generation() {
    let mut vt = engine(20, 5);
    for i in 0..30 {
        vt.feed(format!("line {i}\r\n").as_bytes());
    }
    let h = history(&mut vt);
    vt.feed(b"\x1b[3J");
    let after = history(&mut vt);
    assert_eq!(after.generation, h.generation + 1);
    assert_eq!(after.first, after.top);
}

/// A tiny deterministic generator, so the test needs no dependency.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        usize::try_from(self.0 >> 33).unwrap() % below
    }
}

/// Reading history between feeds changes no frame: every frame matches one
/// from an engine that was fed the same bytes and never read.
#[test]
fn reading_history_leaves_the_live_frames_alone() {
    let mut read = engine(24, 6);
    let mut control = engine(24, 6);
    let mut rng = Lcg(7);
    let mut stream = Vec::new();
    for i in 0..400 {
        match rng.next(6) {
            0 => stream
                .extend_from_slice(format!("\x1b[3{}mcolour {i}\x1b[0m\r\n", i % 8).as_bytes()),
            1 => stream.extend_from_slice(format!("progress {i}%\r").as_bytes()),
            2 => stream.extend_from_slice("宽字符换行测试文本\r\n".as_bytes()),
            3 => stream.extend_from_slice(b"\x1b[2;1Hoverwrite\x1b[6;1H"),
            4 => stream.extend_from_slice(b"\x1b]8;;https://e.x\x1b\\link\x1b]8;;\x1b\\ text\r\n"),
            _ => stream.extend_from_slice(format!("plain line {i}\r\n").as_bytes()),
        }
    }
    let (mut sent_read, mut sent_control) = (u64::MAX, u64::MAX);
    let mut at = 0;
    while at < stream.len() {
        let len = 1 + rng.next(64);
        let chunk = &stream[at..(at + len).min(stream.len())];
        at += len;
        read.feed(chunk);
        control.feed(chunk);
        if rng.next(3) == 0 {
            let h = history(&mut read);
            if h.top > h.first {
                let span = usize::try_from(h.top.0 - h.first.0).unwrap();
                let from = RowId(h.first.0 + rng.next(span) as u64);
                read.rows(h.generation, from, 1 + u16::try_from(rng.next(40)).unwrap())
                    .unwrap();
            }
        }
        let a = read.frame_since(sent_read);
        let b = control.frame_since(sent_control);
        let strip = |frame: &Option<TermFrame>| match frame {
            Some(TermFrame::Snapshot(s)) => Some((s.lines.clone(), s.cursor, s.history)),
            Some(TermFrame::Diff(d)) => Some((
                d.changed.iter().map(|c| c.row.clone()).collect(),
                d.cursor,
                d.history,
            )),
            Some(TermFrame::Lines(_)) => panic!("an engine made a part"),
            None => None,
        };
        assert_eq!(strip(&a), strip(&b), "after {at} bytes");
        sent_read = read.frame_no();
        sent_control = control.frame_no();
    }
}

/// While nobody watches, output still goes into history; watching again
/// gives the screen an engine that was watched all along shows.
#[test]
fn an_unwatched_engine_keeps_up() {
    let mut watched = engine(20, 5);
    let mut unwatched = engine(20, 5);
    unwatched.watch(false);
    for i in 0..40 {
        let line = format!("\x1b[1mline\x1b[0m {i}\r\n");
        watched.feed(line.as_bytes());
        unwatched.feed(line.as_bytes());
    }
    unwatched.watch(true);
    let (a, b) = (watched.snapshot(), unwatched.snapshot());
    assert_eq!(a.lines, b.lines);
    assert_eq!(a.history, b.history);
    let page = unwatched.rows(b.history.generation, RowId(3), 1).unwrap();
    assert_eq!(text(&page.rows[0]), "line 3");
}
