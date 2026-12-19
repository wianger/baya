//! The mouse on the desk: each event goes to the first that takes it.

use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellPx, CellWidth, Color, Cursor, CursorShape, History, Row, RowId, Run, Style,
    StyleEntry, TermModes, TermSnapshot, Underline,
};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::panes::Leaf;
use desktop_tui::pointer::Reporting;
use desktop_tui::shells::News;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn prefixed(desk: &mut Desk, c: char) -> Vec<Effect> {
    desk.key(ctrl('b'));
    desk.key(key(KeyCode::Char(c)))
}

fn at(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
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

/// A screen 38 by 22 (a pane 40 by 24 inside its border), with `modes`,
/// its history 100 rows.
fn screen(modes: u32) -> TermSnapshot {
    TermSnapshot {
        term_id: TermId(1),
        frame_no: 1,
        cols: 38,
        rows: 22,
        cursor: Cursor {
            col: 0,
            row: 0,
            visible: true,
            blinking: false,
            shape: CursorShape::Block,
        },
        modes: TermModes {
            bits: modes,
            kitty_keyboard: 0,
        },
        history: History {
            generation: 1,
            first: RowId(0),
            top: RowId(100),
            image_rev: 0,
        },
        styles: vec![StyleEntry {
            id: StyleId(0),
            style: Style {
                fg: Color::Default,
                bg: Color::Default,
                underline_color: Color::Default,
                underline: Underline::None,
                attrs: 0,
            },
        }],
        lines: (0..22).map(|i| row(&format!("line {i}"))).collect(),
        cell_px: CellPx {
            width: 10,
            height: 20,
        },
        images: Vec::new(),
    }
}

fn info(id: u32) -> core_ports::TermInfo {
    core_ports::TermInfo {
        id: TermId(id),
        created_ms: 1_700_000_000_000 + u64::from(id),
        name: None,
        argv: Vec::new(),
        cwd: "/".to_owned(),
        title: String::new(),
        labels: std::collections::BTreeMap::new(),
        cols: 38,
        rows: 22,
        status: None,
        state: core_ports::TermState::Live,
        pid: None,
        foreground: None,
    }
}

/// A terminal on the left, 40 by 24 at 0,0, showing a screen with
/// `modes`; an empty pane on the right, focused.
fn desk(modes: u32) -> Desk {
    let mut desk = Desk::default();
    prefixed(&mut desk, 't');
    desk.terms_news(News::Started(info(1)));
    let (attach, _) = desk.watched()[&TermId(1)];
    assert!(desk.screen(TermId(1), attach, screen(modes)));
    prefixed(&mut desk, '|');
    desk.panes_area = Some(Rect::new(0, 0, 80, 24));
    assert_eq!(desk.panes.leaf(), Leaf::Empty);
    desk
}

const TRACKING: u32 = TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR;

#[test]
fn a_click_that_focuses_goes_nowhere_else() {
    let mut desk = desk(TRACKING);
    let press = at(MouseEventKind::Down(MouseButton::Left), 10, 5);
    assert_eq!(desk.mouse(press), []);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(1)));
    assert_eq!(desk.focus, Focus::Shell);
    // Its release went with it.
    assert_eq!(
        desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 5)),
        []
    );
    // Focused, a click is the program's, at its own cell.
    assert_eq!(
        desk.mouse(press),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[<0;10;5M".to_vec()
        }]
    );
    // Captured until its release, even off the pane: at its nearest cell.
    assert_eq!(
        desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 70, 30)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[<0;38;22m".to_vec()
        }]
    );
    // Shift keeps the mouse for the desk.
    let mut shifted = press;
    shifted.modifiers = KeyModifiers::SHIFT;
    assert_eq!(desk.mouse(shifted), []);
    // On the border, nothing.
    assert_eq!(
        desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 0, 5)),
        []
    );
}

#[test]
fn a_divider_dragged_moves_with_the_pointer() {
    let mut desk = desk(0);
    let rects = |desk: &Desk| desk.panes.tab().tree.rects(Rect::new(0, 0, 80, 24));
    assert_eq!(rects(&desk)[0].1.width, 40);
    // Either border cell takes the divider.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 39, 10));
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 50, 10));
    assert_eq!(rects(&desk)[0].1.width, 50);
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 50, 10));
    // Never past each side's least.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 50, 3));
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 79, 3));
    assert_eq!(rects(&desk)[0].1.width, 72);
    // The focus stays where it was.
    assert_eq!(desk.panes.leaf(), Leaf::Empty);
}

