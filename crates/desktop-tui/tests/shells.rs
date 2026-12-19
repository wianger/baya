//! Terminals in the desk's panes: the model, the runtime plumbing on a
//! fake runtime, and a screen painted into cells.

use std::time::Duration;

use core_ports::{RunSpec, TermExit};
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellWidth, Color, Cursor, CursorShape, History, Row, RowId, Run, Style, StyleEntry,
    TermModes, TermSnapshot, Underline,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::panes::Leaf;
use desktop_tui::shells::{Ended, News, Seen, Shells};
use ratatui::buffer::Buffer;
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

/// What attachments show, as the engines' thread gets it.
type SeenRx = std::sync::mpsc::Receiver<Seen>;

/// Shells on `runtime`, their news and what they show.
fn start(
    runtime: &FakeTerminalRuntime,
) -> (
    Shells<FakeTerminalRuntime>,
    mpsc::UnboundedReceiver<News>,
    SeenRx,
) {
    let (tx, news) = mpsc::unbounded_channel();
    let (seen_tx, seen) = std::sync::mpsc::channel();
    let seen_tx = std::sync::Mutex::new(seen_tx);
    let shells = Shells::start(
        runtime.clone(),
        tx,
        std::sync::Arc::new(move |s| {
            let _ = seen_tx.lock().unwrap().send(s);
        }),
    );
    (shells, news, seen)
}

