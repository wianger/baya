//! Terminals in the desk's panes: the model, the runtime plumbing on a
//! fake runtime, and a screen painted into cells.

use std::time::Duration;

use core_ports::{RunSpec, TermExit};
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellWidth, Color, Cursor, CursorShape, History, Row, RowId, Run, Style, StyleEntry,
    TermModes, TermSnapshot, Underline,
};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::panes::Leaf;
use desktop_tui::shells::{News, Shells};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use testkit::FakeTerminalRuntime;
use tokio::sync::mpsc;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// The next piece of news, skipping what `skip` passes over.
async fn next(news: &mut mpsc::UnboundedReceiver<News>) -> News {
    tokio::time::timeout(Duration::from_secs(5), news.recv())
        .await
        .expect("news in time")
        .expect("the shells run")
}

/// Carries out effects the way the desktop's loop does, then watches the
/// terminals the desk shows.
fn carry_out(desk: &Desk, effects: Vec<Effect>, shells: &mut Shells<FakeTerminalRuntime>) {
    for effect in effects {
        match effect {
            Effect::RunShell { cwd } => shells.run(RunSpec {
                argv: Vec::new(),
                cwd: cwd.unwrap_or_else(|| "/work".to_owned()),
                env: std::collections::BTreeMap::new(),
                labels: std::collections::BTreeMap::new(),
                cols: 80,
                rows: 24,
            }),
            Effect::ShellInput { term, bytes } => shells.input(term, bytes),
            other => panic!("not the terminals' effect: {other:?}"),
        }
    }
    let wanted = desk.watched();
    for (term, attach) in shells.attached() {
        if wanted.get(&term) != Some(&attach) {
            shells.detach(term);
        }
    }
    for (term, attach) in wanted {
        if shells.attached().get(&term) != Some(&attach) {
            shells.attach(term, attach);
        }
    }
}

/// The prefix, then `c`.
fn prefixed(desk: &mut Desk, c: char) -> Vec<Effect> {
    assert_eq!(desk.key(ctrl('b')), []);
    desk.key(key(KeyCode::Char(c)))
}

#[tokio::test]
async fn a_new_shell_is_watched_typed_into_and_left() {
    let runtime = FakeTerminalRuntime::default();
    let (tx, mut news) = mpsc::unbounded_channel();
    let mut shells = Shells::start(runtime.clone(), tx);
    let mut desk = Desk::default();
    let listed = next(&mut news).await;
    assert!(matches!(&listed, News::Listed(all) if all.is_empty()));
    desk.terms_news(listed);

    // A shell for the empty pane.
    let effects = prefixed(&mut desk, 't');
    assert_eq!(effects, [Effect::RunShell { cwd: None }]);
    carry_out(&desk, effects, &mut shells);
    let started = next(&mut news).await;
    let News::Started(info) = &started else {
        panic!("{started:?}");
    };
    let term = info.id;
    let effects = desk.terms_news(started);
    carry_out(&desk, effects, &mut shells);
    assert_eq!(desk.focus, Focus::Shell);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(term));
    let attach = shells.attached()[&term];

    // The list hears of it too, and the attachment starts with its size.
    let mut sized = false;
    while !sized {
        match next(&mut news).await {
            News::Resized {
                term: t,
                attach: a,
                cols,
                rows,
            } => {
                assert_eq!((t, a, cols, rows), (term, attach, 80, 24));
                sized = true;
            }
            other => {
                let effects = desk.terms_news(other);
                carry_out(&desk, effects, &mut shells);
            }
        }
    }
    runtime.emit(term, b"$ ");
    assert!(matches!(
        next(&mut news).await,
        News::Output(t, a, output) if t == term && a == attach && output.bytes == b"$ "
    ));
    // Keys wait for the screen, which the loop's engine makes of it.
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
    desk.screen(term, snapshot(0));

    for c in "ls".chars() {
        let effects = desk.key(key(KeyCode::Char(c)));
        carry_out(&desk, effects, &mut shells);
    }
    for k in [key(KeyCode::Enter), ctrl('c'), key(KeyCode::Tab)] {
        // Ctrl+C is the program's, Tab too: neither leaves.
        let effects = desk.key(k);
        carry_out(&desk, effects, &mut shells);
    }
    // The prefix twice: the prefix, to the program.
    let effects = {
        assert_eq!(desk.key(ctrl('b')), []);
        desk.key(ctrl('b'))
    };
    carry_out(&desk, effects, &mut shells);
    assert_eq!(desk.focus, Focus::Shell);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.take_input(term), b"ls\r\x03\t\x02");

    // To the sidebar: keys go there, not to the program, which goes on
    // being watched while it shows.
    let effects = prefixed(&mut desk, 's');
    carry_out(&desk, effects, &mut shells);
    assert_eq!(desk.focus, Focus::Sidebar);
    let effects = desk.key(ctrl('c'));
    carry_out(&desk, effects, &mut shells);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.take_input(term), b"");
    assert_eq!(desk.terms.len(), 1);
    assert_eq!(shells.attached().get(&term), Some(&attach));
    // Its pane closed, it is let go of, and goes on running.
    desk.key(key(KeyCode::Esc));
    let effects = prefixed(&mut desk, 'x');
    carry_out(&desk, effects, &mut shells);
    assert!(shells.attached().is_empty());
    assert_eq!(desk.panes.leaf(), Leaf::Empty);
}