#[test]
fn the_wheel_reads_history_and_back_down_leaves_it() {
    let mut desk = desk(0);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 5));
    let asked = desk.mouse(at(MouseEventKind::ScrollUp, 10, 5));
    assert_eq!(desk.focus, Focus::Copy);
    assert!(matches!(&asked[..], [Effect::TermRows { .. }]));
    let copying = desk.copying.as_ref().unwrap();
    assert_eq!(copying.top, 97);
    assert!(copying.by_wheel);
    desk.mouse(at(MouseEventKind::ScrollDown, 10, 5));
    assert_eq!(desk.copying.as_ref().unwrap().top, 100);
    // At the end, down again: back to the program.
    desk.mouse(at(MouseEventKind::ScrollDown, 10, 5));
    assert!(desk.copying.is_none());
    assert_eq!(desk.focus, Focus::Shell);
    // Copy mode opened by keys stays until q.
    prefixed(&mut desk, '[');
    desk.mouse(at(MouseEventKind::ScrollDown, 10, 5));
    assert_eq!(desk.focus, Focus::Copy);
}

#[test]
fn a_full_screen_program_hears_the_wheel_as_it_asked() {
    let mut desk = desk(TermModes::ALT_SCREEN | TermModes::ALT_SCROLL);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 5));
    assert_eq!(
        desk.mouse(at(MouseEventKind::ScrollUp, 10, 5)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[A".to_vec()
        }]
    );
    assert!(desk.copying.is_none());
    // Without 1007, nothing: it has no history here.
    let mut desk = self::desk(TermModes::ALT_SCREEN);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    assert_eq!(desk.mouse(at(MouseEventKind::ScrollUp, 10, 5)), []);
}

#[test]
fn the_outer_terminal_reports_what_the_desk_needs() {
    let mut desk = desk(TermModes::MOUSE_ANY | TermModes::MOUSE_SGR);
    assert_eq!(desk.reporting(), Reporting::Drags);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    // Its release lost: the next move ends the press.
    // Its program wants every move.
    assert_eq!(desk.reporting(), Reporting::Moves);
    assert_eq!(
        desk.mouse(at(MouseEventKind::Moved, 12, 6)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[<35;12;6M".to_vec()
        }]
    );
    // Off: the outer terminal selects; said in the footer, kept.
    prefixed(&mut desk, 'm');
    assert_eq!(desk.reporting(), Reporting::Off);
    assert_eq!(
        desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5)),
        []
    );
    assert!(!desk.kept().layout.unwrap().mouse);
    assert_eq!(
        Reporting::Off.change(Reporting::Drags),
        "\x1b[?1000h\x1b[?1002h\x1b[?1006h"
    );
    assert_eq!(Reporting::Moves.change(Reporting::Drags), "\x1b[?1003l");
}

#[test]
fn a_tab_is_chosen_from_the_bar_and_lists_scroll_by_the_wheel() {
    let mut desk = desk(0);
    prefixed(&mut desk, 'c');
    assert_eq!(desk.panes.active, 1);
    // The bar's first label, " 1 terminal ", from column 0.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 2, 0));
    assert_eq!(desk.panes.active, 0);
    // A sheet takes the wheel as its arrows.
    prefixed(&mut desk, '?');
    assert_eq!(desk.focus, Focus::Commands);
    let before = desk.commands.as_ref().map(|c| c.cursor);
    desk.mouse(at(MouseEventKind::ScrollDown, 10, 10));
    assert_ne!(desk.commands.as_ref().map(|c| c.cursor), before);
}

#[test]
fn a_drag_selects_and_the_selection_stays() {
    let mut desk = desk(0);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 5));
    // A click alone selects nothing, and leaves the program be.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 5, 3));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 5, 3));
    assert!(desk.copying.is_none());
    // Dragged: copy mode, from the cell pressed to the pointer.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 5, 3));
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 7, 4));
    assert_eq!(desk.focus, Focus::Copy);
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 10, 4));
    assert_eq!(
        desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 4)),
        []
    );
    let copying = desk.copying.as_ref().unwrap();
    assert_eq!(copying.selecting.map(|(_, at)| at), Some((102, 4)));
    assert_eq!(copying.cursor, (103, 9));
    // It stays: y copies it.
    assert_eq!(
        desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy(" 2\nline 3".to_owned())]
    );
    // A click in copy mode moves its cursor and ends the selection.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 3, 8));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 3, 8));
    let copying = desk.copying.as_ref().unwrap();
    assert_eq!((copying.selecting, copying.cursor), (None, (107, 2)));
}