/// What an attachment shows next, waiting without holding the runtime.
async fn next_seen(seen: &SeenRx) -> Seen {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(said) = seen.try_recv() {
            return said;
        }
        assert!(tokio::time::Instant::now() < deadline, "shown in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Carries out effects the way the desktop's loop does, then watches the
/// terminals the desk shows.
fn carry_out(desk: &Desk, effects: Vec<Effect>, shells: &mut Shells<FakeTerminalRuntime>) {
    for effect in effects {
        match effect {
            Effect::RunShell { cwd, argv } => shells.run(RunSpec {
                argv,
                cwd: cwd.unwrap_or_else(|| "/work".to_owned()),
                env: std::collections::BTreeMap::new(),
                labels: std::collections::BTreeMap::new(),
                cols: 80,
                rows: 24,
            }),
            Effect::ShellInput { term, bytes } => shells.input(term, bytes).unwrap(),
            other => panic!("not the terminals' effect: {other:?}"),
        }
    }
    let wanted = desk.watched();
    for (term, attach) in shells.attached() {
        if wanted.get(&term).map(|(a, _)| *a) != Some(attach) {
            shells.detach(term);
        }
    }
    for (term, (attach, created_ms)) in wanted {
        if shells.attached().get(&term) != Some(&attach) {
            shells.attach(term, attach, created_ms);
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
    let (mut shells, mut news, seen) = start(&runtime);
    let mut desk = Desk::default();
    let listed = next(&mut news).await;
    assert!(matches!(&listed, News::Listed(all) if all.is_empty()));
    desk.terms_news(listed);

    // A shell for the empty pane.
    let effects = prefixed(&mut desk, 't');
    assert_eq!(
        effects,
        [Effect::RunShell {
            cwd: None,
            argv: Vec::new()
        }]
    );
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

    // The attachment starts with its size, on the engines' way.
    assert!(matches!(
        next_seen(&seen).await,
        Seen::Resized { term: t, attach: a, cols: 80, rows: 24 } if t == term && a == attach
    ));
    runtime.emit(term, b"$ ");
    assert!(matches!(
        next_seen(&seen).await,
        Seen::Output { term: t, attach: a, output } if t == term && a == attach && output.bytes == b"$ "
    ));
    // Keys wait for the screen drawn, which the engines' thread makes of it;
    // what is typed meanwhile is not kept, and that is said.
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
    assert!(desk.note.as_deref().unwrap().starts_with("Attaching"));
    assert_eq!(desk.paste("y"), []);
    assert!(desk.screen(term, attach, snapshot(0)));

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
    let (mut shells, mut news, seen) = start(&runtime);
    let mut desk = Desk::default();
    desk.terms_news(next(&mut news).await);
    // In the sidebar under its folder: opened, it takes the keys.
    desk.key(key(KeyCode::Down));
    let effects = desk.key(key(KeyCode::Enter));
    carry_out(&desk, effects, &mut shells);
    assert_eq!(desk.focus, Focus::Shell);
    assert!(shells.attached().contains_key(&info.id));
    // Attached first: it starts with the terminal's size; drawn, it takes
    // keys.
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let attach = shells.attached()[&info.id];
    assert!(desk.screen(info.id, attach, snapshot(0)));
    assert_ne!(desk.key(key(KeyCode::Char('x'))), []);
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
            News::Ended { term, attach, end } => {
                assert_eq!(term, info.id);
                assert!(matches!(&end, Ended::Exited(exit) if exit.code == Some(2)));
                desk.terms_news(News::Ended { term, attach, end });
                break;
            }
            other => {
                desk.terms_news(other);
            }
        }
    }
    // Ended, it is watched no more, and keys go nowhere; its engine stays,
    // and its last screen with it, while its pane shows it.
    assert!(!desk.watched().contains_key(&info.id));
    assert_eq!(desk.engines().get(&info.id), Some(&(attach, true)));
    assert_eq!(desk.screens[&info.id].ended.as_deref(), Some("exited (2)"));
    assert!(desk.screen(info.id, attach, snapshot(1)));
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
    assert_eq!(
        prefixed(&mut desk, 't'),
        [Effect::RunShell {
            cwd: None,
            argv: Vec::new()
        }]
    );
    desk.terms_news(News::Started(core_ports::TermInfo {
        id: TermId(1),
        created_ms: 1_700_000_000_001,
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
    let (attach, _) = desk.watched()[&TermId(1)];
    desk.screen(TermId(1), attach, snapshot(0));
    assert_eq!(
        desk.key(key(KeyCode::Up)),
        [Effect::ShellInput {
            term: TermId(1),
            bytes: b"\x1b[A".to_vec()
        }]
    );
    desk.screen(
        TermId(1),
        attach,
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
fn the_terminals_are_as_collied_has_them() {
    let root = tempfile::tempdir().unwrap();
    let terminal = |text: &str| {
        std::fs::write(root.path().join("collie.toml"), text).unwrap();
        desktop_tui::shells::terminal(root.path()).map(|t| (t.hc, t.scrollback_mib))
    };
    assert_eq!(
        desktop_tui::shells::terminal(root.path()).map(|t| (t.hc, t.scrollback_mib)),
        Ok((std::path::PathBuf::from("hc"), 8))
    );
    // The rest of the file is collied's to check.
    assert_eq!(
        terminal(
            "[agents.a]\ncommand = [\"a\"]\n[terminal]\nhc = \"/opt/hc\"\nscrollback_mib = 32\n"
        ),
        Ok((std::path::PathBuf::from("/opt/hc"), 32))
    );
    assert_eq!(
        terminal("[repos]\n"),
        Ok((std::path::PathBuf::from("hc"), 8))
    );
    assert!(terminal("[terminal]\nhc = 3\n").is_err());
    // Copying a mouse selection as it is let go: asked for, else not.
    let copies = |text: &str| {
        std::fs::write(root.path().join("collie.toml"), text).unwrap();
        desktop_tui::shells::terminal(root.path()).map(|t| t.copy_on_select)
    };
    assert_eq!(copies("[terminal]\ncopy_on_select = true\n"), Ok(true));
    assert_eq!(copies("[terminal]\n"), Ok(false));
}

/// Output the screen has not taken in holds the terminal back past a few
/// megabytes, while typing goes on.
#[tokio::test]
async fn output_not_taken_in_holds_the_terminal_back_not_the_keys() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = core_ports::TerminalRuntime::run(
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
    .unwrap();
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    let mut held = Vec::new();
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let chunk = vec![b'x'; 1 << 20];
    for _ in 0..8 {
        runtime.emit(term, &chunk);
    }
    // Kept, not taken in: four megabytes come, the rest waits.
    let mut came = 0;
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(said) = seen.try_recv() {
        if let Seen::Output { output, .. } = said {
            came += output.bytes.len();
            held.push(output);
        }
    }
    assert_eq!(came, 4 << 20);
    shells.input(term, b"q".to_vec()).unwrap();
    // More than may wait at once is refused whole, and said.
    let why = shells
        .input(term, vec![b'p'; desktop_tui::shells::INPUT_BUDGET + 1])
        .unwrap_err();
    assert!(why.contains("none of it was sent"), "{why}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.take_input(term), b"q");
    // Taken in: the rest comes.
    held.clear();
    while came < 8 << 20 {
        if let Seen::Output { output, .. } = next_seen(&seen).await {
            came += output.bytes.len();
        }
    }
}

/// A terminal run on `runtime` for these tests.
async fn running(runtime: &FakeTerminalRuntime) -> core_ports::TermInfo {
    core_ports::TerminalRuntime::run(
        runtime,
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
}

/// Asked to watch a terminal made at another time than the one under its
/// number, the shells never attach: nothing it shows comes, and the end
/// says why.
#[tokio::test]
async fn another_terminal_under_the_number_is_never_watched() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, mut news, seen) = start(&runtime);
    let info = running(&runtime).await;
    shells.attach(info.id, 1, info.created_ms - 1);
    loop {
        if let News::Ended { term, attach, end } = next(&mut news).await {
            assert_eq!((term, attach), (info.id, 1));
            assert!(matches!(end, Ended::Failed(why) if why.contains("another terminal")));
            break;
        }
    }
    assert!(seen.try_recv().is_err());
}

/// Lost, a terminal still running is watched again once its wait is
/// over, through a new attachment; meanwhile its last screen shows and
/// nothing is typed into it.
#[tokio::test]
async fn a_terminal_lost_is_watched_again_after_a_while() {
    let runtime = FakeTerminalRuntime::default();
    let info = running(&runtime).await;
    let (mut shells, mut news, seen) = start(&runtime);
    let mut desk = Desk::default();
    desk.terms_news(next(&mut news).await);
    desk.key(key(KeyCode::Down));
    let effects = desk.key(key(KeyCode::Enter));
    carry_out(&desk, effects, &mut shells);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let first = shells.attached()[&info.id];
    assert!(desk.screen(info.id, first, snapshot(0)));

    runtime.detach(info.id);
    loop {
        match next(&mut news).await {
            News::Ended { term, attach, end } => {
                assert!(matches!(&end, Ended::Lost(_)));
                desk.terms_news(News::Ended { term, attach, end });
                break;
            }
            other => {
                desk.terms_news(other);
            }
        }
    }
    let due = desk.due().expect("watched again in a while");
    assert!(desk.screens[&info.id].screen.is_some());
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
    assert!(!desk.watched().contains_key(&info.id));
    // Not yet; then, through a new attachment, drawn before it takes keys.
    desk.tick(core_schema::ids::UnixMillis(due.0 - 1));
    assert!(!desk.watched().contains_key(&info.id));
    desk.tick(due);
    let (again, _) = desk.watched()[&info.id];
    assert!(again > first);
    carry_out(&desk, Vec::new(), &mut shells);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { attach, .. } if attach == again));
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
    // An earlier attachment's screen is never taken for this one's.
    assert!(!desk.screen(info.id, first, snapshot(0)));
    assert!(desk.screen(info.id, again, snapshot(0)));
    assert_ne!(desk.key(key(KeyCode::Char('x'))), []);
}

/// The waits grow from a quarter of a second to five, apart for each
/// terminal.
#[test]
fn the_waits_to_watch_again_grow_and_spread() {
    use desktop_tui::model::Shell;
    let waits: Vec<u64> = (0..8).map(|n| Shell::again_after(TermId(3), n)).collect();
    assert!(waits.windows(2).all(|w| w[0] <= w[1]), "{waits:?}");
    assert!((225..=275).contains(&waits[0]), "{waits:?}");
    assert!((4_500..=5_500).contains(&waits[7]), "{waits:?}");
    assert_ne!(
        Shell::again_after(TermId(3), 2),
        Shell::again_after(TermId(4), 2)
    );
}

/// A number given to another terminal (hc started again) empties the
/// pane that showed the one gone, and says so.
#[test]
fn a_pane_whose_terminal_is_another_now_is_emptied() {
    let mut desk = Desk::default();
    let info = |created_ms| core_ports::TermInfo {
        id: TermId(1),
        created_ms,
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
    };
    assert_eq!(
        prefixed(&mut desk, 't'),
        [Effect::RunShell {
            cwd: None,
            argv: Vec::new()
        }]
    );
    desk.terms_news(News::Started(info(10)));
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(1)));
    desk.terms_news(News::Listed(vec![info(10)]));
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(1)));
    desk.terms_news(News::Listed(vec![info(20)]));
    assert_eq!(desk.panes.leaf(), Leaf::Empty);
    assert!(desk.watched().is_empty());
}

/// A terminal that ended before it was shown is read back into an engine
/// of its own, at the size it last had, and never watched.
#[tokio::test]
async fn a_terminal_ended_before_it_was_shown_is_read_back() {
    let runtime = FakeTerminalRuntime::default();
    let info = running(&runtime).await;
    runtime.set_screen(info.id, "$ make\nbuilt\n");
    runtime.exit(
        info.id,
        TermExit {
            code: Some(0),
            signal: None,
            reason: "exited".to_owned(),
        },
    );
    let (shells, mut news, seen) = start(&runtime);
    let mut desk = Desk::default();
    // Listed ended: opened from the sidebar, it is read back.
    loop {
        desk.terms_news(next(&mut news).await);
        if desk
            .terms
            .iter()
            .any(|t| t.id == info.id && !Desk::is_live(t))
        {
            break;
        }
    }
    desk.key(key(KeyCode::Down));
    desk.key(key(KeyCode::Enter));
    assert!(desk.watched().is_empty());
    let backs = desk.read_backs();
    let (attach, cols, rows) = backs[&info.id];
    assert_eq!((cols, rows), (info.cols, info.rows));
    assert_eq!(desk.engines().get(&info.id), Some(&(attach, true)));
    shells.read_back(info.id, attach, cols, rows);
    assert!(matches!(
        next_seen(&seen).await,
        Seen::Resized { term, attach: a, .. } if term == info.id && a == attach
    ));
    match next_seen(&seen).await {
        Seen::Output { output, .. } => assert_eq!(output.bytes, b"$ make\r\nbuilt"),
        other => panic!("not its text: {other:?}"),
    }
    // Drawn, it is read no more; keys still go nowhere.
    assert!(desk.screen(info.id, attach, snapshot(0)));
    assert!(desk.read_backs().is_empty());
    assert_eq!(desk.key(key(KeyCode::Char('x'))), []);
}

/// What was typed into a terminal let go still reaches it, through the
/// attachment it was typed into; a release has room however much was
/// typed; and a terminal that will not take it in time is let go of all
/// the same, said, the desk never waiting.
#[tokio::test]
async fn what_was_typed_goes_before_a_terminal_is_let_go() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, mut news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    // Typing held up: what waits fills the budget, and a release still
    // goes, but only through the attachment that heard its press.
    let go = runtime.hold_input(term);
    shells.input(term, b"x".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    shells
        .input(term, vec![b'p'; desktop_tui::shells::INPUT_BUDGET - 1])
        .unwrap();
    assert!(shells.input(term, b"q".to_vec()).is_err(), "typing is full");
    assert!(shells.release(term, 2, b"r".to_vec()).is_err(), "another's");
    shells.release(term, 1, b"r".to_vec()).unwrap();
    // Let go of at once; what waits goes once the terminal takes it.
    let started = std::time::Instant::now();
    shells.detach(term);
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "not waited for"
    );
    drop(go);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let typed = runtime.take_input(term);
    assert_eq!(typed.len(), desktop_tui::shells::INPUT_BUDGET + 1);
    assert!(typed.starts_with(b"xp") && typed.ends_with(b"pr"));
    // Watched again, a terminal that never takes what waits: let go of
    // after the longest wait, and said.
    shells.attach(term, 3, info.created_ms);
    let _go = runtime.hold_input(term);
    tokio::time::sleep(Duration::from_millis(100)).await;
    shells.input(term, b"lost".to_vec()).unwrap();
    shells.detach(term);
    let said = loop {
        if let News::Dropped { why, .. } = next(&mut news).await {
            break why;
        }
    };
    assert!(said.contains("did not take all that was typed"), "{said}");
}