#[tokio::test]
async fn a_terminal_that_ends_says_so_and_takes_no_keys() {
    let runtime = FakeTerminalRuntime::default();
    let info = core_ports::TerminalRuntime::run(
        &runtime,
        RunSpec {
            argv: vec!["make".to_owned()],
            cwd: "/".to_owned(),
            env: std::collections::BTreeMap::new(),
            labels: std::collections::BTreeMap::new(),
            cols: 80,
            rows: 24,
        },
    )
    .await
    .unwrap();
    let (tx, mut news) = mpsc::unbounded_channel();
    let mut shells = Shells::start(runtime.clone(), tx);
    let mut desk = Desk::default();
    desk.terms_news(next(&mut news).await);
    // In the sidebar under its folder: opened, it takes the keys.
    desk.key(key(KeyCode::Down));
    let effects = desk.key(key(KeyCode::Enter));
    carry_out(&desk, effects, &mut shells);
    assert_eq!(desk.focus, Focus::Shell);
    assert!(shells.attached().contains_key(&info.id));
    // Attached first: it starts with the terminal's size.
    loop {
        match next(&mut news).await {
            News::Resized { .. } => break,
            other => {
                desk.terms_news(other);
            }
        }
    }
    runtime.exit(
        info.id,
        TermExit {
            code: Some(2),
            signal: None,
            reason: "exited".to_owned(),
        },
    );
    loop {
        match next(&mut news).await {
            News::Detached { term, attach, why } => {
                assert_eq!(term, info.id);
                desk.terms_news(News::Detached { term, attach, why });
                break;
            }
            other => {
                desk.terms_news(other);
            }
        }
    }
    // Ended, it is watched no more, and keys go nowhere.
    assert!(!desk.watched().contains_key(&info.id));
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
}

fn snapshot(modes: u32) -> TermSnapshot {
    let cell = |g: &str, width, style| Cell {
        grapheme: g.to_owned(),
        width,
        style: StyleId(style),
    };
    let plain = Style {
        fg: Color::Default,
        bg: Color::Default,
        underline_color: Color::Default,
        underline: Underline::None,
        attrs: 0,
    };
    TermSnapshot {
        term_id: TermId(1),
        frame_no: 1,
        cols: 6,
        rows: 1,
        cursor: Cursor {
            col: 4,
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
            generation: 0,
            first: RowId(0),
            top: RowId(0),
            image_rev: 0,
        },
        styles: vec![
            StyleEntry {
                id: StyleId(0),
                style: plain,
            },
            StyleEntry {
                id: StyleId(1),
                style: Style {
                    fg: Color::Indexed(2),
                    attrs: Style::BOLD,
                    ..plain
                },
            },
        ],
        lines: vec![Row {
            runs: vec![
                Run {
                    cell: cell("$", CellWidth::Narrow, 1),
                    count: 1,
                },
                Run {
                    cell: cell("", CellWidth::Narrow, 0),
                    count: 1,
                },
                Run {
                    cell: cell("中", CellWidth::Wide, 0),
                    count: 1,
                },
                Run {
                    cell: cell("x", CellWidth::Narrow, 0),
                    count: 2,
                },
            ],
            wrapped: false,
            links: Vec::new(),
        }],
        cell_px: core_schema::term::CellPx {
            width: 10,
            height: 20,
        },
        images: Vec::new(),
    }
}