#[test]
fn copy_on_select_copies_as_it_is_let_go_and_shift_selects_over_a_program() {
    let mut desk = desk(TRACKING);
    desk.copy_on_select = true;
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    desk.mouse(at(MouseEventKind::Up(MouseButton::Left), 10, 5));
    let shift = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::SHIFT,
    };
    assert_eq!(
        desk.mouse(shift(MouseEventKind::Down(MouseButton::Left), 1, 1)),
        []
    );
    desk.mouse(shift(MouseEventKind::Drag(MouseButton::Left), 4, 1));
    assert_eq!(
        desk.mouse(shift(MouseEventKind::Up(MouseButton::Left), 4, 1)),
        [Effect::Copy("line".to_owned())]
    );
    // Dragged past the pane's top, the view moves up a row a step.
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 1, 1));
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 1, 0));
    desk.mouse(at(MouseEventKind::Drag(MouseButton::Left), 1, 0));
    assert_eq!(desk.copying.as_ref().unwrap().top, 98);
}

fn focus_in(term: u32) -> Effect {
    Effect::ShellInput {
        term: TermId(term),
        bytes: b"\x1b[I".to_vec(),
    }
}

fn focus_out(term: u32) -> Effect {
    Effect::ShellInput {
        term: TermId(term),
        bytes: b"\x1b[O".to_vec(),
    }
}

#[test]
fn a_program_that_asked_hears_the_focus_come_and_go() {
    let mut desk = desk(TermModes::FOCUS_EVENTS);
    // The empty pane has the keys: nothing to tell.
    assert_eq!(desk.focus_reports(), []);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    assert_eq!(desk.focus_reports(), [focus_in(1)]);
    // Once only.
    assert_eq!(desk.focus_reports(), []);
    // The window loses the focus, and gets it back.
    desk.window_focused = false;
    assert_eq!(desk.focus_reports(), [focus_out(1)]);
    desk.window_focused = true;
    assert_eq!(desk.focus_reports(), [focus_in(1)]);
    // Copy mode and the sheets take it from the program.
    prefixed(&mut desk, '[');
    assert_eq!(desk.focus_reports(), [focus_out(1)]);
    desk.key(key(KeyCode::Char('q')));
    assert_eq!(desk.focus_reports(), [focus_in(1)]);
    prefixed(&mut desk, '?');
    assert_eq!(desk.focus_reports(), [focus_out(1)]);
    desk.key(key(KeyCode::Esc));
    assert_eq!(desk.focus_reports(), [focus_in(1)]);
    // Another pane focused.
    prefixed(&mut desk, 'l');
    assert_eq!(desk.focus_reports(), [focus_out(1)]);
}

#[test]
fn a_program_that_did_not_ask_hears_nothing_of_the_focus() {
    let mut desk = desk(0);
    desk.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 5));
    assert_eq!(desk.focus_reports(), []);
    desk.window_focused = false;
    assert_eq!(desk.focus_reports(), []);
}

fn kitty(flags: u8) -> Desk {
    let mut desk = Desk::default();
    // The outer terminal reports releases and repeats.
    desk.releases = true;
    prefixed(&mut desk, 't');
    desk.terms_news(News::Started(info(1)));
    let (attach, _) = desk.watched()[&TermId(1)];
    let mut shown = screen(0);
    shown.modes.kitty_keyboard = flags;
    assert!(desk.screen(TermId(1), attach, shown));
    desk
}

fn as_kind(code: KeyCode, mods: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
    KeyEvent::new_with_kind(code, mods, kind)
}

fn released(bytes: &[u8]) -> Vec<Effect> {
    vec![Effect::ShellRelease {
        term: TermId(1),
        attach: 1,
        bytes: bytes.to_vec(),
    }]
}

fn sent(bytes: &[u8]) -> Vec<Effect> {
    vec![Effect::ShellInput {
        term: TermId(1),
        bytes: bytes.to_vec(),
    }]
}