/// Closing lets go of every terminal and waits for what was typed into
/// each to leave: a terminal that buffers input loses none of it.
#[tokio::test]
async fn closing_waits_for_what_was_typed_to_leave() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    runtime.buffer_input(term);
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    shells.input(term, b"a".to_vec()).unwrap();
    shells.release(term, 1, b"\x1b[97;1:3u".to_vec()).unwrap();
    shells.close(Duration::from_secs(1)).await.unwrap();
    assert_eq!(runtime.take_input(term), b"a\x1b[97;1:3u");
}

/// Closing waits no longer than it was given: a terminal that takes
/// nothing is let go, and said.
#[tokio::test]
async fn closing_waits_no_longer_than_it_was_given() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let _go = runtime.hold_input(term);
    shells.input(term, b"a".to_vec()).unwrap();
    let started = std::time::Instant::now();
    assert!(shells.close(Duration::from_millis(100)).await.is_err());
    assert!(started.elapsed() < Duration::from_millis(400));
}

/// A terminal watched again types nothing before what was typed into the
/// attachment before has gone, however many came between.
#[tokio::test]
async fn a_terminal_watched_again_types_after_the_last_has_drained() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let go = runtime.hold_input_of_those_made(term);
    shells.input(term, b"up".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    shells.detach(term);
    // One between with nothing typed, then the one that types.
    shells.attach(term, 2, info.created_ms);
    shells.detach(term);
    shells.attach(term, 3, info.created_ms);
    shells.input(term, b"down".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runtime.take_input(term), b"", "nothing before the up");
    drop(go);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(runtime.take_input(term), b"updown");
}

