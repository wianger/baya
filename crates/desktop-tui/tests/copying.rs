//! Copy mode: a terminal's screen frozen, its history read in pages, a
//! cursor over both; from the desk, keys never reach the program.

use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellPx, CellWidth, Color, Cursor, CursorShape, History, Row, RowId, RowsRefused, Run,
    Style, StyleEntry, TermModes, TermRows, TermSnapshot, Underline,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use desktop_tui::copying::{Copying, Step};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::panes::Leaf;
use desktop_tui::shells::News;
use testkit::contract::row_text;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn row(text: &str) -> Row {
    Row {
        runs: text
            .chars()
            .map(|c| Run {
                cell: Cell {
                    grapheme: c.to_string(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: 1,
            })
            .collect(),
        wrapped: false,
        links: Vec::new(),
    }
}

fn plain() -> Vec<StyleEntry> {
    vec![StyleEntry {
        id: StyleId(0),
        style: Style {
            fg: Color::Default,
            bg: Color::Default,
            underline_color: Color::Default,
            underline: Underline::None,
            attrs: 0,
        },
    }]
}

/// A screen of `rows` rows reading `screen N`, row `top` its first, the
/// history kept from `first`, numbered in `generation`.
fn screen(generation: u64, first: u64, top: u64, rows: u16, modes: u32) -> TermSnapshot {
    TermSnapshot {
        term_id: TermId(1),
        frame_no: 1,
        cols: 20,
        rows,
        cursor: Cursor {
            col: 2,
            row: rows - 1,
            visible: true,
            blinking: false,
            shape: CursorShape::Block,
        },
        modes: TermModes {
            bits: modes,
            kitty_keyboard: 0,
        },
        history: History {
            generation,
            first: RowId(first),
            top: RowId(top),
            image_rev: 0,
        },
        styles: plain(),
        lines: (0..u64::from(rows))
            .map(|i| row(&format!("screen {}", top + i)))
            .collect(),
        cell_px: CellPx {
            width: 10,
            height: 20,
        },
        images: Vec::new(),
    }
}

/// History rows `from..from + count` reading `history N`.
fn page(generation: u64, from: RowId, count: u16) -> TermRows {
    TermRows {
        generation,
        from,
        rows: (0..u64::from(count))
            .map(|i| row(&format!("history {}", from.0 + i)))
            .collect(),
        styles: plain(),
        images: Vec::new(),
        image_rev: 0,
    }
}

fn text_at(copying: &Copying, id: u64) -> Option<String> {
    copying
        .row(id)
        .map(|(row, _)| row_text(row).trim_end().to_owned())
}

/// Reads every page copy mode asks for, as the engine would, history
/// being rows `first..top`.
fn serve(copying: &mut Copying, first: u64) {
    while let Some((generation, from, count)) = copying.wants() {
        let top = copying.frozen.history.top.0;
        let from = RowId(from.0.max(first));
        let count = u16::try_from((top - from.0).min(u64::from(count))).unwrap();
        copying.took(Ok(page(generation, from, count)));
    }
}

#[test]
fn the_screen_is_frozen_and_history_read_above_it() {
    let mut copying = Copying::new(TermId(1), 1, screen(7, 0, 1_000, 10, 0));
    // The cursor where the terminal's was, the view on the screen.
    assert_eq!(copying.cursor, (1_009, 2));
    assert_eq!(copying.top, 1_000);
    // Pages above the view are asked for, at most one at a time.
    let (generation, from, count) = copying.wants().unwrap();
    assert_eq!((generation, from), (7, RowId(800)));
    assert_eq!(count, 200);
    assert_eq!(copying.wants(), None);
    copying.took(Ok(page(7, from, count)));
    assert_eq!(text_at(&copying, 999).as_deref(), Some("history 999"));
    assert_eq!(text_at(&copying, 1_000).as_deref(), Some("screen 1000"));

    // A page up: the view and the cursor go up together.
    assert_eq!(copying.key(key(KeyCode::PageUp)), Step::Moved);
    assert_eq!((copying.top, copying.cursor.0), (992, 1_001));
    // Live output goes on: counted, never spliced into the view.
    copying.live(&screen(7, 0, 1_005, 10, 0));
    assert_eq!(copying.newer, 5);
    assert_eq!(text_at(&copying, 1_000).as_deref(), Some("screen 1000"));

    // To the oldest row: everything above is read on the way.
    assert_eq!(copying.key(key(KeyCode::Char('g'))), Step::Moved);
    serve(&mut copying, 0);
    assert_eq!((copying.top, copying.cursor.0), (0, 0));
    assert_eq!(text_at(&copying, 0).as_deref(), Some("history 0"));
    // Back to the newest, and out.
    copying.key(key(KeyCode::Char('G')));
    assert_eq!(copying.cursor.0, 1_009);
    assert_eq!(copying.key(key(KeyCode::Char('q'))), Step::Leave);
    assert_eq!(copying.key(key(KeyCode::Char('z'))), Step::Unknown);
}

#[test]
fn keys_move_the_cursor_within_the_view_and_the_rows() {
    let mut copying = Copying::new(TermId(1), 1, screen(1, 0, 100, 10, 0));
    serve(&mut copying, 0);
    copying.key(key(KeyCode::Char('H')));
    assert_eq!(copying.cursor.0, 100);
    copying.key(key(KeyCode::Char('L')));
    assert_eq!(copying.cursor.0, 109);
    copying.key(key(KeyCode::Char('M')));
    assert_eq!(copying.cursor.0, 105);
    copying.key(ctrl('u'));
    assert_eq!((copying.top, copying.cursor.0), (95, 100));
    copying.key(ctrl('d'));
    assert_eq!((copying.top, copying.cursor.0), (100, 105));
    // Below the screen's last row there is nothing.
    copying.key(key(KeyCode::Char('j')));
    copying.key(ctrl('f'));
    assert_eq!((copying.top, copying.cursor.0), (100, 109));
    // Columns: the line's first and last text, the row's edges.
    copying.key(key(KeyCode::Char('$')));
    assert_eq!(copying.cursor.1, 9);
    copying.key(key(KeyCode::Char('0')));
    assert_eq!(copying.cursor.1, 0);
    copying.key(key(KeyCode::Char('h')));
    assert_eq!(copying.cursor.1, 0);
    for _ in 0..30 {
        copying.key(key(KeyCode::Char('l')));
    }
    assert_eq!(copying.cursor.1, 19);
}

#[test]
fn history_dropped_meanwhile_is_said_and_what_is_held_stays() {
    let mut copying = Copying::new(TermId(1), 1, screen(3, 0, 500, 10, 0));
    serve(&mut copying, 0);
    copying.key(key(KeyCode::Char('g')));
    serve(&mut copying, 0);
    assert_eq!(copying.top, 0);
    // The terminal drops rows below 450: the view goes to the oldest kept.
    copying.live(&screen(3, 450, 520, 10, 0));
    assert_eq!(copying.top, 450);
    assert!(copying.said.as_deref().unwrap().contains("dropped"));
    assert_eq!(copying.newer, 20);

    // Asked for rows gone: the same, from the engine's answer.
    let mut copying = Copying::new(TermId(1), 1, screen(3, 0, 500, 10, 0));
    let (_, _, _) = copying.wants().unwrap();
    copying.took(Err(RowsRefused::Outside(History {
        generation: 3,
        first: RowId(400),
        top: RowId(505),
        image_rev: 0,
    })));
    copying.key(key(KeyCode::Char('g')));
    assert!(copying.cursor.0 >= 400);
}

#[test]
fn history_numbered_again_is_read_no_further() {
    let mut copying = Copying::new(TermId(1), 1, screen(3, 0, 500, 10, 0));
    let (generation, from, count) = copying.wants().unwrap();
    copying.took(Ok(page(generation, from, count)));
    // Resized: another generation.
    copying.live(&screen(4, 0, 480, 12, 0));
    assert!(copying.said.as_deref().unwrap().contains("resized"));
    assert_eq!(copying.wants(), None);
    // What was held can still be read; nothing older.
    copying.key(key(KeyCode::Char('g')));
    assert_eq!(copying.cursor.0, 300);
    assert_eq!(text_at(&copying, 300).as_deref(), Some("history 300"));
    // A page of another generation is never taken.
    let mut copying = Copying::new(TermId(1), 1, screen(3, 0, 500, 10, 0));
    let (_, from, count) = copying.wants().unwrap();
    copying.took(Ok(page(9, from, count)));
    assert_eq!(text_at(&copying, 499), None);
    assert_eq!(copying.wants(), None);
}

#[test]
fn a_full_screen_program_has_only_its_screen() {
    let mut copying = Copying::new(TermId(1), 1, screen(3, 0, 500, 10, TermModes::ALT_SCREEN));
    assert_eq!(copying.wants(), None);
    assert!(copying.said.is_some());
    copying.key(key(KeyCode::Char('g')));
    assert_eq!(copying.cursor.0, 500);
    assert_eq!(text_at(&copying, 500).as_deref(), Some("screen 500"));
}

fn term_info() -> core_ports::TermInfo {
    core_ports::TermInfo {
        id: TermId(1),
        created_ms: 1_700_000_000_001,
        name: None,
        argv: Vec::new(),
        cwd: "/".to_owned(),
        title: String::new(),
        labels: std::collections::BTreeMap::new(),
        cols: 20,
        rows: 10,
        status: None,
        state: core_ports::TermState::Live,
        pid: None,
        foreground: None,
    }
}

/// From the desk: the prefix and `[` freeze the focused terminal; keys
/// move over it and none reach the program; the history it needs is
/// asked of the engine; `q` gives the keys back.
#[test]
fn copy_mode_from_the_desk_takes_the_keys_until_left() {
    let mut desk = Desk::default();
    assert_eq!(
        {
            desk.key(ctrl('b'));
            desk.key(key(KeyCode::Char('t')))
        },
        [Effect::RunShell {
            cwd: None,
            argv: Vec::new()
        }]
    );
    desk.terms_news(News::Started(term_info()));
    let (attach, _) = desk.watched()[&TermId(1)];
    assert!(desk.screen(TermId(1), attach, screen(5, 0, 300, 10, 0)));
    assert_eq!(desk.focus, Focus::Shell);

    desk.key(ctrl('b'));
    let asked = desk.key(key(KeyCode::Char('[')));
    assert_eq!(desk.focus, Focus::Copy);
    assert_eq!(
        asked,
        [Effect::TermRows {
            term: TermId(1),
            attach,
            generation: 5,
            from: RowId(100),
            count: 200,
        }]
    );
    // Its keys are copy mode's, never the program's.
    assert_eq!(desk.key(key(KeyCode::Char('k'))), []);
    assert_eq!(desk.copying.as_ref().unwrap().cursor.0, 308);
    // The rows come; the next page is asked for once the view needs it.
    assert_eq!(
        desk.rows_read(TermId(1), attach, Ok(page(5, RowId(100), 200))),
        []
    );
    // Live output while copying: the view stays.
    assert!(desk.screen(TermId(1), attach, screen(5, 0, 303, 10, 0)));
    assert_eq!(desk.copying.as_ref().unwrap().newer, 3);
    assert_eq!(desk.key(key(KeyCode::Char('q'))), []);
    assert_eq!(desk.focus, Focus::Shell);
    assert!(desk.copying.is_none());

    // Nothing selected: said, copy mode stays. Selected, Enter copies
    // and gives the keys back.
    desk.key(ctrl('b'));
    desk.key(key(KeyCode::Char('[')));
    assert_eq!(desk.key(key(KeyCode::Enter)), []);
    assert_eq!(desk.focus, Focus::Copy);
    assert!(desk.note.as_deref().unwrap().contains("Nothing selected"));
    desk.key(key(KeyCode::Char('V')));
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        [Effect::Copy("screen 312".to_owned())]
    );
    assert_eq!(desk.focus, Focus::Shell);
    assert!(desk.note.as_deref().unwrap().contains("copy 10 characters"));

    // Prefix PageUp: copy mode a page up at once.
    desk.key(ctrl('b'));
    desk.key(key(KeyCode::PageUp));
    assert_eq!(desk.focus, Focus::Copy);
    assert_eq!(desk.copying.as_ref().unwrap().top, 295);
}

/// A screen whose rows read `lines`, the rows marked wrapped where asked.
fn written(lines: &[(&str, bool)]) -> TermSnapshot {
    let rows = u16::try_from(lines.len()).unwrap();
    let mut screen = screen(1, 0, 0, rows, 0);
    screen.lines = lines
        .iter()
        .map(|(text, wrapped)| {
            let mut row = row(&format!("{text:<20}"));
            row.wrapped = *wrapped;
            row
        })
        .collect();
    screen.cursor.row = 0;
    screen.cursor.col = 0;
    screen
}

fn copied(copying: &mut Copying, k: KeyEvent) -> String {
    match copying.key(k) {
        Step::Copy { text, .. } => text,
        other => panic!("nothing copied: {other:?}"),
    }
}

#[test]
fn words_are_crossed_over_wraps_and_lines() {
    let mut copying = Copying::new(
        TermId(1),
        1,
        written(&[("cargo run --bin", false), ("x.rs", false)]),
    );
    let mut at = Vec::new();
    for _ in 0..6 {
        copying.key(key(KeyCode::Char('w')));
        at.push(copying.cursor);
    }
    // cargo, run, --, bin, then the next line's x . rs.
    assert_eq!(at, [(0, 6), (0, 10), (0, 12), (1, 0), (1, 1), (1, 2)]);
    copying.key(key(KeyCode::Char('b')));
    copying.key(key(KeyCode::Char('b')));
    assert_eq!(copying.cursor, (1, 0));
    copying.key(key(KeyCode::Char('b')));
    assert_eq!(copying.cursor, (0, 12));
    copying.key(key(KeyCode::Char('0')));
    copying.key(key(KeyCode::Char('e')));
    assert_eq!(copying.cursor, (0, 4));

    // A word wrapped over two rows is one word.
    let mut copying = Copying::new(
        TermId(1),
        1,
        written(&[("abc                 ", true), ("def ghi", false)]),
    );
    copying.key(key(KeyCode::Char('$')));
    assert_eq!(copying.cursor, (0, 2));
}

#[test]
fn a_selection_is_copied_by_characters_lines_or_a_block() {
    let lines = [
        ("first line", false),
        ("a wrapped line that ", true),
        ("goes on", false),
        ("last", false),
    ];
    let mut copying = Copying::new(TermId(1), 1, written(&lines));
    assert_eq!(
        copying.key(key(KeyCode::Char('y'))),
        Step::Said("Nothing selected: v, V or Ctrl+v starts a selection.")
    );
    // From "line" to "on": the wrap joined, the line ends kept.
    copying.key(key(KeyCode::Char('w')));
    copying.key(key(KeyCode::Char('v')));
    copying.key(key(KeyCode::Char('j')));
    copying.key(key(KeyCode::Char('j')));
    copying.key(key(KeyCode::Char('$')));
    assert_eq!(copying.selected(0), Some(6..20));
    assert_eq!(copying.selected(2), Some(0..7));
    assert_eq!(
        copied(&mut copying, key(KeyCode::Char('y'))),
        "line\na wrapped line that goes on"
    );
    // y keeps the selection.
    assert!(copying.selecting.is_some());

    // Whole lines, wherever the cursor is in them; the start stays.
    copying.key(key(KeyCode::Char('V')));
    copying.key(key(KeyCode::Char('j')));
    assert_eq!(copying.selected(0), Some(0..20));
    assert_eq!(
        copied(&mut copying, key(KeyCode::Char('y'))),
        "first line\na wrapped line that goes on\nlast"
    );

    // A block: the same columns of each row.
    copying.key(ctrl('v'));
    copying.key(key(KeyCode::Char('0')));
    assert_eq!(copying.selected(1), Some(0..7));
    assert_eq!(
        copied(&mut copying, key(KeyCode::Enter)),
        "first l\na wrapp\ngoes on\nlast"
    );
    // The same kind again ends it; Escape ends it before copy mode.
    copying.key(ctrl('v'));
    assert!(copying.selecting.is_none());
    copying.key(key(KeyCode::Char('v')));
    assert_eq!(copying.key(key(KeyCode::Esc)), Step::Moved);
    assert!(copying.selecting.is_none());
    assert_eq!(copying.key(key(KeyCode::Esc)), Step::Leave);
}

#[test]
fn a_wide_character_is_selected_once_and_a_cut_one_is_a_blank() {
    let mut screen = written(&[("", false), ("", false)]);
    let wide = |c: &str| Run {
        cell: Cell {
            grapheme: c.to_owned(),
            width: CellWidth::Wide,
            style: StyleId(0),
        },
        count: 1,
    };
    for line in &mut screen.lines {
        line.runs = vec![wide("漢"), wide("字"), row("ab").runs[0].clone()];
    }
    let mut copying = Copying::new(TermId(1), 1, screen);
    // On the second column of a wide character: all of it.
    copying.key(key(KeyCode::Char('l')));
    copying.key(key(KeyCode::Char('v')));
    copying.key(key(KeyCode::Char('l')));
    copying.key(key(KeyCode::Char('l')));
    assert_eq!(copied(&mut copying, key(KeyCode::Char('y'))), "漢字");
    copying.key(key(KeyCode::Char('v')));
    // A block from the middle of one to the middle of the next: blanks.
    copying.key(ctrl('v'));
    copying.key(key(KeyCode::Char('j')));
    assert_eq!(copying.cursor, (1, 3));
    assert_eq!(copied(&mut copying, key(KeyCode::Char('y'))), "\n");
}

#[test]
fn rows_selected_and_not_yet_read_are_asked_for_first() {
    let mut copying = Copying::new(TermId(1), 1, screen(2, 0, 1_000, 10, 0));
    let (generation, from, count) = copying.wants().unwrap();
    copying.took(Ok(page(generation, from, count)));
    copying.key(key(KeyCode::Char('v')));
    copying.key(key(KeyCode::Char('g')));
    copying.key(key(KeyCode::Char('0')));
    // The view is at the oldest row, and so is the selection's start.
    let (_, from, _) = copying.wants().unwrap();
    assert_eq!(from, RowId(0));
    assert_eq!(
        copying.key(key(KeyCode::Char('y'))),
        Step::Said("Part of the selection is still being read: y again in a moment.")
    );
    copying.took(Ok(page(2, RowId(0), 200)));
    serve(&mut copying, 0);
    let missing: Vec<u64> = (0..1_000).filter(|id| copying.row(*id).is_none()).collect();
    assert_eq!(missing, Vec::<u64>::new());
    let text = copied(&mut copying, key(KeyCode::Char('y')));
    assert!(text.starts_with("history 0\nhistory 1\n"));
    assert!(text.ends_with("history 999\nscreen 1000\nscreen 1001\nscreen 1002\nscreen 1003\nscreen 1004\nscreen 1005\nscreen 1006\nscreen 1007\nscreen 1008\nscr"));
}

fn typed(copying: &mut Copying, text: &str) {
    for c in text.chars() {
        copying.key(key(KeyCode::Char(c)));
    }
    copying.key(key(KeyCode::Enter));
}

/// History rows `0..top` read `history N`, searched as the engine's
/// thread would.
fn serve_find(copying: &mut Copying, top: u64) -> usize {
    let history: Vec<Row> = (0..top).map(|i| row(&format!("history {i}"))).collect();
    let mut slices = 0;
    while let Some(find) = copying.finding() {
        assert!(find.rows.end <= top && find.read.start <= find.rows.start);
        slices += 1;
        let found = desktop_tui::finding::find(
            |id| history.get(usize::try_from(id).ok()?),
            find.rows.clone(),
            &find.query,
            find.backward,
            find.bound,
        );
        copying.found(find.ticket, Ok(found));
    }
    slices
}

#[test]
fn finding_is_literal_smart_cased_and_runs_over_wraps() {
    use desktop_tui::finding::{Query, find};
    let rows = [row("Cargo build wrap"), row("ped CARGO end")];
    let mut wrapped = rows.clone();
    wrapped[0].wrapped = true;
    let at = |rows: &[Row], q: &str| {
        find(
            |id| rows.get(usize::try_from(id).ok()?),
            0..2,
            &Query::new(q).unwrap(),
            false,
            None,
        )
    };
    // Lower case ignores case; a capital is matched as typed.
    assert_eq!(at(&rows, "cargo"), Some(((0, 0), (0, 5))));
    assert_eq!(at(&rows, "CARGO"), Some(((1, 4), (1, 9))));
    assert_eq!(at(&rows, "Cargo"), Some(((0, 0), (0, 5))));
    // Literal: a dot is a dot.
    assert_eq!(at(&rows, "c.rgo"), None);
    // Over a soft wrap, not over a line's end.
    assert_eq!(at(&wrapped, "wrapped"), Some(((0, 12), (1, 3))));
    assert_eq!(at(&rows, "wrapped"), None);
    assert_eq!(Query::new(""), None);
}

#[test]
fn a_search_goes_through_history_a_slice_at_a_time_and_round() {
    let mut copying = Copying::new(TermId(1), 1, screen(4, 0, 1_200, 10, 0));
    // Upward: the screen first, then history slices from the engine.
    copying.key(key(KeyCode::Char('?')));
    assert!(copying.typing.is_some());
    typed(&mut copying, "history 3");
    assert!(copying.searching());
    // 1199 down to 700, then 699 to 200: "history 399" is the first.
    assert_eq!(serve_find(&mut copying, 1_200), 2);
    assert_eq!(copying.cursor, (399, 0));
    assert_eq!(copying.hit, Some(((399, 0), (399, 9))));
    // The view brought round it, its rows read to show the match.
    assert!(copying.top <= 399 && 399 < copying.top + 10);
    serve(&mut copying, 0);
    assert!(
        copying
            .matched(399)
            .iter()
            .any(|(cols, current)| *cols == (0..9) && *current)
    );
    // n again the same way, N the other.
    copying.key(key(KeyCode::Char('n')));
    serve_find(&mut copying, 1_200);
    assert_eq!(copying.cursor, (398, 0));
    copying.key(key(KeyCode::Char('N')));
    serve_find(&mut copying, 1_200);
    assert_eq!(copying.cursor, (399, 0));

    // Downward from near the end: round from the oldest, and said.
    copying.key(key(KeyCode::Char('G')));
    copying.key(key(KeyCode::Char('/')));
    typed(&mut copying, "history 5");
    serve_find(&mut copying, 1_200);
    assert_eq!(copying.cursor, (5, 0));
    assert_eq!(
        copying.told.as_deref(),
        Some("Found round from the oldest line.")
    );

    // Nothing typed finds the last again; what is nowhere is said.
    copying.key(key(KeyCode::Char('/')));
    typed(&mut copying, "");
    serve_find(&mut copying, 1_200);
    assert_eq!(copying.cursor, (50, 0));
    copying.key(key(KeyCode::Char('/')));
    typed(&mut copying, "nowhere");
    serve_find(&mut copying, 1_200);
    assert_eq!(copying.told.as_deref(), Some("Not found: nowhere"));
    assert_eq!(copying.hit, None);
}

#[test]
fn the_next_key_cancels_a_search_and_typing_is_edited() {
    let mut copying = Copying::new(TermId(1), 1, screen(4, 0, 1_200, 10, 0));
    copying.key(key(KeyCode::Char('?')));
    for c in "histx".chars() {
        copying.key(key(KeyCode::Char(c)));
    }
    copying.key(key(KeyCode::Backspace));
    copying.key(key(KeyCode::Char('o')));
    assert_eq!(copying.typing, Some((true, "histo".to_owned())));
    copying.key(key(KeyCode::Esc));
    assert_eq!(copying.typing, None);
    // Escape leaving the typing did not leave copy mode.
    assert_eq!(copying.key(key(KeyCode::Char('?'))), Step::Moved);
    typed(&mut copying, "history 1");
    let find = copying.finding().unwrap();
    // Asked once.
    assert_eq!(copying.finding(), None);
    copying.key(key(KeyCode::Char('k')));
    assert!(!copying.searching());
    assert_eq!(copying.told.as_deref(), Some("Search cancelled."));
    // Its answer, late, changes nothing.
    let cursor = copying.cursor;
    copying.found(find.ticket, Ok(Some(((1, 0), (1, 9)))));
    assert_eq!(copying.cursor, cursor);
}

#[test]
fn history_dropped_during_a_search_is_skipped() {
    let mut copying = Copying::new(TermId(1), 1, screen(4, 0, 1_200, 10, 0));
    copying.key(key(KeyCode::Char('?')));
    typed(&mut copying, "history 1");
    // The first slice finds "history 1199".
    let find = copying.finding().unwrap();
    copying.found(
        find.ticket,
        Err(RowsRefused::Outside(History {
            generation: 4,
            first: RowId(900),
            top: RowId(1_300),
            image_rev: 0,
        })),
    );
    // Searched again over what is kept, from 900.
    let find = copying.finding().unwrap();
    assert_eq!(find.rows, 900..1_200);
    assert_eq!(find.read.start, 900);
}

#[test]
fn only_plain_web_links_are_opened() {
    use desktop_tui::opener::checked;
    assert_eq!(
        checked("https://example.com/a?b=c"),
        Ok("https://example.com/a?b=c")
    );
    assert_eq!(checked("HTTP://example.com"), Ok("HTTP://example.com"));
    assert!(checked("file:///etc/passwd").is_err());
    assert!(checked("javascript:alert(1)").is_err());
    assert!(checked("https://example.com/a b").is_err());
    assert!(checked("https://example.com/\u{1b}]8;;").is_err());
    assert!(checked(&format!("https://{}", "a".repeat(3_000))).is_err());
}

#[test]
fn the_link_under_the_cursor_is_opened_or_copied() {
    // An address wrapped over two rows, and one a program marked.
    let mut screen = written(&[
        ("see https://example.", true),
        ("com/x now", false),
        ("docs here", false),
    ]);
    screen.lines[2].links = vec![core_schema::term::Link {
        from: 0,
        to: 4,
        uri: "https://docs.example/".to_owned(),
    }];
    let mut copying = Copying::new(TermId(1), 1, screen);
    assert_eq!(
        copying.key(key(KeyCode::Char('o'))),
        Step::Said("No link under the cursor.")
    );
    copying.key(key(KeyCode::Char('j')));
    copying.key(key(KeyCode::Char('l')));
    assert_eq!(
        copying.key(key(KeyCode::Char('o'))),
        Step::Open("https://example.com/x".to_owned())
    );
    copying.key(key(KeyCode::Char('j')));
    assert_eq!(
        copying.key(key(KeyCode::Char('Y'))),
        Step::Copy {
            text: "https://docs.example/".to_owned(),
            leave: false
        }
    );

    // A marked link that is no web address is copied, never opened.
    let mut screen = written(&[("run it", false)]);
    screen.lines[0].links = vec![core_schema::term::Link {
        from: 0,
        to: 3,
        uri: "file:///tmp/x".to_owned(),
    }];
    let mut copying = Copying::new(TermId(1), 1, screen);
    assert_eq!(
        copying.key(key(KeyCode::Char('o'))),
        Step::Said("Only http and https links are opened: Y copies it.")
    );
}

#[test]
fn the_editor_is_visual_then_editor_split_without_a_shell() {
    use desktop_tui::editor::{from, split};
    let env = |visual: Option<&str>, editor: Option<&str>| {
        let (visual, editor) = (visual.map(str::to_owned), editor.map(str::to_owned));
        move |name: &str| match name {
            "VISUAL" => visual.clone(),
            "EDITOR" => editor.clone(),
            _ => None,
        }
    };
    assert_eq!(
        from(env(Some("code -w"), Some("vi"))),
        Some(vec!["code".into(), "-w".into()])
    );
    assert_eq!(from(env(Some("  "), Some("vi"))), Some(vec!["vi".into()]));
    assert_eq!(from(env(None, None)), None);
    // Quoted words stay whole; nothing is expanded.
    assert_eq!(
        split(r#""/opt/My Editor/bin/ed" --wait $HOME"#),
        Some(vec![
            "/opt/My Editor/bin/ed".into(),
            "--wait".into(),
            "$HOME".into()
        ])
    );
    assert_eq!(split(r#"ed "open"#), None);
    #[cfg(unix)]
    {
        assert_eq!(
            split(r"ed it\ here 'a b'"),
            Some(vec!["ed".into(), "it here".into(), "a b".into()])
        );
        assert_eq!(
            split(r#"ed "a\"b""#),
            Some(vec!["ed".into(), "a\"b".into()])
        );
    }
    #[cfg(windows)]
    assert_eq!(
        split(r"C:\Tools\ed.exe 'x'"),
        Some(vec![r"C:\Tools\ed.exe".into(), "'x'".into()])
    );
}

#[test]
fn a_selection_or_everything_is_saved_and_opened_in_the_editor() {
    use desktop_tui::copying::Exporting;
    let mut copying = Copying::new(TermId(1), 1, screen(6, 0, 500, 10, 0));
    // Everything: the engine reads its history, then the frozen screen.
    let Exporting::Read(export) = copying.export() else {
        panic!("everything is read on the engine's thread");
    };
    assert_eq!((export.generation, export.history), (6, 0..500));
    assert_eq!(export.screen.len(), 10);
    // A selection: its text, at once.
    copying.key(key(KeyCode::Char('V')));
    assert_eq!(copying.export(), Exporting::Text("screen 509".to_owned()));
    // History renumbered: only what is held.
    let mut copying = Copying::new(TermId(1), 1, screen(6, 0, 500, 2, TermModes::ALT_SCREEN));
    assert_eq!(copying.key(key(KeyCode::Char('E'))), Step::Export);
    assert_eq!(
        copying.export(),
        Exporting::Text("screen 500\nscreen 501".to_owned())
    );
}

#[test]
fn what_is_saved_opens_in_the_editor_beside_or_its_path_is_said() {
    let mut desk = Desk::default();
    desk.key(ctrl('b'));
    desk.key(key(KeyCode::Char('t')));
    desk.terms_news(News::Started(term_info()));
    let (attach, _) = desk.watched()[&TermId(1)];
    assert!(desk.screen(TermId(1), attach, screen(5, 0, 300, 10, 0)));
    // Prefix E: everything, read on the engine's thread.
    desk.key(ctrl('b'));
    let asked = desk.key(key(KeyCode::Char('E')));
    let [
        Effect::TermExport {
            job,
            term: TermId(1),
            ..
        },
    ] = asked[..]
    else {
        panic!("{asked:?}");
    };
    // Saved by the engine's thread: where it went is said.
    assert_eq!(
        desk.term_exported(job, Ok(("/data/desktop/saved/0.txt".to_owned(), true))),
        []
    );
    assert!(
        desk.note
            .as_deref()
            .unwrap()
            .contains("/data/desktop/saved/0.txt")
    );
    assert!(
        desk.troubles
            .iter()
            .any(|t| t.text.contains("older lines went"))
    );
    // No editor: the path is said.
    let job = export(&mut desk);
    assert_eq!(
        desk.term_exported(job, Ok(("/data/desktop/saved/1.txt".to_owned(), false))),
        []
    );
    assert_eq!(
        desk.note.as_deref(),
        Some("Saved to /data/desktop/saved/1.txt; set $VISUAL or $EDITOR to open it here.")
    );
    // An editor: it opens the file in a new terminal beside.
    desk.editor = Some(vec!["vi".to_owned()]);
    let panes = desk.panes.visible().len();
    let job = export(&mut desk);
    assert_eq!(
        desk.term_exported(job, Ok(("/data/desktop/saved/2.txt".to_owned(), false))),
        [Effect::RunShell {
            // The terminal's own folder.
            cwd: Some("/".to_owned()),
            argv: vec!["vi".to_owned(), "/data/desktop/saved/2.txt".to_owned()]
        }]
    );
    assert_eq!(desk.panes.visible().len(), panes + 1);
    // Not saved: a trouble.
    let (_, pane) = desk.panes.find(Leaf::Terminal(TermId(1))).unwrap();
    desk.panes.focus(pane);
    let job = export(&mut desk);
    assert_eq!(desk.exported(job, Err("disk full".to_owned())), []);
}

/// Prefix E on the focused terminal: the job asked.
fn export(desk: &mut Desk) -> u64 {
    desk.key(ctrl('b'));
    let asked = desk.key(key(KeyCode::Char('E')));
    match asked[..] {
        [Effect::TermExport { job, .. }] => job,
        _ => panic!("{asked:?}"),
    }
}

/// Exports from two terminals at once each open beside their own; one
/// whose pane went, or whose terminal was attached again, is only said.
#[test]
fn each_export_opens_beside_where_it_came_from() {
    let mut desk = Desk::default();
    desk.editor = Some(vec!["vi".to_owned()]);
    for n in 1..=2 {
        if n == 2 {
            desk.key(ctrl('b'));
            desk.key(key(KeyCode::Char('|')));
        }
        desk.key(ctrl('b'));
        desk.key(key(KeyCode::Char('t')));
        let mut info = term_info();
        info.id = TermId(n);
        info.created_ms += u64::from(n);
        desk.terms_news(News::Started(info));
        let (attach, _) = desk.watched()[&TermId(n)];
        let mut shown = screen(5, 0, 300, 10, 0);
        shown.term_id = TermId(n);
        assert!(desk.screen(TermId(n), attach, shown));
    }
    let focus = |desk: &mut Desk, n: u32| {
        let (_, pane) = desk.panes.find(Leaf::Terminal(TermId(n))).unwrap();
        desk.panes.focus(pane);
        desk.focus = Focus::Shell;
    };
    focus(&mut desk, 1);
    let first = export(&mut desk);
    focus(&mut desk, 2);
    let second = export(&mut desk);
    // The first done while the second has the focus: beside the first.
    focus(&mut desk, 2);
    assert_eq!(
        desk.term_exported(first, Ok(("/saved/1.txt".to_owned(), false)))
            .len(),
        1
    );
    // The editor's pane took half of the first's, on the left.
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    let rects = desktop_tui::view::arrange(&desk.panes, area).rects;
    let at = |pane| rects.iter().find(|(p, _)| *p == pane).unwrap().1;
    let (_, one) = desk.panes.find(Leaf::Terminal(TermId(1))).unwrap();
    let (_, two) = desk.panes.find(Leaf::Terminal(TermId(2))).unwrap();
    let editor = at(desk.panes.focused());
    assert!(editor.x < at(two).x, "{editor:?} beside {:?}", at(one));
    assert_eq!(at(two).width, 60, "the second's pane kept its half");
    // The second's terminal attached again since: only said.
    let (attach, _) = desk.watched()[&TermId(2)];
    desk.terms_news(News::Ended {
        term: TermId(2),
        attach,
        end: desktop_tui::shells::Ended::Lost("gone".to_owned()),
    });
    desk.tick(core_schema::ids::UnixMillis(u64::MAX));
    assert_eq!(
        desk.term_exported(second, Ok(("/saved/2.txt".to_owned(), false))),
        []
    );
    assert_eq!(desk.note.as_deref(), Some("Saved to /saved/2.txt."));
}

/// An export whose terminal is hidden when it is done (another pane
/// zoomed, a sheet up) is only said: the desk stays as it is.
#[test]
fn an_export_from_a_hidden_terminal_leaves_the_desk_as_it_is() {
    let mut desk = Desk::default();
    desk.editor = Some(vec!["vi".to_owned()]);
    for n in 1..=2 {
        if n == 2 {
            desk.key(ctrl('b'));
            desk.key(key(KeyCode::Char('|')));
        }
        desk.key(ctrl('b'));
        desk.key(key(KeyCode::Char('t')));
        let mut info = term_info();
        info.id = TermId(n);
        info.created_ms += u64::from(n);
        desk.terms_news(News::Started(info));
        let (attach, _) = desk.watched()[&TermId(n)];
        let mut shown = screen(5, 0, 300, 10, 0);
        shown.term_id = TermId(n);
        assert!(desk.screen(TermId(n), attach, shown));
    }
    let (_, one) = desk.panes.find(Leaf::Terminal(TermId(1))).unwrap();
    let (_, two) = desk.panes.find(Leaf::Terminal(TermId(2))).unwrap();
    desk.panes.focus(one);
    desk.focus = Focus::Shell;
    let job = export(&mut desk);
    // The second zoomed meanwhile.
    desk.panes.focus(two);
    desk.panes.zoom();
    desk.laid_out(
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        &desktop_tui::model::Painted::default(),
        None,
        &std::collections::BTreeMap::new(),
        Some(ratatui::layout::Rect::new(0, 0, 120, 40)),
    );
    let before = desk.panes.clone();
    assert_eq!(
        desk.term_exported(job, Ok(("/saved/1.txt".to_owned(), false))),
        []
    );
    assert_eq!(desk.panes, before, "focus and layout kept");
    assert_eq!(desk.note.as_deref(), Some("Saved to /saved/1.txt."));
}

/// A saved file's note shows its path cut in the middle when the footer is
/// narrow, and the path is copied whole on asking, never a trouble.
#[test]
fn a_saved_path_shows_cut_in_its_middle_and_copies_whole() {
    use desktop_tui::commands::Command;
    use ratatui::{Terminal, backend::TestBackend};
    let mut desk = Desk::default();
    assert!(desk.run(Command::CopySavedPath).is_empty(), "nothing saved");
    let path = "/home/someone/.local/share/collie/desktop/saved/1734567890123.txt";
    let troubles = desk.troubles.len();
    desk.exported(0, Ok(path.to_owned()));
    let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
    terminal
        .draw(|f| desktop_tui::view::draw(f, &desk, &mut desktop_tui::view::Painter::default()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let footer: String = (0..50)
        .map(|x| buffer[(x, 11)].symbol().to_owned())
        .collect();
    assert!(footer.starts_with("Saved to /home"), "{footer}");
    assert!(footer.contains("1734567890123.txt"), "{footer}");
    assert!(footer.contains('…'), "{footer}");
    assert_eq!(
        desk.run(Command::CopySavedPath),
        [Effect::Copy(path.to_owned())]
    );
    assert_eq!(desk.troubles.len(), troubles, "a save is no trouble");
}

/// An export done while its terminal shows in copy mode opens beside it:
/// the pane is painted, if not its program's screen. Under a sheet, it is
/// only said.
#[test]
fn an_export_opens_beside_a_terminal_in_copy_mode_not_under_a_sheet() {
    use ratatui::{Terminal, backend::TestBackend};
    for sheet in [false, true] {
        let mut desk = Desk::default();
        desk.editor = Some(vec!["vi".to_owned()]);
        desk.key(ctrl('b'));
        desk.key(key(KeyCode::Char('t')));
        let info = term_info();
        desk.terms_news(News::Started(info.clone()));
        let (attach, _) = desk.watched()[&info.id];
        let mut shown = screen(5, 0, 300, 10, 0);
        shown.term_id = info.id;
        assert!(desk.screen(info.id, attach, shown));
        desk.focus = Focus::Shell;
        let job = export(&mut desk);
        desk.key(ctrl('b'));
        desk.key(key(KeyCode::Char('[')));
        assert!(desk.copying.is_some(), "in copy mode");
        if sheet {
            desk.key(ctrl('b'));
            desk.key(key(KeyCode::Char('e')));
        }
        let mut painter = desktop_tui::view::Painter::default();
        Terminal::new(TestBackend::new(120, 40))
            .unwrap()
            .draw(|f| desktop_tui::view::draw(f, &desk, &mut painter))
            .unwrap();
        desk.laid_out(
            &painter.readings,
            &painter.decisions,
            &painter.painted,
            painter.offered.clone(),
            &painter.patches,
            painter.panes_area,
        );
        let opened = desk.term_exported(job, Ok(("/saved/1.txt".to_owned(), false)));
        assert_eq!(
            opened.len(),
            usize::from(!sheet),
            "sheet: {sheet}: {opened:?}"
        );
    }
}