#[test]
fn a_release_goes_where_its_press_went_and_only_if_asked() {
    let none = KeyModifiers::NONE;
    let mut desk = kitty(1 | 2);
    let a = |kind| as_kind(KeyCode::Char('a'), none, kind);
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    assert_eq!(desk.key(a(KeyEventKind::Repeat)), sent(b"a"));
    assert_eq!(
        desk.key(a(KeyEventKind::Release)),
        released(b"\x1b[97;1:3u")
    );
    // Once.
    assert_eq!(desk.key(a(KeyEventKind::Release)), []);
    // Shift let go first: the same key.
    desk.key(as_kind(
        KeyCode::Char('A'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    ));
    assert_eq!(
        desk.key(a(KeyEventKind::Release)),
        released(b"\x1b[97;1:3u")
    );
    // A repeat of an escape code says so.
    let up = |kind| as_kind(KeyCode::Up, none, kind);
    desk.key(up(KeyEventKind::Press));
    assert_eq!(desk.key(up(KeyEventKind::Repeat)), sent(b"\x1b[1;1:2A"));
    // The prefix's release is the desk's: the program heard no press.
    desk.key(ctrl('b'));
    assert_eq!(
        desk.key(as_kind(
            KeyCode::Char('b'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        )),
        []
    );
    desk.key(key(KeyCode::Esc));
    // A program that did not ask hears no release.
    let mut desk = kitty(1);
    desk.key(a(KeyEventKind::Press));
    assert_eq!(desk.key(a(KeyEventKind::Release)), []);
}

#[test]
fn a_program_that_loses_the_keys_hears_them_let_go_and_no_more() {
    let none = KeyModifiers::NONE;
    let mut desk = kitty(1 | 2);
    let a = |kind| as_kind(KeyCode::Char('a'), none, kind);
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    // The keys go to the sidebar: the program hears the key let go.
    desk.focus = Focus::Sidebar;
    desk.settle();
    assert_eq!(desk.take_outbox(), released(b"\x1b[97;1:3u"));
    // Back in the terminal: the repeat and release of that press go
    // nowhere; a fresh press is its own.
    desk.focus = Focus::Shell;
    desk.settle();
    assert_eq!(desk.key(a(KeyEventKind::Repeat)), []);
    assert_eq!(desk.key(a(KeyEventKind::Release)), []);
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    // A repeat of a key the program never heard pressed goes nowhere.
    let b = |kind| as_kind(KeyCode::Char('b'), none, kind);
    assert_eq!(desk.key(b(KeyEventKind::Repeat)), []);
}

/// The desk closing lets go of every key a program holds, told as the
/// release it would have heard, and of nothing it did not hold.
#[test]
fn a_key_held_as_the_desk_closes_is_let_go_there() {
    let none = KeyModifiers::NONE;
    let mut desk = kitty(1 | 2);
    let a = |kind| as_kind(KeyCode::Char('a'), none, kind);
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    desk.closing();
    assert_eq!(desk.take_outbox(), released(b"\x1b[97;1:3u"));
    // Once.
    desk.closing();
    assert_eq!(desk.take_outbox(), []);
    // A program that did not ask hears nothing.
    let mut desk = kitty(1);
    desk.key(a(KeyEventKind::Press));
    desk.closing();
    assert_eq!(desk.take_outbox(), []);
}

#[test]
fn a_release_is_not_said_to_another_attachment() {
    let none = KeyModifiers::NONE;
    let mut desk = kitty(1 | 2);
    let (first, _) = desk.watched()[&TermId(1)];
    desk.key(as_kind(KeyCode::Char('x'), none, KeyEventKind::Press));
    // Lost, and watched again: through another attachment, which never
    // heard the press.
    desk.terms_news(News::Ended {
        term: TermId(1),
        attach: first,
        end: desktop_tui::shells::Ended::Lost("gone".to_owned()),
    });
    desk.tick(core_schema::ids::UnixMillis(u64::MAX));
    let (again, _) = desk.watched()[&TermId(1)];
    assert_ne!(again, first);
    let mut shown = screen(0);
    shown.modes.kitty_keyboard = 3;
    assert!(desk.screen(TermId(1), again, shown));
    assert_eq!(
        desk.key(as_kind(KeyCode::Char('x'), none, KeyEventKind::Release)),
        []
    );
}

#[test]
fn send_key_gives_the_program_the_next_key_whatever_it_is() {
    let mut desk = kitty(0);
    prefixed(&mut desk, '?');
    for c in "send the next".chars() {
        desk.key(key(KeyCode::Char(c)));
    }
    desk.key(key(KeyCode::Enter));
    assert!(desk.sending);
    assert_eq!(desk.focus, Focus::Shell);
    // The prefix itself, as Ctrl+b.
    assert_eq!(desk.key(ctrl('b')), sent(b"\x02"));
    assert!(!desk.sending && !desk.prefixed);
}

#[test]
fn the_cursor_is_as_the_focused_program_asked_and_the_outer_terminals_otherwise() {
    use core_schema::term::CursorShape;
    use desktop_tui::terminal::cursor_style;
    let mut desk = Desk::default();
    prefixed(&mut desk, 't');
    desk.terms_news(News::Started(info(1)));
    let (attach, _) = desk.watched()[&TermId(1)];
    let mut shown = screen(0);
    shown.cursor.shape = CursorShape::Bar;
    shown.cursor.blinking = true;
    assert!(desk.screen(TermId(1), attach, shown));
    assert_eq!(desk.cursor_style(), Some((CursorShape::Bar, true)));
    assert_eq!(cursor_style(desk.cursor_style()), "\x1b[5 q");
    // Copy mode draws a cursor of its own; a sheet has the keys.
    prefixed(&mut desk, '[');
    assert_eq!(desk.cursor_style(), None);
    desk.key(key(KeyCode::Char('q')));
    prefixed(&mut desk, '?');
    assert_eq!(cursor_style(desk.cursor_style()), "\x1b[0 q");
    // A hollow block cannot be asked of the outer terminal: a block.
    assert_eq!(
        cursor_style(Some((CursorShape::BlockHollow, false))),
        "\x1b[2 q"
    );
}

#[test]
fn images_show_on_every_shown_screen_the_focused_first() {
    let mut desk = desk(0);
    // A second terminal, in the right pane, focused.
    prefixed(&mut desk, 't');
    desk.terms_news(News::Started(info(2)));
    let (attach, _) = desk.watched()[&TermId(2)];
    let mut second = screen(0);
    second.term_id = TermId(2);
    assert!(desk.screen(TermId(2), attach, second));
    let order = |desk: &Desk| {
        desk.image_screens(desk.panes_area)
            .iter()
            .map(|s| s.term)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&desk), [TermId(2), TermId(1)]);
    prefixed(&mut desk, 'h');
    assert_eq!(order(&desk), [TermId(1), TermId(2)]);
    // Hidden in another tab: none of theirs.
    prefixed(&mut desk, 'c');
    assert_eq!(order(&desk), []);
}

/// Draws `desk` as it is and tells it what was painted.
fn painted(desk: &mut Desk) {
    use desktop_tui::view::Painter;
    use ratatui::{Terminal, backend::TestBackend};
    let mut painter = Painter::default();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| desktop_tui::view::draw(f, desk, &mut painter))
        .unwrap();
    desk.laid_out(
        &painter.readings,
        &painter.decisions,
        &painter.painted,
        painter.offered.clone(),
        &painter.patches,
        painter.panes_area,
    );
}