/// What goes wrong as an attachment let go of drains is said, though the
/// desk watches another by then.
#[tokio::test]
async fn a_drain_that_fails_is_said_after_the_desk_moved_on() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, mut news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let go = runtime.hold_input_of_those_made(term);
    shells.input(term, b"x".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    shells.detach(term);
    shells.attach(term, 2, info.created_ms);
    runtime.exit(
        term,
        TermExit {
            code: Some(0),
            signal: None,
            reason: "exited".to_owned(),
        },
    );
    drop(go);
    let said = loop {
        if let News::Dropped { why, .. } = next(&mut news).await {
            break why;
        }
    };
    assert!(
        said.contains("before it was let go (attachment 1)"),
        "{said}"
    );
}

/// A key let go of reaches the terminal however soon after the terminal
/// is let go: handed over already, it is still flushed before the
/// attachment goes.
#[tokio::test]
async fn a_release_handed_over_is_flushed_as_the_terminal_is_let_go() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    runtime.buffer_input(term);
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    shells.release(term, 1, b"\x1b[97;1:3u".to_vec()).unwrap();
    // Handed to the attachment: nothing counted as waiting any more.
    tokio::time::sleep(Duration::from_millis(40)).await;
    shells.detach(term);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(runtime.take_input(term), b"\x1b[97;1:3u");
}