#[test]
fn keys_follow_the_screens_modes() {
    let mut desk = Desk::default();
    assert_eq!(prefixed(&mut desk, 't'), [Effect::RunShell { cwd: None }]);
    desk.terms_news(News::Started(core_ports::TermInfo {
        id: TermId(1),
        name: None,
        argv: Vec::new(),
        cwd: "/".to_owned(),
        title: String::new(),
        labels: std::collections::BTreeMap::new(),
        cols: 6,
        rows: 1,
        status: None,
        state: core_ports::TermState::Live,
        pid: None,
        foreground: None,
    }));
    desk.screen(TermId(1), snapshot(0));
    assert_eq!(
        desk.key(key(KeyCode::Up)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[A".to_vec()
        }]
    );
    desk.screen(
        TermId(1),
        snapshot(TermModes::APP_CURSOR_KEYS | TermModes::BRACKETED_PASTE),
    );
    assert_eq!(
        desk.key(key(KeyCode::Up)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1bOA".to_vec()
        }]
    );
    assert_eq!(
        desk.paste("a\nb"),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[200~a\rb\x1b[201~".to_vec()
        }]
    );
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[Z".to_vec()
        }]
    );
}

#[test]
fn a_screen_is_painted_cell_by_cell() {
    let area = Rect::new(0, 0, 8, 1);
    let mut buffer = Buffer::empty(area);
    desktop_tui::terminal::paint(&mut buffer, area, &snapshot(0));
    let symbols: Vec<&str> = (0..8).map(|x| buffer[(x, 0)].symbol()).collect();
    assert_eq!(&symbols[..6], ["$", " ", "中", " ", "x", "x"]);
    let prompt = &buffer[(0, 0)];
    assert_eq!(prompt.fg, ratatui::style::Color::Indexed(2));
    assert!(prompt.modifier.contains(ratatui::style::Modifier::BOLD));
    // Too narrow: the wide cell that does not fit is left out.
    let narrow = Rect::new(0, 0, 3, 1);
    let mut buffer = Buffer::empty(narrow);
    desktop_tui::terminal::paint(&mut buffer, narrow, &snapshot(0));
    assert_eq!(buffer[(2, 0)].symbol(), " ");
}

#[test]
fn the_herdr_core_is_collieds() {
    let root = tempfile::tempdir().unwrap();
    let hc = |text: &str| {
        std::fs::write(root.path().join("collie.toml"), text).unwrap();
        desktop_tui::shells::hc(root.path())
    };
    assert_eq!(
        desktop_tui::shells::hc(root.path()),
        Ok(std::path::PathBuf::from("hc"))
    );
    // The rest of the file is collied's to check.
    assert_eq!(
        hc("[agents.a]\ncommand = [\"a\"]\n[terminal]\nhc = \"/opt/hc\"\n"),
        Ok(std::path::PathBuf::from("/opt/hc"))
    );
    assert_eq!(hc("[repos]\n"), Ok(std::path::PathBuf::from("hc")));
    assert!(hc("[terminal]\nhc = 3\n").is_err());
}

/// Output the screen has not taken in holds the terminal back past a few
/// megabytes, while typing goes on.
#[tokio::test]
async fn output_not_taken_in_holds_the_terminal_back_not_the_keys() {
    let runtime = FakeTerminalRuntime::default();
    let (tx, mut news) = mpsc::unbounded_channel();
    let mut shells = Shells::start(runtime.clone(), tx);
    let term = core_ports::TerminalRuntime::run(
        &runtime,
        RunSpec {
            argv: vec!["sh".to_owned()],
            cwd: "/".to_owned(),
            env: std::collections::BTreeMap::new(),
            labels: std::collections::BTreeMap::new(),
            cols: 80,
            rows: 24,
        },
    )
    .await
    .unwrap()
    .id;
    shells.attach(term, 1);
    let mut held = Vec::new();
    while !matches!(next(&mut news).await, News::Resized { .. }) {}
    let chunk = vec![b'x'; 1 << 20];
    for _ in 0..8 {
        runtime.emit(term, &chunk);
    }
    // Kept, not taken in: four megabytes come, the rest waits.
    let mut came = 0;
    while let Ok(Some(said)) = tokio::time::timeout(Duration::from_millis(300), news.recv()).await {
        if let News::Output(_, _, output) = said {
            came += output.bytes.len();
            held.push(output);
        }
    }
    assert_eq!(came, 4 << 20);
    shells.input(term, b"q".to_vec());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.take_input(term), b"q");
    // Taken in: the rest comes.
    held.clear();
    while came < 8 << 20 {
        if let News::Output(_, _, output) = next(&mut news).await {
            came += output.bytes.len();
        }
    }
}