/// Watched again, a terminal shows its earlier screen meanwhile, and
/// takes no keys or paste until a screen of the new attachment is drawn.
#[test]
fn an_earlier_screen_shown_takes_nothing_typed() {
    let mut desk = kitty(0);
    painted(&mut desk);
    assert_eq!(desk.key(key(KeyCode::Char('a'))), sent(b"a"));
    let (first, _) = desk.watched()[&TermId(1)];
    desk.terms_news(News::Ended {
        term: TermId(1),
        attach: first,
        end: desktop_tui::shells::Ended::Lost("gone".to_owned()),
    });
    desk.tick(core_schema::ids::UnixMillis(u64::MAX));
    let (again, _) = desk.watched()[&TermId(1)];
    assert_ne!(again, first);
    // The earlier screen painted under the new attachment.
    painted(&mut desk);
    assert_eq!(desk.paste("echo hi"), []);
    assert_eq!(desk.key(key(KeyCode::Char('a'))), []);
    // Its own screen arrived, but the frame showed the earlier one:
    // not yet. Painted: now it does.
    assert!(desk.screen(TermId(1), again, screen(0)));
    assert_eq!(desk.paste("echo hi"), []);
    assert_eq!(desk.key(key(KeyCode::Char('a'))), []);
    painted(&mut desk);
    assert_eq!(desk.key(key(KeyCode::Char('a'))), sent(b"a"));
}