/// What is typed into a terminal as soon as it is watched goes, though
/// the desk closes before the attachment has even begun.
#[tokio::test]
async fn what_is_typed_at_once_goes_though_the_desk_closes_at_once() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, _seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    shells.input(term, b"typed".to_vec()).unwrap();
    shells.close(Duration::from_secs(1)).await.unwrap();
    assert_eq!(runtime.take_input(term), b"typed");
}

/// An attachment let go of while it waits its turn keeps its place: the
/// one after it types nothing before the one before both has drained.
#[tokio::test]
async fn one_let_go_while_it_waits_keeps_the_order() {
    let runtime = FakeTerminalRuntime::default();
    let (mut shells, _news, seen) = start(&runtime);
    let info = running(&runtime).await;
    let term = info.id;
    shells.attach(term, 1, info.created_ms);
    assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
    let go = runtime.hold_input_of_those_made(term);
    shells.input(term, b"a".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    shells.detach(term);
    shells.attach(term, 2, info.created_ms);
    shells.input(term, b"b".to_vec()).unwrap();
    shells.detach(term);
    shells.attach(term, 3, info.created_ms);
    shells.input(term, b"c".to_vec()).unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(runtime.take_input(term), b"", "nothing before the first");
    drop(go);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(runtime.take_input(term), b"abc");
}

/// A drain that failed and that the desk never heard is what closing
/// says; one it heard is not said again.
#[tokio::test]
async fn closing_says_the_drains_that_failed_unheard() {
    for heard in [false, true] {
        let runtime = FakeTerminalRuntime::default();
        let (mut shells, mut news, seen) = start(&runtime);
        let info = running(&runtime).await;
        let term = info.id;
        shells.attach(term, 1, info.created_ms);
        assert!(matches!(next_seen(&seen).await, Seen::Resized { .. }));
        let _held = runtime.hold_input_of_those_made(term);
        shells.input(term, b"x".to_vec()).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        shells.detach(term);
        let said = loop {
            if let News::Dropped { said, .. } = next(&mut news).await {
                break said;
            }
        };
        if heard {
            shells.heard(said);
        }
        let closed = shells.close(Duration::from_secs(1)).await;
        if heard {
            assert_eq!(closed, Ok(()));
        } else {
            let why = closed.unwrap_err();
            assert!(why.contains("(attachment 1)"), "{why}");
        }
    }
}