/// A key held down repeats only into who took its press, and only while
/// it would take it again: a held prefix, a key the program heard, or one
/// taken by the desk under another focus, repeats into nothing.
#[test]
fn a_held_key_repeats_only_where_its_press_went() {
    let none = KeyModifiers::NONE;
    let mut desk = kitty(1 | 2);
    // The prefix held: its repeat neither ends it nor is sent.
    let b = |kind| as_kind(KeyCode::Char('b'), KeyModifiers::CONTROL, kind);
    assert_eq!(desk.key(b(KeyEventKind::Press)), []);
    assert_eq!(desk.key(b(KeyEventKind::Repeat)), []);
    assert!(desk.prefixed);
    // The command after it held: once.
    let pipe = |kind| as_kind(KeyCode::Char('|'), none, kind);
    desk.key(pipe(KeyEventKind::Press));
    assert!(!desk.prefixed);
    let leaf = desk.panes.leaf();
    desk.key(pipe(KeyEventKind::Repeat));
    assert_eq!(desk.panes.leaf(), leaf, "split once");
    // Back in the terminal, a key held there, and the keys moved to the
    // sidebar: its repeats are not the sidebar's.
    let (_, pane) = desk.panes.find(Leaf::Terminal(TermId(1))).unwrap();
    desk.panes.focus(pane);
    desk.focus = Focus::Shell;
    desk.settle();
    let j = |kind| as_kind(KeyCode::Char('j'), none, kind);
    assert_eq!(desk.key(j(KeyEventKind::Press)), sent(b"j"));
    desk.focus = Focus::Sidebar;
    desk.settle();
    desk.take_outbox();
    assert_eq!(desk.key(j(KeyEventKind::Repeat)), []);
    assert_eq!(desk.focus, Focus::Sidebar);
    // Pressed in the sidebar, then the focus moved: its repeat is no
    // one's.
    desk.key(j(KeyEventKind::Press));
    desk.focus = Focus::Shell;
    desk.settle();
    assert_eq!(desk.key(j(KeyEventKind::Repeat)), []);
}

/// Images are planned for the panes as the next frame lays them out: a
/// split too crowded to show a terminal has none, and enlarged, it has
/// them at once; in copy mode or under a sheet, none.
#[test]
fn images_follow_the_frame_about_to_be_drawn() {
    let mut desk = desk(0);
    let mut small = None;
    for width in (10..80).rev() {
        let area = Rect::new(0, 0, width, 24);
        if !desk.arranged_terms(Some(area)).contains(&TermId(1)) {
            small = Some(area);
            break;
        }
    }
    let small = small.expect("a width too crowded for the split");
    assert!(desk.image_screens(Some(small)).is_empty());
    let large = Rect::new(0, 0, 200, 50);
    assert_eq!(desk.image_screens(Some(large)).len(), 1);
    // The layout of a frame is that of what it paints.
    let area = desktop_tui::view::panes_area(&desk, Rect::new(0, 0, 200, 50));
    assert_eq!(desk.image_screens(area).len(), 1);
    desk.focus = Focus::Commands;
    assert!(desk.image_screens(area).is_empty(), "under a sheet");
}

/// A key held in a terminal whose pane closes, or while the window is
/// left, is let go in it, through the attachment that heard it.
#[test]
fn a_held_key_is_let_go_as_its_pane_closes_or_the_window_is_left() {
    let none = KeyModifiers::NONE;
    let a = |kind| as_kind(KeyCode::Char('a'), none, kind);
    let mut desk = kitty(1 | 2);
    assert_eq!(desk.watched()[&TermId(1)].0, 1);
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    desk.window_focused = false;
    desk.settle();
    assert_eq!(desk.take_outbox(), released(b"\x1b[97;1:3u"));
    desk.window_focused = true;
    desk.settle();
    assert_eq!(desk.take_outbox(), []);
    // Pressed again, and its pane closed.
    assert_eq!(desk.key(a(KeyEventKind::Press)), sent(b"a"));
    prefixed(&mut desk, 'x');
    assert!(!desk.watched().contains_key(&TermId(1)), "let go of");
    assert_eq!(desk.take_outbox(), released(b"\x1b[97;1:3u"));
}
