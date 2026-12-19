//! The desktop's model and what it draws, fed by hand.

use core_ports::SessionOrigin;
use core_schema::collab::{ChangeKind, ChangesSource, Entry, FileChange, Workspace, WorkspaceMode};
use core_schema::event::{
    ApprovalContext, ApprovalKind, ApprovalOption, ApprovalRequested, Block, BlockContent, Event,
    MessageUpsert, Persisted, Role, ToolCallUpsert, ToolContent, ToolKind, ToolStatus,
};
use core_schema::ids::RunId;
use core_schema::ids::{
    BlockId, FenceEpoch, MessageId, RequestId, Seq, SessionId, ToolCallId, TurnId, UnixMillis,
};
use core_schema::live::{LiveBlockKind, LiveBody, LiveDelta};
use core_schema::run::RunMember;
use desktop_tui::changes::Listing;
use desktop_tui::feed::{Loaded, Update};
use desktop_tui::input::Draft;
use desktop_tui::kept::{Sent, Submission, Typed};
use desktop_tui::model::{Desk, Effect, Focus, Worker};
use desktop_tui::panes::Leaf;
use desktop_tui::sidebar::Row;
use desktop_tui::view::Painter;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// No effect at all.
const NONE: [Effect; 0] = [];

fn id(n: u8) -> SessionId {
    SessionId([n; 16])
}

fn origin(n: u8) -> SessionOrigin {
    SessionOrigin {
        session: id(n),
        agent: "claude".to_owned(),
        workspace: Workspace {
            mode: WorkspaceMode::Direct,
            path: format!("/src/app{n}"),
            base: None,
            dirs: Vec::new(),
            source: None,
        },
        parent: None,
        budget: None,
        run: None,
        created_at: UnixMillis(1),
    }
}

/// Events numbered from 1, in order.
fn log(events: Vec<Event>) -> Vec<Persisted> {
    events
        .into_iter()
        .zip(1..)
        .map(|(event, seq)| Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event,
        })
        .collect()
}

/// The name of message `id`.
fn named(id: &str) -> core_schema::event::EventKey {
    core_schema::event::EventKey::Message(MessageId(id.to_owned()))
}

fn loaded(n: u8, touched: u64, events: Vec<Event>) -> Update {
    Update::Loaded(Box::new(Loaded::new(
        origin(n),
        log(events),
        UnixMillis(touched),
    )))
}

/// Session `n`'s worker followed and caught up with.
fn followed(desk: &mut Desk, n: u8) {
    desk.update(live(n, u64::from(n)), UnixMillis(0));
    desk.update(
        Update::CaughtUp {
            session: id(n),
            generation: u64::from(n),
        },
        UnixMillis(0),
    );
}

/// Session `n`'s worker followed, the `generation`th time.
fn live(n: u8, generation: u64) -> Update {
    Update::Live {
        session: id(n),
        generation,
        link: ipc_local::worker::Link::closed(),
    }
}

fn message(id: &str, role: Role, text: &str) -> Event {
    Event::MessageUpsert(MessageUpsert {
        id: MessageId(id.to_owned()),
        role,
        blocks: vec![Block {
            id: BlockId(0),
            content: BlockContent::Text(text.to_owned()),
        }],
    })
}

fn asking() -> Event {
    Event::ApprovalRequested(ApprovalRequested {
        request_id: RequestId([7; 16]),
        fence_epoch: FenceEpoch(1),
        context: ApprovalContext {
            tool_call: None,
            command: None,
            title: "Run the tests".to_owned(),
            summary: None,
            options: vec![
                ApprovalOption {
                    id: "allow".to_owned(),
                    label: "Allow".to_owned(),
                    kind: ApprovalKind::AllowOnce,
                },
                ApprovalOption {
                    id: "deny".to_owned(),
                    label: "Deny".to_owned(),
                    kind: ApprovalKind::RejectOnce,
                },
            ],
            expires_at: UnixMillis(u64::MAX),
        },
    })
}

fn tool() -> Event {
    Event::ToolCallUpsert(ToolCallUpsert {
        id: ToolCallId("t1".to_owned()),
        name: None,
        title: "Edit main.rs".to_owned(),
        kind: ToolKind::Edit,
        status: ToolStatus::Completed,
        locations: Vec::new(),
        content: vec![ToolContent::Content(BlockContent::Text(
            "the whole new file".to_owned(),
        ))],
        raw_input: None,
        raw_output: None,
    })
}

/// A desk that has read the host through, with nothing on it.
fn fresh() -> Desk {
    let mut desk = Desk::default();
    desk.update(Update::Ready, UnixMillis(0));
    desk
}

/// The one prompt among `effects`: its session, ID and text.
fn prompted(effects: &[Effect]) -> (SessionId, core_schema::ids::PromptId, Draft) {
    match effects {
        [
            Effect::Prompt {
                session, id, draft, ..
            },
        ] => (*session, *id, draft.clone()),
        other => panic!("not one prompt: {other:?}"),
    }
}

/// The one submission among `effects`, as it went.
fn submission(effects: &[Effect]) -> Submission {
    match effects {
        [
            Effect::Prompt {
                submit, id, draft, ..
            },
        ] => Submission {
            id: *submit,
            sent: Sent::Prompt(*id),
            draft: draft.clone(),
        },
        [
            Effect::Steer {
                submit,
                turn,
                draft,
                ..
            },
        ] => Submission {
            id: *submit,
            sent: Sent::Steer(*turn),
            draft: draft.clone(),
        },
        other => panic!("not one submission: {other:?}"),
    }
}

/// The journal's revisions, as the loop numbers them.
static REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The loop after an event: what the desk keeps is handed over, and a copy
/// of it is written; what it holds goes.
fn written(desk: &mut Desk) -> Vec<Effect> {
    let rev = REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    desk.covered(rev);
    desk.journaled(rev, Ok(()))
}

/// `key`, and what goes once a copy holding it is written.
fn send(desk: &mut Desk, key: KeyEvent) -> Vec<Effect> {
    let mut effects = desk.key(key);
    effects.extend(written(desk));
    effects
}

/// The prefix, then `c`.
fn prefixed(desk: &mut Desk, c: char) -> Vec<Effect> {
    assert_eq!(desk.key(ctrl('b')), NONE);
    desk.key(key(KeyCode::Char(c)))
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn draft(text: &str) -> Draft {
    Draft {
        text: text.to_owned(),
        mentions: Vec::new(),
    }
}

fn typed(desk: &mut Desk, text: &str) {
    for c in text.chars() {
        desk.key(key(KeyCode::Char(c)));
    }
}

/// What the desktop draws on a `width` × `height` terminal, row by row.
fn screen(desk: &Desk, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            desktop_tui::view::draw(frame, desk, &mut Painter::default());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let mut row = String::new();
            for x in 0..width {
                let cell = &buffer[(x, y)];
                row.push_str(cell.symbol());
            }
            row
        })
        .collect()
}

fn shows(rows: &[String], text: &str) -> bool {
    rows.iter().any(|row| row.contains(text))
}

#[test]
fn a_decision_is_one_key_away() {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                asking(),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    let rows = sized_frame(&mut desk, &mut Painter::default(), 100, 30);
    assert!(shows(&rows, "Decision needed"), "{rows:#?}");
    assert!(shows(&rows, " 1  Allow  allow, this once"), "{rows:#?}");
    assert!(shows(&rows, " 2  Deny  refuse, this once"), "{rows:#?}");

    // Reviewing, a bare digit decides nothing; Alt+digit does.
    assert_eq!(desk.focus, Focus::Timeline);
    assert_eq!(desk.key(key(KeyCode::Char('2'))), NONE);
    assert!(shows(
        &sized_frame(&mut desk, &mut Painter::default(), 100, 30),
        "Tab to the decision"
    ));
    // A digit out of range does nothing; one in range decides.
    assert_eq!(desk.key(alt(KeyCode::Char('3'))), NONE);
    let effects = desk.key(alt(KeyCode::Char('2')));
    let [
        Effect::Resolve {
            session,
            approval,
            option,
        },
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    assert_eq!((*session, option.as_str()), (id(1), "deny"));
    assert_eq!(approval.request_id, RequestId([7; 16]));
    // Sent once: not again, unless sending it failed.
    assert_eq!(desk.key(alt(KeyCode::Char('1'))), NONE);
    desk.undecided(RequestId([7; 16]), "the worker went".to_owned());

    // While writing, a digit is text and Alt+digit decides.
    desk.focus = Focus::Input;
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
    assert_eq!(desk.conversation().unwrap().input.text(), "1");
    assert!(matches!(
        desk.key(alt(KeyCode::Char('1'))).as_slice(),
        [Effect::Resolve { option, .. }] if option == "allow"
    ));
}

/// A session with a turn running that asks for a decision.
fn deciding() -> Desk {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                asking(),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk
}

#[test]
fn a_decision_not_shown_whole_is_not_taken_by_number() {
    let mut desk = deciding();
    // Nothing drawn yet.
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
    let rows = sized_frame(&mut desk, &mut Painter::default(), 35, 6);
    assert!(!shows(&rows, "Deny"), "{rows:#?}");
    assert!(shows(&rows, "more ↓"), "{rows:#?}");
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
}

/// A decision whose summary takes lines before its options.
fn deciding_long() -> Desk {
    let Event::ApprovalRequested(mut asked) = asking() else {
        unreachable!()
    };
    asked.context.summary = Some("one two three four five six seven eight nine ten".to_owned());
    asked.context.expires_at = UnixMillis(65_500);
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                Event::ApprovalRequested(asked),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.focus = Focus::Decision;
    desk
}

#[test]
fn enter_takes_only_the_option_painted_once_what_it_asks_was_read() {
    let mut desk = deciding_long();
    let mut painter = Painter::default();
    // A box of two rows: the first lines show.
    sized_frame(&mut desk, &mut painter, 30, 8);
    // Straight to the second option: what it asks was not read on the way.
    desk.key(key(KeyCode::Down));
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE, "not painted yet");
    sized_frame(&mut desk, &mut painter, 30, 8);
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        NONE,
        "the summary was skipped"
    );
    // Back to the first line, then read down a page at a time.
    for _ in 0..10 {
        desk.key(key(KeyCode::PageUp));
        sized_frame(&mut desk, &mut painter, 30, 8);
    }
    for _ in 0..10 {
        desk.key(key(KeyCode::PageDown));
        sized_frame(&mut desk, &mut painter, 30, 8);
    }
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "deny"
    ));
}

/// A decision of `options`, focused, in a session with a turn running.
fn deciding_with(options: Vec<ApprovalOption>) -> Desk {
    let Event::ApprovalRequested(mut asked) = asking() else {
        unreachable!()
    };
    asked.context.options = options;
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                Event::ApprovalRequested(asked),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.focus = Focus::Decision;
    desk
}

fn option(id: &str, label: &str, kind: ApprovalKind) -> ApprovalOption {
    ApprovalOption {
        id: id.to_owned(),
        label: label.to_owned(),
        kind,
    }
}

/// An option read and then paged away from is not taken by Enter: Enter
/// brings it back, and takes it only once it shows again.
#[test]
fn enter_takes_no_option_paged_out_of_sight() {
    let mut desk = deciding_with(vec![
        option("always", "Always", ApprovalKind::AllowAlways),
        option("a", "A", ApprovalKind::RejectOnce),
        option("b", "B", ApprovalKind::RejectOnce),
        option("c", "C", ApprovalKind::RejectOnce),
    ]);
    let mut painter = Painter::default();
    // Read from the top, the cursor on the first option, all of it shown
    // in turn.
    for _ in 0..6 {
        sized_frame(&mut desk, &mut painter, 30, 8);
        desk.key(key(KeyCode::PageDown));
    }
    let rows = sized_frame(&mut desk, &mut painter, 30, 8);
    assert!(!shows(&rows, "Always"), "{rows:#?}");
    // Out of sight: brought back, not decided.
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    let rows = sized_frame(&mut desk, &mut painter, 30, 8);
    assert!(shows(&rows, "Always"), "{rows:#?}");
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "always"
    ));
}

/// Paging and Enter in one go decide nothing: the page moved since the
/// frame that offered it.
#[test]
fn a_page_and_enter_together_decide_nothing() {
    let mut desk = deciding();
    desk.focus = Focus::Decision;
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 100, 30);
    desk.key(key(KeyCode::PageDown));
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    sized_frame(&mut desk, &mut painter, 100, 30);
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "allow"
    ));
}

/// An option taller than its box keeps its number, words and scope in
/// view while read through, and is taken once read to its last line.
#[test]
fn a_tall_option_stays_named_while_read_through() {
    let long = "allow it to write anywhere under the project ".repeat(6);
    let mut desk = deciding_with(vec![
        option("always", &long, ApprovalKind::AllowAlways),
        option("deny", "Deny", ApprovalKind::RejectOnce),
    ]);
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 30, 8);
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE, "not read to its end");
    let mut pinned = false;
    for _ in 0..12 {
        desk.key(key(KeyCode::PageDown));
        let rows = sized_frame(&mut desk, &mut painter, 30, 8);
        pinned |= shows(&rows, "▸ 1");
        if shows(&rows, "Deny") {
            break;
        }
    }
    assert!(pinned, "its number stayed in view");
    // Paged to its end, Deny below: still the tall option under the cursor.
    desk.key(key(KeyCode::PageUp));
    let rows = sized_frame(&mut desk, &mut painter, 30, 8);
    assert!(
        shows(&rows, "from now on") || shows(&rows, "▸ 1"),
        "{rows:#?}"
    );
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "always"
    ));
}

#[test]
fn a_moved_cursor_waits_for_its_frame_and_a_countdown_wakes_the_desk() {
    let mut desk = deciding();
    desk.focus = Focus::Decision;
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 100, 30);
    // Down and Enter in one frame: what was painted is not what is chosen.
    desk.key(key(KeyCode::Down));
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    sized_frame(&mut desk, &mut painter, 100, 30);
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "deny"
    ));

    // A countdown shown wakes the desk when it next reads otherwise.
    let mut desk = deciding_long();
    desk.now = UnixMillis(5_000);
    // 60.5 s left: "1 min" until 60 s, then by the second.
    assert_eq!(desk.due(), Some(UnixMillis(5_501)));
    desk.now = UnixMillis(10_000);
    assert_eq!(desk.due(), Some(UnixMillis(10_501)));
}

#[test]
fn a_held_number_decides_nothing() {
    let mut desk = deciding();
    sized_frame(&mut desk, &mut Painter::default(), 100, 30);
    let mut held = key(KeyCode::Char('1'));
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    assert_eq!(desk.key(held), NONE);
}

#[test]
fn enter_steers_a_running_turn_and_alt_enter_queues() {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![Event::TurnStarted {
                turn: TurnId(3),
                at: UnixMillis(0),
            }],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.focus = Focus::Input;
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE, "nothing to send");
    typed(&mut desk, "also the docs");
    let steered = send(&mut desk, key(KeyCode::Enter));
    assert_eq!(
        submission(&steered),
        Submission {
            id: submission(&steered).id,
            sent: Sent::Steer(TurnId(3)),
            draft: draft("also the docs")
        }
    );
    assert!(desk.conversation().unwrap().input.is_empty());
    typed(&mut desk, "then deploy");
    let (session, _, sent) = prompted(&send(&mut desk, alt(KeyCode::Enter)));
    assert_eq!((session, sent), (id(1), draft("then deploy")));
    // Shift+Enter is a new line, not a send.
    typed(&mut desk, "a");
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        NONE
    );
    typed(&mut desk, "b");
    assert_eq!(desk.conversation().unwrap().input.text(), "a\nb");
    // Out of the editor, Ctrl+C stops the turn.
    press(&mut desk, KeyCode::Esc);
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        [Effect::Cancel {
            session: id(1),
            turn: TurnId(3)
        }]
    );
}

#[test]
fn an_idle_session_is_prompted() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "hello");
    let (session, _, sent) = prompted(&send(&mut desk, key(KeyCode::Enter)));
    assert_eq!((session, sent), (id(1), draft("hello")));
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        NONE,
        "nothing runs"
    );
}

#[test]
fn closing_while_sending_asks_twice_in_a_row() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "hello");
    assert_eq!(send(&mut desk, key(KeyCode::Enter)).len(), 1, "sent");
    desk.key(ctrl('q'));
    assert!(!desk.quit, "warned first");
    // A key held down confirms nothing.
    let mut held = ctrl('q');
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    desk.key(held);
    assert!(!desk.quit, "a repeat is no answer");
    // Quitting through the prefix is asking again.
    prefixed(&mut desk, 'q');
    assert!(desk.quit, "the prefix keeps the warning");
    desk.quit = false;
    desk.key(ctrl('q'));
    // Carrying on answers the warning: the next Ctrl+Q warns again.
    typed(&mut desk, "x");
    desk.key(ctrl('q'));
    assert!(!desk.quit, "warned again after other keys");
    desk.paste("y");
    desk.key(ctrl('q'));
    assert!(!desk.quit, "and after a paste");
    desk.key(ctrl('q'));
    assert!(desk.quit, "twice in a row closes");
}

#[test]
fn the_sidebar_keeps_its_order_and_gathers_what_waits() {
    let mut desk = fresh();
    desk.update(loaded(1, 30, Vec::new()), UnixMillis(0));
    desk.update(
        loaded(
            2,
            10,
            vec![Event::TurnStarted {
                turn: TurnId(1),
                at: UnixMillis(0),
            }],
        ),
        UnixMillis(0),
    );
    desk.update(loaded(3, 20, vec![asking()]), UnixMillis(0));
    desk.update(loaded(4, 40, Vec::new()), UnixMillis(0));
    let settled = |desk: &Desk| -> Vec<Row> {
        desk.rows()
            .into_iter()
            .filter(|r| !matches!(r, Row::Waiting(_)))
            .collect()
    };
    let folder = |n: u8| Row::Folder(format!("/src/app{n}"));
    let before = settled(&desk);
    assert_eq!(
        before,
        [
            folder(1),
            Row::Session(id(1)),
            folder(2),
            Row::Session(id(2)),
            folder(3),
            Row::Session(id(3)),
            folder(4),
            Row::Session(id(4)),
        ]
    );
    // Only a worker that runs makes a session asking: it is gathered at
    // the top, and nothing else moves.
    assert!(!desk.rows().contains(&Row::Waiting(id(3))));
    followed(&mut desk, 2);
    followed(&mut desk, 3);
    assert_eq!(desk.rows()[0], Row::Waiting(id(3)));
    assert_eq!(settled(&desk), before);
    // Something said in an idle session moves nothing either.
    desk.update(
        Update::Said {
            session: id(1),
            generation: 0,
            body: Box::new(LiveBody::Event(Persisted {
                created_seq: Seq(1),
                updated_seq: Seq(1),
                event: message("m", Role::Agent, "hi"),
            })),
        },
        UnixMillis(50),
    );
    assert_eq!(settled(&desk), before);
}

#[test]
fn a_run_member_says_its_run_and_which_sample_it_is() {
    let mut desk = fresh();
    let mut member = origin(1);
    member.run = Some(RunMember {
        run: RunId([0xab; 16]),
        ordinal: 1,
    });
    desk.update(
        Update::Loaded(Box::new(Loaded::new(member, Vec::new(), UnixMillis(1)))),
        UnixMillis(0),
    );
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(0));
    let rows = screen(&desk, 100, 12);
    // Cut, the title gives way to what tells it apart.
    assert!(shows(&rows, "· (unti… · run abab/2"), "{rows:#?}");
    // A session of no run says nothing of runs.
    assert_eq!(
        rows.iter().filter(|r| r.contains("run ")).count(),
        1,
        "{rows:#?}"
    );
}

/// One frame as the desktop's loop draws it: the view reports how the
/// timeline's cursor item lay, for the keys after it.
fn frame(desk: &mut Desk, painter: &mut Painter) -> Vec<String> {
    sized_frame(desk, painter, 80, 16)
}

fn sized_frame(desk: &mut Desk, painter: &mut Painter, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| desktop_tui::view::draw(f, desk, painter))
        .unwrap();
    desk.laid_out(
        &painter.readings,
        &painter.decisions,
        &painter.painted,
        painter.offered.clone(),
        &painter.patches,
        painter.panes_area,
    );
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect()
        })
        .collect()
}

#[test]
fn an_item_taller_than_the_pane_scrolls_inside_by_pages() {
    let mut desk = fresh();
    let long = (1..=60)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    desk.update(
        loaded(
            1,
            5,
            vec![
                message("m1", Role::User, "show me"),
                message("m2", Role::Agent, &long),
                message("m3", Role::User, "thanks"),
            ],
        ),
        UnixMillis(5),
    );
    let mut painter = Painter::default();
    desk.focus = Focus::Timeline;
    frame(&mut desk, &mut painter);
    desk.key(key(KeyCode::Up));
    let rows = frame(&mut desk, &mut painter);
    assert!(shows(&rows, "line 1"), "its top: {rows:#?}");
    assert!(shows(&rows, "End to follow"), "{rows:#?}");
    // Paging goes through it row by row, the middle included.
    let mut met = std::collections::BTreeSet::new();
    let mut rows = rows;
    for _ in 0..40 {
        for n in 1..=60 {
            if rows.iter().any(|r| {
                r.contains(&format!("line {n} ")) || r.trim_end().ends_with(&format!("line {n}"))
            }) {
                met.insert(n);
            }
        }
        if desk.sessions[&id(1)].reading.following() {
            break;
        }
        desk.key(key(KeyCode::PageDown));
        rows = frame(&mut desk, &mut painter);
    }
    assert_eq!(met.len(), 60, "every line showed: {met:?}");
    // Paged to the end, it follows the newest again.
    assert!(desk.sessions[&id(1)].reading.following());
    // A page back from the end, two rows kept: the row at the top before
    // is at the bottom now, and the reader stays there.
    let end = frame(&mut desk, &mut painter);
    assert!(shows(&end, "line 57"), "{end:#?}");
    desk.key(key(KeyCode::PageUp));
    let rows = frame(&mut desk, &mut painter);
    assert!(
        shows(&rows, "line 54") && shows(&rows, "line 57"),
        "{rows:#?}"
    );
    assert!(!shows(&rows, "line 58"), "{rows:#?}");
    assert!(!desk.sessions[&id(1)].reading.following());
    // A half page back keeps most of what showed.
    desk.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let after = frame(&mut desk, &mut painter);
    assert!(
        shows(&after, "line 53") && shows(&after, "line 55"),
        "{after:#?}"
    );
    assert!(!shows(&after, "line 57"), "{after:#?}");
}

/// A turn that ended as asked shows nothing and is never under the
/// cursor, so nothing empty is copied; one cut short says how.
#[test]
fn only_what_shows_is_under_the_cursor() {
    let ended = |turn: u32, stop: Option<core_schema::event::StopReason>| Event::TurnEnded {
        turn: TurnId(turn),
        stop,
        at: UnixMillis(9),
        elapsed_ms: None,
    };
    let mut desk = one(vec![
        message("m1", Role::User, "first"),
        message("m2", Role::Agent, "the answer"),
        ended(1, Some(core_schema::event::StopReason::EndTurn)),
    ]);
    desk.focus = Focus::Timeline;
    let mut painter = Painter::default();
    frame(&mut desk, &mut painter);
    assert_eq!(
        desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy("the answer".to_owned())]
    );
    desk.key(key(KeyCode::Up));
    assert_eq!(desk.sessions[&id(1)].reading.cursor, Some(named("m1")));

    let mut desk = one(vec![
        message("m1", Role::User, "go"),
        ended(1, Some(core_schema::event::StopReason::Cancelled)),
    ]);
    let rows = frame(&mut desk, &mut Painter::default());
    assert!(shows(&rows, "─ stopped"), "{rows:#?}");
}

/// y copies an item's text and says it only asked the terminal; Y copies
/// every block; w saves; nothing is copied empty or too long to carry.
#[test]
fn copies_say_what_they_did() {
    use core_schema::event::{Block, BlockContent, ResourceLink};
    let mut mixed = message("m1", Role::Agent, "see the file");
    if let Event::MessageUpsert(m) = &mut mixed {
        m.blocks.push(Block {
            id: BlockId(1),
            content: BlockContent::ResourceLink(ResourceLink {
                uri: "file:///src/lib.rs".to_owned(),
                name: "lib.rs".to_owned(),
                title: None,
                description: None,
                mime: None,
                size: None,
            }),
        });
    }
    let mut desk = one(vec![mixed]);
    desk.focus = Focus::Timeline;
    frame(&mut desk, &mut Painter::default());
    assert_eq!(
        desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy("see the file".to_owned())]
    );
    assert!(
        desk.note
            .as_deref()
            .is_some_and(|n| n.starts_with("Asked the terminal to copy 12"))
    );
    let rows = frame(&mut desk, &mut Painter::default());
    assert!(shows(&rows, "Asked the terminal"), "{rows:#?}");
    assert_eq!(
        desk.key(key(KeyCode::Char('Y'))),
        [Effect::Copy(
            "see the file\n\nfile:///src/lib.rs".to_owned()
        )]
    );
    assert_eq!(
        desk.key(key(KeyCode::Char('w'))),
        [Effect::Save(
            "see the file\n\nfile:///src/lib.rs".to_owned()
        )]
    );
    desk.saved(Ok("/data/desktop/saved/1.md".to_owned()));
    assert_eq!(
        desk.note.as_deref(),
        Some("Saved to /data/desktop/saved/1.md")
    );
    // Any other key: the note goes.
    desk.key(key(KeyCode::Up));
    assert_eq!(desk.note, None);

    let huge = "x".repeat(desktop_tui::model::COPY_MOST + 1);
    let mut desk = one(vec![message("m1", Role::Agent, &huge)]);
    desk.focus = Focus::Timeline;
    frame(&mut desk, &mut Painter::default());
    assert_eq!(desk.key(key(KeyCode::Char('y'))), NONE);
    assert!(
        desk.note
            .as_deref()
            .is_some_and(|n| n.contains("w saves it"))
    );
}

/// Away from the newest, what streams in moves nothing; it is counted,
/// and End follows again.
#[test]
fn a_reader_away_from_the_newest_stays_where_they_read() {
    let lines = (1..=30)
        .map(|n| format!("para {n}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut desk = one(vec![
        message("m1", Role::User, "go"),
        message("m2", Role::Agent, &lines),
    ]);
    desk.focus = Focus::Timeline;
    let mut painter = Painter::default();
    frame(&mut desk, &mut painter);
    desk.key(key(KeyCode::PageUp));
    desk.key(key(KeyCode::PageUp));
    let before = frame(&mut desk, &mut painter);
    let said = |desk: &mut Desk, id: &str, seq: u64| {
        desk.update(
            Update::Said {
                session: crate::id(1),
                generation: 1,
                body: Box::new(LiveBody::Event(Persisted {
                    created_seq: Seq(seq),
                    updated_seq: Seq(seq),
                    event: message(id, Role::Agent, "more news"),
                })),
            },
            UnixMillis(20),
        );
    };
    said(&mut desk, "m3", 50);
    said(&mut desk, "m4", 51);
    let after = frame(&mut desk, &mut painter);
    let timeline = |rows: &[String]| -> Vec<String> {
        rows.iter()
            .take(10)
            .map(|r| r.chars().skip(24).collect())
            .collect()
    };
    assert_eq!(
        timeline(&after)[1..9],
        timeline(&before)[1..9],
        "{after:#?}"
    );
    assert!(shows(&after, "2 new · End to follow"), "{after:#?}");
    desk.key(key(KeyCode::End));
    let rows = frame(&mut desk, &mut painter);
    assert!(shows(&rows, "more news"), "{rows:#?}");
    assert!(desk.sessions[&id(1)].reading.following());
}

#[test]
fn paging_up_while_following_starts_from_the_newest_bottom() {
    let mut desk = fresh();
    let long = (1..=60)
        .map(|n| format!("row {n}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    desk.update(
        loaded(
            1,
            5,
            vec![
                message("m1", Role::User, "go"),
                message("m2", Role::Agent, &long),
            ],
        ),
        UnixMillis(5),
    );
    let mut painter = Painter::default();
    desk.focus = Focus::Timeline;
    let rows = frame(&mut desk, &mut painter);
    assert!(shows(&rows, "row 60"), "following: {rows:#?}");
    desk.key(key(KeyCode::PageUp));
    let rows = frame(&mut desk, &mut painter);
    assert_eq!(
        desk.sessions[&id(1)].reading.cursor,
        Some(named("m2")),
        "still the newest item"
    );
    assert!(
        !shows(&rows, "row 60") && shows(&rows, "row 55"),
        "{rows:#?}"
    );
}

#[test]
fn tool_calls_unfold_and_copy_as_what_they_are() {
    let mut desk = fresh();
    desk.update(
        loaded(1, 5, vec![message("m1", Role::User, "fix it"), tool()]),
        UnixMillis(5),
    );
    let rows = screen(&desk, 80, 24);
    assert!(shows(&rows, "› fix it"), "{rows:#?}");
    assert!(shows(&rows, "Edit main.rs"), "{rows:#?}");
    assert!(!shows(&rows, "the whole new file"), "folded: {rows:#?}");

    desk.focus = Focus::Timeline;
    // The cursor starts on the newest item: the tool call.
    desk.key(key(KeyCode::Enter));
    let rows = screen(&desk, 80, 24);
    assert!(shows(&rows, "the whole new file"), "unfolded: {rows:#?}");
    assert_eq!(
        desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy(
            "Edit main.rs\n\nthe whole new file".to_owned()
        )]
    );
    desk.key(key(KeyCode::Up));
    assert_eq!(
        desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy("fix it".to_owned())]
    );
}

#[test]
fn live_text_out_of_step_is_followed_afresh() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.update(live(1, 1), UnixMillis(5));
    let delta = |offset: u32, text: &str| Update::Said {
        session: id(1),
        generation: 1,
        body: Box::new(LiveBody::Delta(LiveDelta {
            message_id: MessageId("m".to_owned()),
            block_id: BlockId(0),
            kind: LiveBlockKind::Text,
            byte_offset: offset,
            text: text.to_owned(),
        })),
    };
    assert_eq!(desk.update(delta(0, "Hel"), UnixMillis(6)), NONE);
    assert_eq!(desk.update(delta(3, "lo"), UnixMillis(7)), NONE);
    assert!(shows(&screen(&desk, 80, 24), "Hello"));
    // A delta that skips ahead cannot apply.
    assert_eq!(
        desk.update(delta(9, "!"), UnixMillis(8)),
        [Effect::Resync(id(1))]
    );
}

#[test]
fn long_wide_text_wraps_inside_the_timeline() {
    let mut desk = fresh();
    let long = "这是一段很长的中文回答，".repeat(6);
    desk.update(
        loaded(1, 5, vec![message("m1", Role::Agent, &long)]),
        UnixMillis(5),
    );
    let rows = screen(&desk, 70, 20);
    // Every character is drawn, across several rows, none cut at the edge.
    let drawn: String = rows.concat().chars().filter(|c| *c == '这').collect();
    assert_eq!(drawn.chars().count(), 6, "{rows:#?}");
}

fn press(desk: &mut Desk, code: KeyCode) -> Vec<Effect> {
    desk.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn hit(session: u8, message: &str, snippet: &str) -> core_ports::SearchHit {
    core_ports::SearchHit {
        session: id(session),
        message: MessageId(message.to_owned()),
        snippet: snippet.to_owned(),
    }
}

#[test]
fn a_search_finds_a_message_and_opens_it_in_its_session() {
    let mut desk = fresh();
    let now = UnixMillis(10);
    desk.update(
        loaded(
            1,
            5,
            vec![
                message("u1", Role::User, "where is the parser"),
                message("a1", Role::Agent, "in src/parse.rs"),
                message("u2", Role::User, "thanks"),
            ],
        ),
        now,
    );
    desk.update(loaded(2, 6, vec![asking()]), now);
    desk.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert_eq!(desk.focus, Focus::Search);
    let base = desk.search.as_ref().unwrap().asked;
    // Every change asks again; digits are the query's, not a decision.
    assert_eq!(
        press(&mut desk, KeyCode::Char('1')),
        [Effect::Search {
            asked: base + 1,
            query: "1".to_owned()
        }]
    );
    press(&mut desk, KeyCode::Backspace);
    assert_eq!(desk.search.as_ref().unwrap().asked, base + 2);
    let mut asked = base + 2;
    for c in "parse".chars() {
        asked += 1;
        assert_eq!(
            press(&mut desk, KeyCode::Char(c)),
            [Effect::Search {
                asked,
                query: "parse"
                    .chars()
                    .take(usize::try_from(asked - base - 2).unwrap())
                    .collect()
            }]
        );
    }
    // An answer to an older query is dropped.
    desk.found(asked - 1, Ok(vec![hit(2, "x", "stale")]));
    let hits = desk.search.as_ref().unwrap().hits();
    assert!(!hits.iter().any(|h| h.snippet == "stale"), "{hits:?}");
    desk.found(
        asked,
        Ok(vec![
            hit(1, "u1", "where is the parser"),
            hit(1, "a1", "in src/parse.rs"),
        ]),
    );
    let shown = screen(&desk, 90, 12).join("\n");
    assert!(shown.contains("2 found"), "{shown}");
    assert!(shown.contains("in src/parse.rs"), "{shown}");
    press(&mut desk, KeyCode::Down);
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
    assert_eq!(desk.search, None);
    assert_eq!(desk.focus, Focus::Timeline);
    assert_eq!(desk.selected(), Some(id(1)));
    let tab = desk.conversation().unwrap();
    assert_eq!(tab.reading.cursor, Some(named("a1")));
}

#[test]
fn a_search_without_an_index_says_why_and_esc_closes_it() {
    let mut desk = fresh();
    desk.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    press(&mut desk, KeyCode::Char('x'));
    let asked = desk.search.as_ref().unwrap().asked;
    desk.found(
        asked,
        Err("No search index yet: collied builds it.".to_owned()),
    );
    let screen = screen(&desk, 80, 10).join("\n");
    assert!(screen.contains("No search index yet"), "{screen}");
    assert_eq!(press(&mut desk, KeyCode::Esc), NONE);
    assert_eq!((desk.search.is_none(), desk.focus), (true, Focus::Sidebar));
}

#[test]
fn a_refused_prompt_goes_back_into_the_input() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "first");
    let first = send(&mut desk, key(KeyCode::Enter));
    typed(&mut desk, "second");
    desk.unsent(id(1), submission(&first), "the worker refused", false);
    // Sent again as it was, with what was typed since after it.
    let (_, _, sent) = prompted(&send(&mut desk, key(KeyCode::Enter)));
    assert_eq!(sent, draft("first\nsecond"));
    let rows = screen(&desk, 80, 24);
    assert!(shows(&rows, "not sent"), "{rows:#?}");
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn changed(path: &str, lines: (u64, u64)) -> FileChange {
    FileChange {
        path: path.to_owned(),
        from: None,
        kind: ChangeKind::Modified,
        entry: Entry::File,
        was: None,
        lines: Some(lines),
    }
}

/// A session in no repository has no changes; one in a worktree lists its
/// files, and the patch of the one under the cursor follows it.
#[test]
fn a_sessions_changes_list_beside_the_patch_under_the_cursor() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    assert_eq!(prefixed(&mut desk, 'g'), NONE);
    assert!(
        desk.troubles
            .last()
            .is_some_and(|t| t.text.contains("no repository"))
    );

    let mut worktree = origin(2);
    worktree.workspace.mode = WorkspaceMode::Worktree;
    worktree.workspace.base = Some("1a2b3c4d".to_owned());
    desk.update(
        Update::Loaded(Box::new(Loaded::new(worktree, Vec::new(), UnixMillis(9)))),
        UnixMillis(9),
    );
    desk.panes.show(Leaf::Conversation(id(2)));
    let source = ChangesSource {
        dir: "/src/app2".to_owned(),
        base: "1a2b3c4d".to_owned(),
        landed: None,
    };
    let listing = prefixed(&mut desk, 'g');
    let [
        Effect::ListChanges {
            asked,
            source: asked_of,
        },
    ] = listing.as_slice()
    else {
        panic!("{listing:?}");
    };
    assert_eq!(asked_of, &source);
    assert_eq!(desk.focus, Focus::Changes);

    let files = vec![changed("src/lib.rs", (2, 1)), changed("README.md", (1, 0))];
    let first = desk.listed(*asked, Ok(("tree1".to_owned(), files)));
    let [
        Effect::ReadPatch {
            asked, at, path, ..
        },
    ] = first.as_slice()
    else {
        panic!("{first:?}");
    };
    assert_eq!((at.as_str(), path.as_str()), ("tree1", "src/lib.rs"));
    let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more\n";
    desk.patched(*asked, Ok((patch.to_owned(), false)));
    let rows = screen(&desk, 120, 20);
    assert!(shows(&rows, "2 files +3 −1 since 1a2b3c4"), "{rows:#?}");
    assert!(shows(&rows, "more"), "{rows:#?}");

    // Down a file: its patch is asked for, an answer to the last dropped.
    let next = desk.key(key(KeyCode::Down));
    let [Effect::ReadPatch { path, .. }] = next.as_slice() else {
        panic!("{next:?}");
    };
    assert_eq!(path, "README.md");
    desk.patched(*asked, Ok(("late".to_owned(), false)));
    assert!(!shows(&screen(&desk, 120, 20), "late"));

    // Closed, its pane goes, and the session beside it has the keys.
    assert_eq!(desk.key(key(KeyCode::Esc)), NONE);
    assert_eq!(
        (
            desk.focus,
            desk.changes.is_empty(),
            desk.panes.visible().len()
        ),
        (Focus::Timeline, true, 1)
    );
}

/// Every row of a patch can be paged to, however long its lines and
/// however narrow the pane; a wider pane keeps the same line at the top.
#[test]
fn every_row_of_a_patch_can_be_reached() {
    let mut desk = fresh();
    let mut worktree = origin(2);
    worktree.workspace.mode = WorkspaceMode::Worktree;
    worktree.workspace.base = Some("1a2b3c4d".to_owned());
    desk.update(
        Update::Loaded(Box::new(Loaded::new(worktree, Vec::new(), UnixMillis(9)))),
        UnixMillis(9),
    );
    desk.panes.show(Leaf::Conversation(id(2)));
    let listing = prefixed(&mut desk, 'g');
    let [Effect::ListChanges { asked, .. }] = listing.as_slice() else {
        panic!("{listing:?}");
    };
    let first = desk.listed(*asked, Ok(("t".to_owned(), vec![changed("a.txt", (3, 0))])));
    let [Effect::ReadPatch { asked, .. }] = first.as_slice() else {
        panic!("{first:?}");
    };
    // One line far wider than the pane, then one with a mark at its end.
    let long = format!("{}TAIL", "x".repeat(2_000));
    let patch =
        format!("--- a/a.txt\n+++ b/a.txt\n@@ -0,0 +1,3 @@\n+{long}\n+middle\n+the-very-end\n");
    desk.patched(*asked, Ok((patch, false)));
    let mut painter = Painter::default();
    let rows = sized_frame(&mut desk, &mut painter, 60, 12);
    assert!(!shows(&rows, "the-very-end"), "{rows:#?}");
    // Paged down until it stops moving: the end shows.
    let top = |desk: &Desk| {
        desk.changes
            .values()
            .next()
            .and_then(|c| c.patch.as_ref())
            .map(|p| p.top)
    };
    let mut last = Vec::new();
    for _ in 0..1_000 {
        let before = top(&desk);
        desk.key(key(KeyCode::PageDown));
        last = sized_frame(&mut desk, &mut painter, 60, 12);
        if top(&desk) == before {
            break;
        }
    }
    assert!(shows(&last, "the-very-end"), "{last:#?}");
    assert!(shows(&last, "TAIL") || shows(&last, "middle"), "{last:#?}");
    // Back to the top, one row down into the long line: wider, that
    // line is still at the top.
    desk.key(key(KeyCode::Home));
    desk.key(key(KeyCode::Char('J')));
    desk.key(key(KeyCode::Char('J')));
    sized_frame(&mut desk, &mut painter, 60, 12);
    let wide = sized_frame(&mut desk, &mut painter, 100, 12);
    assert!(shows(&wide, "xxxx"), "{wide:#?}");
    assert!(!shows(&wide, "a.txt  +"), "{wide:#?}");
}

/// Open changes follow their session: landed elsewhere, they are read
/// from what landed; discarded, they say so; deleted, they say so, and
/// nothing asked before is taken.
#[test]
fn open_changes_follow_their_session() {
    use core_schema::collab::WorkspaceSource;
    use core_schema::event::{Closed, StateField};
    let worktree = || {
        let mut o = origin(2);
        o.workspace.mode = WorkspaceMode::Worktree;
        o.workspace.base = Some("1a2b3c4d".to_owned());
        o.workspace.source = Some(WorkspaceSource {
            repo: "/src/repo".to_owned(),
            branch: Some("main".to_owned()),
        });
        o
    };
    let reloaded = |closed: Option<Closed>| {
        Update::Loaded(Box::new(Loaded::new(
            worktree(),
            log(closed
                .map(|c| Event::StateUpdate(StateField::Closed(c)))
                .into_iter()
                .collect()),
            UnixMillis(9),
        )))
    };
    let mut desk = fresh();
    desk.update(reloaded(None), UnixMillis(9));
    desk.panes.show(Leaf::Conversation(id(2)));
    let listing = prefixed(&mut desk, 'g');
    let [Effect::ListChanges { asked: first, .. }] = listing.as_slice() else {
        panic!("{listing:?}");
    };
    let first = *first;

    // Landed: listed again, from the repository at what landed.
    let landed = desk.update(
        reloaded(Some(Closed::Landed {
            commit: "c0ffee".to_owned(),
            into: "main".to_owned(),
        })),
        UnixMillis(10),
    );
    let [Effect::ListChanges { asked, source }] = landed.as_slice() else {
        panic!("{landed:?}");
    };
    assert_eq!(
        (source.dir.as_str(), source.landed.as_deref()),
        ("/src/repo", Some("c0ffee"))
    );
    // The answer to the first listing is not taken.
    assert_eq!(
        desk.listed(first, Ok(("old".to_owned(), vec![changed("x", (1, 0))]))),
        NONE
    );
    assert!(matches!(desk.changes[&id(2)].listing, Listing::Asking));
    let asked = *asked;

    // Discarded: it says so and asks nothing, even when listed again.
    desk.update(
        reloaded(Some(Closed::Discarded { kept: None })),
        UnixMillis(11),
    );
    assert!(
        matches!(&desk.changes[&id(2)].listing, Listing::Gone(why) if why.contains("discarded"))
    );
    assert_eq!(desk.listed(asked, Ok(("t".to_owned(), Vec::new()))), NONE);
    assert_eq!(desk.key(key(KeyCode::Char('r'))), NONE);
    let rows = screen(&desk, 120, 20);
    assert!(shows(&rows, "discarded"), "{rows:#?}");

    // Deleted while shown: the pane says so.
    desk.update(reloaded(None), UnixMillis(12));
    desk.update(Update::Removed(id(2)), UnixMillis(13));
    assert!(matches!(&desk.changes[&id(2)].listing, Listing::Gone(why) if why.contains("deleted")));
}

/// An `@` where a word starts asks for the session's files; Conversation picks the
/// one under the cursor into the editor, and the prompt sent carries it
/// in its place.
#[test]
fn a_picked_file_goes_with_the_prompt() {
    use core_schema::event::BlockContent;
    use core_schema::prompt::{FileRef, Part};

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
    let mut desk = fresh();
    let mut loaded = loaded(1, 5, Vec::new());
    if let Update::Loaded(l) = &mut loaded {
        l.origin.workspace.path = dir.path().to_str().unwrap().to_owned();
    }
    desk.update(loaded, UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "see a@b ");
    assert!(desk.picker.is_none(), "an address is no query");
    typed(&mut desk, "@l");
    let effects = desk.key(key(KeyCode::Char('i')));
    let [
        Effect::FindFiles {
            asked,
            roots,
            query,
        },
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    assert_eq!(query, "li");
    let finder = host_files::Finder::new();
    let found = finder.find(roots, query, 10);
    desk.files(*asked, host_files::labels(roots), found);
    let rows = screen(&desk, 80, 24);
    assert!(shows(&rows, "lib.rs  src"), "{rows:#?}");
    assert_eq!(desk.key(key(KeyCode::Tab)), NONE);
    assert!(desk.picker.is_none());
    assert_eq!(
        desk.conversation().unwrap().input.text(),
        "see a@b @src/lib.rs "
    );
    typed(&mut desk, "now");
    let sent = send(&mut desk, key(KeyCode::Enter));
    let [Effect::Prompt { draft, .. }] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    assert_eq!(
        draft.parts(),
        [
            Part::Block(BlockContent::Text("see a@b ".to_owned())),
            Part::Mention(FileRef::Workspace {
                root: 0,
                path: "src/lib.rs".to_owned()
            }),
            Part::Block(BlockContent::Text(" now".to_owned())),
        ]
    );
}

/// Enter and Tab pick only the file the last frame showed under the
/// cursor, for what is typed now.
#[test]
fn only_a_file_shown_is_picked() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), "").unwrap();
    std::fs::write(dir.path().join("list.rs"), "").unwrap();
    let mut desk = fresh();
    let mut loaded = loaded(1, 5, Vec::new());
    if let Update::Loaded(l) = &mut loaded {
        l.origin.workspace.path = dir.path().to_str().unwrap().to_owned();
    }
    desk.update(loaded, UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "@l");
    let effects = desk.key(key(KeyCode::Char('i')));
    let [
        Effect::FindFiles {
            asked,
            roots,
            query,
        },
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    let found = host_files::Finder::new().find(roots, query, 10);
    desk.files(*asked, host_files::labels(roots), found);
    let mut painter = Painter::default();
    // Not drawn yet: nothing is picked.
    sized_frame(&mut desk, &mut painter, 80, 24);
    desk.key(key(KeyCode::Down));
    assert_eq!(desk.key(key(KeyCode::Tab)), NONE);
    assert!(desk.picker.is_some(), "the cursor moved since the frame");
    // Too small to show the editor: nothing is picked.
    sized_frame(&mut desk, &mut painter, 20, 4);
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    assert!(desk.picker.is_some());
    // Shown: picked.
    sized_frame(&mut desk, &mut painter, 80, 24);
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    assert!(desk.picker.is_none());
    assert!(
        desk.conversation().unwrap().input.text().starts_with('@'),
        "{}",
        desk.conversation().unwrap().input.text()
    );
}

/// Esc closes the picker for the query typed, which goes on as text.
#[test]
fn a_closed_picker_stays_closed_for_its_query() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "@x");
    assert!(desk.picker.is_some());
    assert_eq!(desk.key(key(KeyCode::Esc)), NONE);
    assert_eq!(desk.focus, Focus::Input);
    typed(&mut desk, "y");
    assert!(desk.picker.is_none());
    typed(&mut desk, " @");
    assert!(desk.picker.is_some(), "a new @ opens it again");
}

/// A terminal not drawn asks for no size, as it cannot have none.
#[test]
fn a_pane_with_no_cells_asks_for_no_size() {
    use desktop_tui::shells::News;
    let mut desk = fresh();
    desk.terms_news(News::Listed(vec![term(1)]));
    desk.panes.show(Leaf::Terminal(core_schema::ids::TermId(1)));
    desk.settle();
    assert!(desk.watched().contains_key(&core_schema::ids::TermId(1)));
    // Too narrow for both, the sidebar has the screen while it has the
    // keys.
    let mut painter = Painter::default();
    let mut terminal = Terminal::new(TestBackend::new(32, 14)).unwrap();
    terminal
        .draw(|frame| desktop_tui::view::draw(frame, &desk, &mut painter))
        .unwrap();
    assert!(painter.shell_sizes.is_empty());
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal
        .draw(|frame| desktop_tui::view::draw(frame, &desk, &mut painter))
        .unwrap();
    assert!(
        painter.shell_sizes[&core_schema::ids::TermId(1)].0 > 0
            && painter.shell_sizes[&core_schema::ids::TermId(1)].1 > 0
    );
}

fn term(n: u32) -> core_ports::TermInfo {
    core_ports::TermInfo {
        id: core_schema::ids::TermId(n),
        created_ms: 1_700_000_000_000 + u64::from(n),
        name: None,
        argv: Vec::new(),
        cwd: "/work".into(),
        title: format!("sh{n}"),
        labels: std::collections::BTreeMap::new(),
        cols: 80,
        rows: 24,
        status: None,
        state: core_ports::TermState::Live,
        pid: None,
        foreground: None,
    }
}

/// The keys on the sidebar, its cursor on session 1.
fn from_sidebar(desk: &mut Desk) {
    desk.focus = Focus::Sidebar;
    desk.side = Some(Row::Session(id(1)));
}

/// One session, caught up with its worker.
fn one(events: Vec<Event>) -> Desk {
    let mut desk = fresh();
    desk.update(loaded(1, 1, events), UnixMillis(1));
    desk.update(live(1, 1), UnixMillis(2));
    desk.update(
        Update::CaughtUp {
            session: id(1),
            generation: 1,
        },
        UnixMillis(2),
    );
    desk
}

#[test]
fn a_shell_that_starts_after_the_user_left_never_takes_their_keys() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    // In the folder of the session under the sidebar's cursor, beside it
    // (on its pane, t is the session's own shell).
    from_sidebar(&mut desk);
    assert_eq!(
        prefixed(&mut desk, 't'),
        [Effect::RunShell {
            cwd: Some("/src/app1".to_owned()),
            argv: Vec::new()
        }]
    );
    assert_eq!(desk.panes.visible().len(), 2);
    assert_eq!(desk.focus, Focus::Blank);
    // Asked twice, it starts once.
    assert_eq!(prefixed(&mut desk, 't'), NONE);
    // Gone to the conversation before it started.
    prefixed(&mut desk, 'h');
    assert_eq!(desk.focus, Focus::Timeline);
    assert_eq!(desk.terms_news(News::Started(term(1))), NONE);
    assert_eq!(desk.focus, Focus::Timeline);
    // It shows where it was asked for, and has not the keys.
    assert!(desk.panes.is_visible(Leaf::Terminal(TermId(1))));
    assert_eq!(press(&mut desk, KeyCode::Char('x')), NONE);
    assert_eq!(desk.terms.len(), 1);
}

#[test]
fn keys_reach_a_shell_only_once_its_screen_is_in() {
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    from_sidebar(&mut desk);
    prefixed(&mut desk, 't');
    assert_eq!(desk.terms_news(News::Started(term(1))), NONE);
    assert_eq!(desk.focus, Focus::Shell);
    assert!(desk.watched().contains_key(&core_schema::ids::TermId(1)));
    assert!(!desk.shell_ready());
    assert_eq!(press(&mut desk, KeyCode::Char('x')), NONE);
    assert_eq!(desk.paste("text"), NONE);
}

/// Terminal `n` with `labels`.
fn labelled(n: u32, labels: std::collections::BTreeMap<String, String>) -> core_ports::TermInfo {
    core_ports::TermInfo { labels, ..term(n) }
}

#[test]
fn a_sessions_shells_sit_under_it_and_another_roots_never_show() {
    use core_ports::labels;
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.root = "/data".into();
    desk.terms_news(News::Listed(vec![
        labelled(1, labels::companion("/data", id(1), "c")),
        labelled(2, labels::by_hand("/data", "h")),
        labelled(3, labels::companion("/elsewhere", id(1), "x")),
        term(4),
        // A session not on this desk: shown where it runs.
        labelled(5, labels::companion("/data", id(9), "z")),
    ]));
    assert_eq!(
        desk.rows(),
        [
            Row::Folder("/src/app1".to_owned()),
            Row::Session(id(1)),
            Row::Term(TermId(1)),
            Row::Folder("/work".to_owned()),
            Row::Term(TermId(2)),
            Row::Term(TermId(4)),
            Row::Term(TermId(5)),
        ]
    );
    // Labelled away from this root since: gone from the desk.
    desk.terms_news(News::Changed(labelled(
        2,
        labels::by_hand("/elsewhere", "h"),
    )));
    assert!(!desk.rows().contains(&Row::Term(TermId(2))));
    desk.terms_news(News::Changed(labelled(
        6,
        labels::by_hand("/elsewhere", "y"),
    )));
    assert!(!desk.rows().contains(&Row::Term(TermId(6))));
}

#[test]
fn a_restored_pane_never_shows_another_terminal_holding_its_number() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.terms_news(News::Listed(vec![term(1), term(2)]));
    for n in 1..=2 {
        desk.panes.show(Leaf::Terminal(TermId(n)));
        desk.panes.split(desktop_tui::layout::Split::Columns);
    }
    let kept = desk.kept();
    assert_eq!(
        kept.layout.as_ref().unwrap().shells,
        [
            (TermId(1), term(1).created_ms),
            (TermId(2), term(2).created_ms),
        ]
    );
    // hc started again: 1 is the same terminal, 2 another one made since.
    let mut again = one(Vec::new());
    again.restore(kept);
    assert_eq!(again.kept().layout.unwrap().shells.len(), 2);
    again.terms_news(News::Listed(vec![
        term(1),
        core_ports::TermInfo {
            created_ms: term(2).created_ms + 1,
            ..term(2)
        },
    ]));
    let shown: Vec<Leaf> = again.panes.leaves.values().copied().collect();
    assert!(shown.contains(&Leaf::Terminal(TermId(1))));
    assert!(!shown.contains(&Leaf::Terminal(TermId(2))));
    assert!(!again.watched().contains_key(&TermId(2)));
}

#[test]
fn the_terminal_under_the_cursor_stays_under_it() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    prefixed(&mut desk, 's');
    desk.terms_news(News::Listed(vec![term(2), term(3)]));
    // The session's folder, then the shells' own.
    assert_eq!(
        desk.rows(),
        [
            Row::Folder("/src/app1".to_owned()),
            Row::Session(id(1)),
            Row::Folder("/work".to_owned()),
            Row::Term(TermId(2)),
            Row::Term(TermId(3)),
        ]
    );
    for _ in 0..3 {
        press(&mut desk, KeyCode::Down);
    }
    desk.terms_news(News::Changed(term(1)));
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(3)));
    assert_eq!(desk.focus, Focus::Shell);
    // Gone from under the cursor: Enter opens nothing in its place.
    let mut desk = one(Vec::new());
    prefixed(&mut desk, 's');
    desk.terms_news(News::Listed(vec![term(2), term(3)]));
    for _ in 0..3 {
        press(&mut desk, KeyCode::Down);
    }
    desk.terms_news(News::Removed(TermId(3)));
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(id(1)));
    assert_eq!(desk.focus, Focus::Sidebar);
    press(&mut desk, KeyCode::Up);
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(2)));
}

#[test]
fn a_paste_goes_only_into_an_editor_that_shows() {
    let mut desk = one(Vec::new());
    // The session chosen first has the keys.
    assert_eq!(desk.focus, Focus::Timeline);
    prefixed(&mut desk, 's');
    assert_eq!(desk.paste("for the sidebar"), NONE);
    assert_eq!(desk.conversation().unwrap().input.text(), "");
    desk.focus = Focus::Timeline;
    desk.paste("for the agent");
    assert_eq!(desk.focus, Focus::Input);
    assert_eq!(desk.conversation().unwrap().input.text(), "for the agent");
}

#[test]
fn a_session_deleted_elsewhere_keeps_its_text_and_never_passes_it_on() {
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.panes.show(Leaf::Conversation(id(1)));
    desk.focus = Focus::Input;
    typed(&mut desk, "only for one");
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    typed(&mut desk, ", still");
    assert_eq!(desk.selected(), Some(id(1)));
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Copy("only for one, still".to_owned())]
    );
    assert!(desk.conversation().unwrap().gone);
    // An empty one goes; its pane says so, and keys go to no other.
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.panes.show(Leaf::Conversation(id(1)));
    desk.focus = Focus::Input;
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    assert_eq!(desk.focus, Focus::Timeline);
    assert!(desk.conversation().is_none());
    typed(&mut desk, "x");
    assert_eq!(desk.sessions[&id(2)].input.text(), "");
    assert!(shows(&screen(&desk, 100, 20), "no longer on this host"));
}

#[test]
fn text_refused_after_its_session_went_is_kept_apart_until_let_go() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "lost?");
    let went = send(&mut desk, key(KeyCode::Enter));
    let lost = submission(&went);
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    let apart = vec![(
        id(1),
        Typed {
            draft: Draft::default(),
            sending: vec![lost.clone()],
        },
    )];
    assert_eq!(desk.kept().orphans, apart);
    assert_eq!(desk.unsent(id(1), lost.clone(), "no worker", false), NONE);
    assert_eq!(desk.kept().orphans, apart, "kept once");
    // Let go, a late answer brings nothing back.
    desk.run(desktop_tui::commands::Command::ForgetOrphans);
    assert_eq!(desk.unsent(id(1), lost, "no worker", true), NONE);
    assert_eq!(desk.kept().orphans, []);
}

#[test]
fn what_is_typed_for_a_deleted_session_is_kept_apart_with_the_rest() {
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.panes.show(Leaf::Conversation(id(1)));
    desk.focus = Focus::Input;
    typed(&mut desk, "half a thought");
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    assert!(desk.has_orphans());
    assert_eq!(desk.orphans_text(), "half a thought");
    // Kept once: apart, not as the session's.
    let kept = desk.kept();
    assert_eq!(kept.sessions, []);
    assert_eq!(kept.orphans.len(), 1);
    assert_eq!(kept.orphans[0].1.draft.text, "half a thought");
    desk.run(desktop_tui::commands::Command::ForgetOrphans);
    assert!(!desk.has_orphans());
    assert_eq!(desk.kept().orphans, []);
}

#[test]
fn enter_picks_only_an_answer_to_what_is_typed_now() {
    let dir = tempfile::tempdir().unwrap();
    let roots = vec![dir.path().to_owned()];
    std::fs::write(dir.path().join("alpha.rs"), "").unwrap();
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "@a");
    let asked = desk.picker.as_ref().unwrap().asked;
    desk.files(
        asked,
        host_files::labels(&roots),
        host_files::Finder::new().find(&roots, "a", 10),
    );
    typed(&mut desk, "zz");
    // The answer is to "a", not to "azz": nothing picked, nothing sent.
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
    assert_eq!(desk.conversation().unwrap().input.mentions(), []);
    // Escape closes the picker; Enter then sends the text as it is.
    press(&mut desk, KeyCode::Esc);
    assert!(matches!(
        send(&mut desk, key(KeyCode::Enter)).as_slice(),
        [Effect::Prompt { .. }]
    ));
}

#[test]
fn a_search_answers_only_the_query_typed_now() {
    let mut desk = one(vec![message("m", Role::Agent, "original")]);
    desk.key(ctrl('f'));
    typed(&mut desk, "a");
    let first = desk.search.as_ref().unwrap().asked;
    press(&mut desk, KeyCode::Esc);
    desk.key(ctrl('f'));
    typed(&mut desk, "b");
    let second = desk.search.as_ref().unwrap().asked;
    desk.found(second, Ok(Vec::new()));
    desk.found(first, Ok(vec![hit(1, "m", "original")]));
    assert_eq!(
        desk.search.as_ref().unwrap().hits(),
        [] as [core_ports::SearchHit; 0]
    );
    // Hits of "b" stay while "bc" is asked; Enter opens none of them.
    desk.found(second, Ok(vec![hit(1, "m", "b")]));
    typed(&mut desk, "c");
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.focus, Focus::Search);
}

/// What the desk has read is found at once; the index's answer is
/// merged in, ranked first, and what only the desk has (newer than the
/// index) follows. Without an index the desk's own still show, and the
/// sheet says why only those.
#[test]
fn a_search_finds_what_the_desk_has_read_and_merges_the_index() {
    let mut desk = one(vec![
        message("old", Role::Agent, "the Café opened"),
        message("new", Role::User, "and the CAFÉ closed"),
    ]);
    desk.key(ctrl('f'));
    typed(&mut desk, "café");
    let search = desk.search.as_ref().unwrap();
    let ids = |hits: Vec<core_ports::SearchHit>| -> Vec<String> {
        hits.into_iter().map(|h| h.message.0).collect()
    };
    // Newest first, with Unicode case folding.
    assert_eq!(ids(search.hits()), ["new", "old"]);
    let asked = search.asked;
    let rows = screen(&desk, 80, 12).join("\n");
    assert!(rows.contains("searching the index"), "{rows}");
    // The index knows only the old one, and something the desk has not
    // read: its ranking first, the desk's newer after.
    desk.found(
        asked,
        Ok(vec![
            hit(2, "elsewhere", "a café"),
            hit(1, "old", "the Café opened"),
        ]),
    );
    assert_eq!(
        ids(desk.search.as_ref().unwrap().hits()),
        ["elsewhere", "old", "new"]
    );
    // No index: the desk's own, and why only those.
    typed(&mut desk, " ");
    press(&mut desk, KeyCode::Backspace);
    let asked = desk.search.as_ref().unwrap().asked;
    desk.found(
        asked,
        Err("No search index yet: collied builds it.".to_owned()),
    );
    assert_eq!(ids(desk.search.as_ref().unwrap().hits()), ["new", "old"]);
    let rows = screen(&desk, 100, 12).join("\n");
    assert!(rows.contains("Only what this desk has read"), "{rows}");
    assert!(rows.contains("2 found"), "{rows}");
}

/// Closed and opened again at once, a search takes no answer asked
/// before; one asked and not yet answered shows as searching; a long
/// snippet shows its match; a hit whose message went says so.
#[test]
fn a_search_reopened_takes_nothing_asked_before() {
    let mut desk = one(vec![message("m", Role::Agent, "original")]);
    desk.key(ctrl('f'));
    typed(&mut desk, "a");
    let first = desk.search.as_ref().unwrap().asked;
    press(&mut desk, KeyCode::Esc);
    desk.key(ctrl('f'));
    desk.found(first, Ok(vec![hit(1, "m", "original")]));
    assert_eq!(
        desk.search.as_ref().unwrap().hits(),
        [] as [core_ports::SearchHit; 0]
    );

    typed(&mut desk, "needle");
    let rows = screen(&desk, 60, 12).join("\n");
    assert!(rows.contains("Searching…"), "{rows}");
    let asked = desk.search.as_ref().unwrap().asked;
    let long = format!("{} the NEEDLE here {}", "a".repeat(200), "z".repeat(200));
    desk.found(asked, Ok(vec![hit(1, "gone", &long)]));
    let rows = screen(&desk, 60, 12).join("\n");
    assert!(rows.contains("NEEDLE here"), "{rows}");
    assert!(rows.contains("1 found"), "{rows}");
    // The message is no longer in the session: it opens where the reader
    // was, and says so.
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.focus, Focus::Timeline);
    assert!(
        desk.troubles
            .iter()
            .any(|t| t.text.contains("no longer in this session"))
    );
}

fn stopped(n: u8, generation: u64, why: Option<&str>) -> Update {
    Update::Stopped {
        session: id(n),
        generation,
        why: why.map(str::to_owned),
    }
}

#[test]
fn a_stopped_worker_takes_its_unsaved_text_and_its_busy_look_with_it() {
    let mut desk = one(vec![
        message("m", Role::Agent, "stored"),
        Event::TurnStarted {
            turn: TurnId(3),
            at: UnixMillis(33),
        },
    ]);
    desk.update(
        Update::Said {
            session: id(1),
            generation: 1,
            body: Box::new(LiveBody::Delta(LiveDelta {
                message_id: MessageId("m".into()),
                block_id: BlockId(0),
                kind: LiveBlockKind::Text,
                byte_offset: 6,
                text: " unsaved".into(),
            })),
        },
        UnixMillis(3),
    );
    assert!(shows(&screen(&desk, 90, 20), "stored unsaved"));
    assert!(desk.conversation().unwrap().running().is_some());
    desk.update(stopped(1, 1, None), UnixMillis(5));
    assert!(!shows(&screen(&desk, 90, 20), "stored unsaved"));
    let tab = desk.conversation().unwrap();
    assert_eq!((tab.running(), tab.interrupted()), (None, true));
    assert_eq!(desk.key(ctrl('c')), NONE);
}

#[test]
fn what_an_older_follow_says_late_is_not_taken() {
    let mut desk = one(Vec::new());
    // Followed again (generation 2) before the first follow's end came.
    desk.update(live(1, 2), UnixMillis(3));
    desk.update(stopped(1, 1, None), UnixMillis(4));
    desk.update(
        Update::CaughtUp {
            session: id(1),
            generation: 1,
        },
        UnixMillis(4),
    );
    assert_eq!(desk.conversation().unwrap().worker, Worker::Joining);
    desk.update(
        Update::Said {
            session: id(1),
            generation: 1,
            body: Box::new(LiveBody::Delta(LiveDelta {
                message_id: MessageId("m".into()),
                block_id: BlockId(0),
                kind: LiveBlockKind::Text,
                byte_offset: 0,
                text: "stale".into(),
            })),
        },
        UnixMillis(5),
    );
    assert!(!shows(&screen(&desk, 90, 20), "stale"));
    desk.update(
        Update::CaughtUp {
            session: id(1),
            generation: 2,
        },
        UnixMillis(6),
    );
    assert_eq!(desk.conversation().unwrap().worker, Worker::Live);
}

#[test]
fn a_worker_that_cannot_be_joined_says_why_and_stops_joining() {
    let mut desk = fresh();
    desk.update(loaded(1, 1, Vec::new()), UnixMillis(1));
    desk.update(live(1, 1), UnixMillis(2));
    desk.update(
        stopped(
            1,
            1,
            Some("the worker did not answer the subscription in time"),
        ),
        UnixMillis(3),
    );
    assert_eq!(desk.conversation().unwrap().worker, Worker::Stopped);
    assert!(desk.troubles.iter().any(|t| t.text.contains("in time")));
}

#[test]
fn a_prompt_that_may_have_been_taken_stays_apart_and_goes_again_under_its_id() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    let went = send(&mut desk, key(KeyCode::Enter));
    let (_, first, _) = prompted(&went);
    assert_eq!(desk.conversation().unwrap().sending(), 1);
    assert!(shows(&screen(&desk, 80, 24), "sending…"));
    desk.unsent(id(1), submission(&went), "the worker did not answer", true);
    let tab = desk.conversation().unwrap();
    assert_eq!((tab.sending(), tab.uncertain().len()), (0, 1));
    // Kept apart: typing goes on beside it, and Enter sends only that.
    assert!(tab.input.is_empty());
    assert!(shows(&screen(&desk, 80, 24), "maybe not sent"));
    typed(&mut desk, "and test");
    let other_went = send(&mut desk, key(KeyCode::Enter));
    let (_, other, sent) = prompted(&other_went);
    assert_ne!(other, first);
    assert_eq!(sent, draft("and test"));
    desk.delivered(id(1), submission(&other_went).id);
    // Alt+R: again, under its ID.
    let again_went = send(&mut desk, alt(KeyCode::Char('r')));
    let (_, again, sent) = prompted(&again_went);
    assert_eq!((again, sent), (first, draft("build it")));
    desk.unsent(id(1), submission(&again_went), "gone", true);
    // Alt+X: back in the input, where it is new.
    desk.key(alt(KeyCode::Char('x')));
    let tab = desk.conversation().unwrap();
    assert_eq!((tab.input.text(), tab.uncertain().len()), ("build it", 0));
    let (_, new, _) = prompted(&send(&mut desk, key(KeyCode::Enter)));
    assert_ne!(new, first);
}

#[test]
fn the_log_settles_what_may_not_have_arrived() {
    use core_schema::event::PromptQueued;
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    let went = send(&mut desk, key(KeyCode::Enter));
    let (_, first, _) = prompted(&went);
    desk.unsent(id(1), submission(&went), "gone", true);
    let kept = desk.kept();
    // The next desk reads a log holding it, queued and begun at once.
    let mut next = fresh();
    next.restore(kept.clone());
    next.update(
        loaded(
            1,
            1,
            vec![
                Event::PromptQueued(PromptQueued {
                    id: first,
                    turn_target: TurnId(1),
                    content: Vec::new(),
                }),
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(1),
                },
            ],
        ),
        UnixMillis(1),
    );
    let tab = next.conversation().unwrap();
    assert!(tab.uncertain().is_empty(), "it arrived");
    assert!(tab.input.is_empty());
    // One whose log does not hold it stays apart, and says so.
    let mut unsure = fresh();
    unsure.restore(kept);
    unsure.update(loaded(1, 1, Vec::new()), UnixMillis(1));
    assert_eq!(unsure.conversation().unwrap().uncertain().len(), 1);
    assert!(
        unsure
            .troubles
            .iter()
            .any(|t| t.text.contains("may not have arrived"))
    );
}

/// A decision `n` with `options` options, answered before `expires`.
fn asking_many(n: u8, options: usize, expires: u64) -> Event {
    let Event::ApprovalRequested(mut asked) = asking() else {
        unreachable!()
    };
    asked.request_id = RequestId([n; 16]);
    asked.context.expires_at = UnixMillis(expires);
    asked.context.options = (1..=options)
        .map(|i| ApprovalOption {
            id: format!("o{i}"),
            label: format!("Option {i}"),
            kind: ApprovalKind::AllowOnce,
        })
        .collect();
    Event::ApprovalRequested(asked)
}

#[test]
fn every_option_of_every_decision_can_be_reached_and_taken() {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                asking_many(7, 12, 1_000_000),
                asking_many(8, 2, 2_000_000),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.tick(UnixMillis(1000));
    let mut painter = Painter::default();
    let rows = sized_frame(&mut desk, &mut painter, 80, 16);
    assert!(shows(&rows, "Decision 1 of 2"), "{rows:#?}");
    // Too tall to show whole: numbers do not decide, the cursor does.
    assert_eq!(press(&mut desk, KeyCode::Char('1')), NONE);
    desk.focus = Focus::Decision;
    for _ in 0..11 {
        press(&mut desk, KeyCode::Down);
    }
    let rows = sized_frame(&mut desk, &mut painter, 80, 16);
    assert!(shows(&rows, "Option 12"), "{rows:#?}");
    assert!(matches!(
        press(&mut desk, KeyCode::Enter).as_slice(),
        [Effect::Resolve { option, approval, .. }]
            if option == "o12" && approval.request_id == RequestId([7; 16])
    ));
    // The other decision, by ←→.
    press(&mut desk, KeyCode::Right);
    let rows = sized_frame(&mut desk, &mut painter, 80, 16);
    assert!(shows(&rows, "Decision 2 of 2"), "{rows:#?}");
    assert!(matches!(
        press(&mut desk, KeyCode::Enter).as_slice(),
        [Effect::Resolve { approval, .. }] if approval.request_id == RequestId([8; 16])
    ));
}

#[test]
fn a_decision_past_its_time_is_not_sent() {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![
                Event::TurnStarted {
                    turn: TurnId(1),
                    at: UnixMillis(0),
                },
                asking_many(7, 2, 500),
            ],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.tick(UnixMillis(900));
    let rows = sized_frame(&mut desk, &mut Painter::default(), 100, 30);
    assert!(shows(&rows, "past its time"), "{rows:#?}");
    assert_eq!(press(&mut desk, KeyCode::Char('1')), NONE);
}

#[test]
fn ctrl_o_goes_to_the_decision_that_runs_out_first() {
    let mut desk = fresh();
    for (n, expires) in [(1, 9_000), (2, 3_000)] {
        desk.update(
            loaded(
                n,
                5,
                vec![
                    Event::TurnStarted {
                        turn: TurnId(1),
                        at: UnixMillis(0),
                    },
                    asking_many(n, 2, expires),
                ],
            ),
            UnixMillis(5),
        );
        followed(&mut desk, n);
    }
    desk.update(loaded(3, 50, Vec::new()), UnixMillis(5));
    desk.panes.show(Leaf::Conversation(id(3)));
    desk.focus = Focus::Sidebar;
    desk.key(ctrl('o'));
    assert_eq!(
        (desk.selected(), desk.focus),
        (Some(id(2)), Focus::Decision)
    );
    let rows = sized_frame(&mut desk, &mut Painter::default(), 100, 30);
    assert!(shows(&rows, "2 waiting"), "{rows:#?}");
}

#[test]
fn what_was_typed_and_sent_is_kept_and_comes_back() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "sent");
    press(&mut desk, KeyCode::Enter);
    typed(&mut desk, "half");
    let kept = desk.kept();
    assert_eq!(kept.sessions.len(), 1);
    assert_eq!(kept.sessions[0].1.draft.text, "half");
    let sending: Vec<&Draft> = kept.sessions[0]
        .1
        .sending
        .iter()
        .map(|s| &s.draft)
        .collect();
    assert_eq!(sending, [&draft("sent")]);
    // Closing while sending asks first.
    desk.key(ctrl('q'));
    assert!(!desk.quit);
    desk.key(ctrl('q'));
    assert!(desk.quit);

    // The next desk puts it back once the session is read.
    let mut next = fresh();
    next.restore(kept.clone());
    assert_eq!(next.kept(), kept);
    next.update(loaded(1, 1, Vec::new()), UnixMillis(1));
    let tab = next.conversation().unwrap();
    assert_eq!(tab.input.text(), "half");
    assert_eq!(tab.uncertain().len(), 1, "what was being sent stays apart");
    // Listed but not read: its text waits for its log.
    let mut unread = fresh();
    unread.restore(kept.clone());
    unread.update(Update::Scanned([id(1)].into()), UnixMillis(1));
    assert!(!unread.has_orphans());
    assert_eq!(unread.kept().sessions, kept.sessions);
    // Kept text of a session gone meanwhile stays, apart, until let go,
    // across a restart too.
    let mut gone = fresh();
    gone.restore(kept);
    assert_eq!(gone.update(Update::Scanned([].into()), UnixMillis(1)), NONE);
    assert_eq!(gone.orphans_text(), "sent\n\nhalf");
    let mut later = fresh();
    later.restore(gone.kept());
    assert_eq!(later.orphans_text(), "sent\n\nhalf");
}

#[test]
fn ctrl_c_in_an_editor_holding_text_stops_nothing() {
    let mut desk = one(vec![Event::TurnStarted {
        turn: TurnId(3),
        at: UnixMillis(0),
    }]);
    desk.focus = Focus::Input;
    typed(&mut desk, "wait");
    assert_eq!(desk.key(ctrl('c')), NONE);
    desk.focus = Focus::Timeline;
    assert!(matches!(
        desk.key(ctrl('c')).as_slice(),
        [Effect::Cancel { .. }]
    ));
}

#[test]
fn panes_split_move_zoom_and_close_by_the_prefix_and_tabs_hold_them() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.terms_news(News::Listed(vec![term(5)]));
    // A pane to the right, filled from the sidebar.
    prefixed(&mut desk, '|');
    assert_eq!((desk.panes.visible().len(), desk.focus), (2, Focus::Blank));
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
    assert_eq!(desk.focus, Focus::Sidebar);
    desk.side = Some(Row::Term(TermId(5)));
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(5)));
    assert_eq!(desk.focus, Focus::Shell);
    // Below it, another; then round by direction.
    prefixed(&mut desk, '-');
    assert_eq!(desk.panes.visible().len(), 3);
    prefixed(&mut desk, 'k');
    assert_eq!(desk.focus, Focus::Shell);
    prefixed(&mut desk, 'h');
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(id(1)));
    // Left of the leftmost pane is the sidebar.
    prefixed(&mut desk, 'h');
    assert_eq!(desk.focus, Focus::Sidebar);
    prefixed(&mut desk, 'l');
    assert_eq!(desk.focus, Focus::Timeline);
    // Zoomed: the focused pane alone, the terminal hidden meanwhile,
    // still attached, its screen not told.
    let shown = |desk: &Desk| desk.engines().values().map(|e| e.1).collect::<Vec<_>>();
    prefixed(&mut desk, 'z');
    assert_eq!(desk.panes.visible().len(), 1);
    assert_eq!(desk.watched().len(), 1);
    assert_eq!(shown(&desk), [false]);
    prefixed(&mut desk, 'z');
    assert_eq!(shown(&desk), [true]);
    // A tab of its own, and back: the same attachment throughout.
    let attach = desk.watched().values().next().copied();
    prefixed(&mut desk, 'c');
    assert_eq!((desk.panes.tabs.len(), desk.focus), (2, Focus::Blank));
    assert_eq!(shown(&desk), [false]);
    prefixed(&mut desk, '1');
    assert_eq!(desk.panes.active, 0);
    assert_eq!(shown(&desk), [true]);
    assert_eq!(desk.watched().values().next().copied(), attach);
    // Closing a pane stops nothing; the terminal goes on, listed.
    prefixed(&mut desk, 'l');
    prefixed(&mut desk, 'x');
    assert!(desk.watched().is_empty());
    assert_eq!(desk.terms.len(), 1);
    // A key the prefix has no command for says so, and does nothing.
    prefixed(&mut desk, 'Q');
    assert!(desk.troubles.last().unwrap().text.contains("does nothing"));
}

#[test]
fn every_command_is_listed_found_by_name_and_says_why_it_cannot_run() {
    let mut desk = one(Vec::new());
    prefixed(&mut desk, '?');
    assert_eq!(desk.focus, Focus::Commands);
    let rows = screen(&desk, 120, 40);
    assert!(
        shows(&rows, "Ctrl+B | %  Split the pane: a new one to the right"),
        "{rows:#?}"
    );
    assert!(
        shows(&rows, "Zoom the pane, or unzoom · one pane only"),
        "{rows:#?}"
    );
    typed(&mut desk, "split below");
    assert_eq!(desk.commands.as_ref().unwrap().matching().len(), 1);
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.panes.visible().len(), 2);
    assert_eq!(desk.focus, Focus::Blank);
    // Closed, the sheet goes back where the keys were.
    prefixed(&mut desk, ':');
    press(&mut desk, KeyCode::Esc);
    assert_eq!(desk.focus, Focus::Blank);
    // Not runnable now: it says why instead.
    prefixed(&mut desk, 'o');
    assert!(
        desk.troubles
            .last()
            .unwrap()
            .text
            .contains("no decision waits")
    );
}

#[test]
fn troubles_belong_to_what_they_are_about_and_are_kept() {
    use desktop_tui::shells::News;
    use desktop_tui::troubles::Scope;
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    // About a session not in view: kept, not in the strip.
    desk.trouble_in(Scope::Session(id(2)), "two went wrong".to_owned());
    assert!(desk.strip().is_none());
    assert_eq!(desk.unseen(), 1);
    // About the one in view, twice: one trouble, counted.
    desk.trouble_in(Scope::Session(id(1)), "one went wrong".to_owned());
    desk.trouble_in(Scope::Session(id(1)), "one went wrong".to_owned());
    assert_eq!(
        desk.strip().map(|t| (t.text.as_str(), t.count)),
        Some(("one went wrong", 2))
    );
    let rows = screen(&desk, 100, 20);
    assert!(
        shows(&rows, "one went wrong (×2)  Ctrl+B . dismiss · e all"),
        "{rows:#?}"
    );
    // The footer is still there under it.
    assert!(
        rows.last().unwrap().contains("Ctrl+B ? commands"),
        "{rows:#?}"
    );
    prefixed(&mut desk, '.');
    assert!(desk.strip().is_none());
    // Terminals unreachable, then reachable: that trouble is over.
    desk.terms_news(News::Unavailable("hc is not there".to_owned()));
    desk.trouble_in(Scope::Terminals, "hc is not there".to_owned());
    desk.terms_news(News::Listed(Vec::new()));
    assert!(desk.troubles.last().unwrap().over);
    // All of them, newest first; Enter copies one whole.
    prefixed(&mut desk, 'e');
    let rows = screen(&desk, 100, 20);
    assert!(shows(&rows, "two went wrong"), "{rows:#?}");
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Copy("hc is not there".to_owned())]
    );
    press(&mut desk, KeyCode::Esc);
    assert_eq!((desk.focus, desk.unseen()), (Focus::Timeline, 0));
}

#[test]
fn folders_of_the_same_name_are_told_apart_by_their_parents() {
    let mut desk = fresh();
    for (n, path) in [
        (1, "/home/a/collie"),
        (2, "/srv/b/collie/"),
        (3, "/home/a/notes"),
    ] {
        let mut o = origin(n);
        o.workspace.path = path.to_owned();
        desk.update(
            Update::Loaded(Box::new(Loaded::new(o, Vec::new(), UnixMillis(1)))),
            UnixMillis(1),
        );
    }
    let labels: Vec<String> = desk.folders().into_iter().map(|f| f.label).collect();
    assert_eq!(labels, ["a/collie", "b/collie", "notes"]);
    // A worktree belongs to the repository it came from.
    let mut o = origin(4);
    o.workspace.path = "/tmp/wt/4".to_owned();
    o.workspace.source = Some(core_schema::collab::WorkspaceSource {
        repo: "/home/a/notes".to_owned(),
        branch: None,
    });
    desk.update(
        Update::Loaded(Box::new(Loaded::new(o, Vec::new(), UnixMillis(1)))),
        UnixMillis(1),
    );
    let notes = desk
        .folders()
        .into_iter()
        .find(|f| f.label == "notes")
        .unwrap();
    assert_eq!(notes.sessions.len(), 2);
}

#[test]
fn a_layout_comes_back_as_it_was_and_starts_nothing() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.terms_news(News::Listed(vec![term(5)]));
    prefixed(&mut desk, '|');
    desk.panes.show(Leaf::Terminal(TermId(5)));
    prefixed(&mut desk, 'c');
    prefixed(&mut desk, 'b');
    let kept = desk.kept();

    let mut next = Desk::default();
    next.restore(kept.clone());
    assert_eq!(next.panes, desk.panes);
    assert!(!next.sidebar);
    // Nothing is watched before it is listed, and nothing is started.
    assert!(next.watched().is_empty());
    assert_eq!(next.update(Update::Ready, UnixMillis(1)), NONE);
    // What was chosen is not chosen again for it.
    next.update(loaded(1, 1, Vec::new()), UnixMillis(1));
    assert_eq!(next.panes, desk.panes);
    next.terms_news(News::Listed(Vec::new()));
    prefixed(&mut next, '1');
    assert!(next.watched().is_empty());
    let rows = screen(&next, 120, 20);
    assert!(shows(&rows, "this terminal is gone"), "{rows:#?}");
    // Listed again, it is watched where it shows.
    next.terms_news(News::Listed(vec![term(5)]));
    assert_eq!(next.watched().len(), 1);
}

/// Every size from the smallest to a large one draws whole: the focused
/// pane and the footer's way to every command always show.
#[test]
fn every_size_draws_the_focused_pane_and_the_way_to_the_commands() {
    let mut desk = one(vec![message("m1", Role::Agent, "a reply")]);
    prefixed(&mut desk, '|');
    prefixed(&mut desk, 'h');
    for (width, height) in [(20, 5), (32, 9), (48, 12), (80, 24), (120, 40), (200, 60)] {
        let rows = screen(&desk, width, height);
        assert!(shows(&rows, "a reply"), "{width}×{height}: {rows:#?}");
        assert!(
            rows.last().unwrap().contains("? commands"),
            "{width}×{height}: {rows:#?}"
        );
    }
    // Two panes beside each other need room; without it the focused one
    // shows alone and says so.
    assert!(shows(
        &screen(&desk, 40, 12),
        "pane 1 of 2 · too small for all"
    ));
    assert!(!shows(&screen(&desk, 160, 40), "too small"));
    let rows = screen(&desk, 19, 5);
    assert!(shows(&rows, "Too small"), "{rows:#?}");
}

/// What a streamed word costs at 5,000 messages: the update and the
/// frame after it, each the median of many. A timing, so not run by
/// default: `cargo test --release -p desktop-tui --test desk -- --ignored
/// --nocapture a_streamed_word`.
#[test]
#[ignore = "a timing: run it in release"]
#[expect(clippy::print_stdout, reason = "a timing says what it measured")]
fn a_streamed_word_costs_little_at_five_thousand_messages() {
    let events: Vec<Event> = (0..5_000)
        .map(|n| {
            let role = if n % 2 == 0 { Role::User } else { Role::Agent };
            message(
                &format!("h{n}"),
                role,
                &format!(
                    "Message {n} with **some** Markdown, `code` and a [link](https://example.com)."
                ),
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let mut desk = one(events);
    let loading = started.elapsed();
    desk.focus = Focus::Timeline;
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 120, 32);
    let mut offset = 0u32;
    let (mut updates, mut frames) = (Vec::new(), Vec::new());
    for n in 0..200 {
        let word = format!("word{n} ");
        let delta = Update::Said {
            session: id(1),
            generation: 1,
            body: Box::new(LiveBody::Delta(LiveDelta {
                message_id: MessageId("streaming".to_owned()),
                block_id: BlockId(0),
                kind: LiveBlockKind::Text,
                byte_offset: offset,
                text: word.clone(),
            })),
        };
        offset += u32::try_from(word.len()).unwrap();
        let t = std::time::Instant::now();
        desk.update(delta, UnixMillis(10));
        updates.push(t.elapsed());
        let t = std::time::Instant::now();
        sized_frame(&mut desk, &mut painter, 120, 32);
        frames.push(t.elapsed());
    }
    let median = |v: &mut Vec<std::time::Duration>| {
        v.sort();
        v[v.len() / 2]
    };
    let (update, frame) = (median(&mut updates), median(&mut frames));
    println!(
        "5,000 messages: loaded in {loading:?}; a streamed word: update {update:?}, frame {frame:?}"
    );
    let rows = sized_frame(&mut desk, &mut painter, 120, 32);
    assert!(shows(&rows, "word199"), "{rows:#?}");
}

/// Keys go only where the last frame painted: after a frame too small to
/// paint the editor, typing goes nowhere; painted again, it lands.
#[test]
fn keys_wait_for_the_editor_to_be_painted() {
    let mut desk = fresh();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 4, 2);
    assert_eq!(desk.key(key(KeyCode::Char('x'))), NONE);
    assert_eq!(desk.conversation().unwrap().input.text(), "");
    frame(&mut desk, &mut painter);
    assert_eq!(desk.key(key(KeyCode::Char('x'))), NONE);
    assert_eq!(desk.conversation().unwrap().input.text(), "x");
}

#[test]
fn what_is_sent_goes_only_once_a_copy_of_it_is_kept() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        NONE,
        "not before its copy"
    );
    let tab = desk.conversation().unwrap();
    assert!(tab.input.is_empty());
    assert_eq!(tab.sending(), 1);
    // What the desk keeps holds it already, to come back if it closes now.
    assert_eq!(
        desk.kept().sessions[0].1.sending[0].draft,
        draft("build it")
    );
    // Said only once the copy is slow.
    assert!(!shows(&screen(&desk, 100, 24), "keeping a copy"));
    assert_eq!(desk.due(), Some(UnixMillis(desk.now.0 + 300)));
    desk.tick(UnixMillis(desk.now.0 + 300));
    assert!(shows(&screen(&desk, 100, 24), "keeping a copy"));
    // A copy of an older revision does not cover it.
    desk.covered(7);
    assert_eq!(desk.journaled(6, Ok(())), NONE);
    let (_, _, sent) = prompted(&desk.journaled(7, Ok(())));
    assert_eq!(sent, draft("build it"));
}

#[test]
fn what_cannot_be_kept_is_not_sent_and_comes_back() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "first");
    press(&mut desk, KeyCode::Enter);
    desk.covered(3);
    typed(&mut desk, "second");
    press(&mut desk, KeyCode::Enter);
    typed(&mut desk, "third");
    // The copy holding the first failed: it and all that waits behind it
    // come back, in the order typed, and nothing of it goes later.
    assert_eq!(desk.journaled(3, Err("disk full".to_owned())), NONE);
    let tab = desk.conversation().unwrap();
    assert_eq!(
        (tab.input.text(), tab.sending()),
        ("first\nsecond\nthird", 0)
    );
    assert!(desk.troubles.iter().any(|t| t.text.contains("disk full")));
    // Closing now would lose what is typed: asked twice.
    desk.key(ctrl('q'));
    assert!(!desk.quit);
    desk.key(ctrl('q'));
    assert!(desk.quit);
    // A copy written later sends none of it, and the failure is over.
    assert_eq!(written(&mut desk), NONE);
    assert_eq!(desk.copy_failed, None);
}

#[test]
fn escape_takes_back_what_waits_for_its_copy() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "oops");
    press(&mut desk, KeyCode::Enter);
    typed(&mut desk, "more");
    press(&mut desk, KeyCode::Esc);
    let tab = desk.conversation().unwrap();
    assert_eq!((tab.input.text(), tab.sending()), ("oops\nmore", 0));
    assert_eq!(desk.focus, Focus::Input, "the first Esc only takes back");
    assert_eq!(written(&mut desk), NONE, "nothing goes later");
}

#[test]
fn answers_settle_what_they_name_whatever_the_order() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "one");
    let one = submission(&send(&mut desk, key(KeyCode::Enter)));
    typed(&mut desk, "two");
    let two = submission(&send(&mut desk, key(KeyCode::Enter)));
    // The second's answer comes first.
    desk.unsent(id(1), two, "refused", false);
    let tab = desk.conversation().unwrap();
    assert_eq!((tab.input.text(), tab.sending()), ("two", 1));
    desk.delivered(id(1), one.id);
    assert_eq!(desk.conversation().unwrap().sending(), 0);
}

#[test]
fn a_steer_is_sent_again_only_into_its_own_turn() {
    let mut desk = fresh();
    desk.update(
        loaded(
            1,
            5,
            vec![Event::TurnStarted {
                turn: TurnId(3),
                at: UnixMillis(0),
            }],
        ),
        UnixMillis(5),
    );
    followed(&mut desk, 1);
    desk.focus = Focus::Input;
    typed(&mut desk, "also docs");
    let steer = submission(&send(&mut desk, key(KeyCode::Enter)));
    desk.unsent(id(1), steer.clone(), "no answer", true);
    assert!(shows(&screen(&desk, 200, 24), "may arrive twice"));
    // Into its running turn: again.
    assert_eq!(submission(&send(&mut desk, alt(KeyCode::Char('r')))), steer);
    desk.unsent(id(1), steer, "no answer", true);
    desk.update(
        Update::Said {
            session: id(1),
            generation: 1,
            body: Box::new(LiveBody::Event(Persisted {
                created_seq: Seq(6),
                updated_seq: Seq(6),
                event: Event::TurnEnded {
                    turn: TurnId(3),
                    stop: Some(core_schema::event::StopReason::EndTurn),
                    at: UnixMillis(9),
                    elapsed_ms: None,
                },
            })),
        },
        UnixMillis(9),
    );
    assert_eq!(desk.conversation().unwrap().running(), None);
    // Its turn ended: not into another.
    assert_eq!(send(&mut desk, alt(KeyCode::Char('r'))), NONE);
    assert!(desk.note.as_ref().is_some_and(|n| n.contains("Alt+X")));
    assert_eq!(desk.conversation().unwrap().uncertain().len(), 1);
}

#[test]
fn what_was_sent_for_a_session_deleted_meanwhile_is_kept_apart() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "sent");
    let sent = submission(&send(&mut desk, key(KeyCode::Enter)));
    typed(&mut desk, "waits");
    press(&mut desk, KeyCode::Enter);
    desk.update(Update::Removed(id(1)), UnixMillis(9));
    let orphans = desk.kept().orphans;
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].1.sending.len(), 2);
    // Its answer still comes: what arrived is let go.
    desk.delivered(id(1), sent.id);
    assert_eq!(desk.kept().orphans[0].1.sending.len(), 1);
}

/// The journal as the loop has it: a new revision only when what the desk
/// keeps changed, every copy written.
#[derive(Default)]
struct Journaling {
    last: Option<desktop_tui::kept::Kept>,
    rev: u64,
}

impl Journaling {
    /// The loop after an event: the desk's copy handed over, written if new.
    fn after(&mut self, desk: &mut Desk) -> Vec<Effect> {
        let kept = desk.kept();
        let changed = self.last.as_ref() != Some(&kept);
        if changed {
            self.rev += 1;
            self.last = Some(kept);
        }
        let mut effects = desk.covered(self.rev);
        if changed {
            effects.extend(desk.journaled(self.rev, Ok(())));
        }
        effects
    }
}

#[test]
fn what_may_not_have_arrived_goes_again_at_once_when_its_copy_is_kept_already() {
    let mut desk = one(Vec::new());
    let mut journal = Journaling::default();
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    journal.after(&mut desk);
    desk.key(key(KeyCode::Enter));
    let went = journal.after(&mut desk);
    let (_, first, _) = prompted(&went);
    desk.unsent(id(1), submission(&went), "the worker did not answer", true);
    assert_eq!(journal.after(&mut desk), NONE);
    // Sent again, the copy is unchanged: no copy of it is coming, and
    // none is needed.
    assert_eq!(desk.key(alt(KeyCode::Char('r'))), NONE);
    let again = journal.after(&mut desk);
    let (_, id_again, sent) = prompted(&again);
    assert_eq!((id_again, sent), (first, draft("build it")));
}

#[test]
fn what_was_sent_again_and_did_not_go_stays_uncertain_under_its_id() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    let went = send(&mut desk, key(KeyCode::Enter));
    let first = submission(&went);
    desk.unsent(id(1), first.clone(), "gone", true);
    let uncertain = |desk: &Desk| {
        let tab = desk.conversation().unwrap();
        (tab.input.text().to_owned(), tab.uncertain().to_vec())
    };
    // Taken back before it went.
    desk.key(alt(KeyCode::Char('r')));
    desk.key(key(KeyCode::Esc));
    assert_eq!(uncertain(&desk), (String::new(), vec![first.clone()]));
    // Its copy could not be written.
    desk.key(alt(KeyCode::Char('r')));
    let rev = REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    desk.covered(rev);
    assert_eq!(desk.journaled(rev, Err("disk full".to_owned())), NONE);
    assert_eq!(uncertain(&desk), (String::new(), vec![first.clone()]));
    // Refused, as with no link.
    let again = send(&mut desk, alt(KeyCode::Char('r')));
    assert_eq!(submission(&again), first);
    desk.unsent(id(1), first.clone(), "no link to the worker", false);
    assert_eq!(uncertain(&desk), (String::new(), vec![first]));
    // Enter sends what is typed, never it.
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
}

#[test]
fn a_copy_that_fails_takes_back_only_the_sessions_it_held_anything_of() {
    let mut desk = one(Vec::new());
    for (at, update) in [
        (0, loaded(2, 1, Vec::new())),
        (1, live(2, 1)),
        (
            1,
            Update::CaughtUp {
                session: id(2),
                generation: 1,
            },
        ),
    ] {
        desk.update(update, UnixMillis(at));
    }
    desk.focus = Focus::Input;
    typed(&mut desk, "first");
    press(&mut desk, KeyCode::Enter);
    desk.covered(3);
    desk.panes.show(Leaf::Conversation(id(2)));
    let other = id(2);
    desk.focus = Focus::Input;
    typed(&mut desk, "elsewhere");
    press(&mut desk, KeyCode::Enter);
    desk.covered(4);
    assert_eq!(desk.journaled(3, Err("disk full".to_owned())), NONE);
    assert_eq!(desk.conversation().unwrap().sending(), 1, "spared");
    let (session, _, sent) = prompted(&desk.journaled(4, Ok(())));
    assert_eq!((session, sent), (other, draft("elsewhere")));
}

#[test]
fn a_last_copy_that_cannot_be_written_keeps_the_desk_open_until_asked_again() {
    let mut desk = one(Vec::new());
    desk.key(ctrl('q'));
    assert!(desk.quit);
    desk.unkept_at_close("disk full".to_owned());
    assert!(!desk.quit);
    assert!(desk.troubles.iter().any(|t| t.text.contains("disk full")));
    // Held down, the key confirms nothing.
    let mut held = ctrl('q');
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    desk.key(held);
    assert!(!desk.quit);
    desk.key(ctrl('q'));
    assert_eq!((desk.quit, desk.abandoning), (true, true));
}

#[test]
fn ctrl_q_held_down_closes_nothing_as_a_send_settles() {
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    let went = send(&mut desk, key(KeyCode::Enter));
    desk.key(ctrl('q'));
    assert!(!desk.quit, "warned first");
    desk.delivered(id(1), submission(&went).id);
    let mut held = ctrl('q');
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    desk.key(held);
    assert!(!desk.quit, "a held key closed the desk");
}

/// A steer that may not have arrived, its turn still running.
fn steered_uncertain(text: &str) -> (Desk, Submission) {
    let mut desk = one(vec![Event::TurnStarted {
        turn: TurnId(3),
        at: UnixMillis(0),
    }]);
    desk.focus = Focus::Input;
    typed(&mut desk, text);
    let went = send(&mut desk, key(KeyCode::Enter));
    let first = submission(&went);
    assert!(matches!(first.sent, Sent::Steer(_)), "{first:?}");
    desk.unsent(id(1), first.clone(), "gone", true);
    (desk, first)
}

#[test]
fn a_steer_that_may_arrive_twice_says_so_however_narrow() {
    for width in [72, 40] {
        let (mut desk, _) = steered_uncertain("a rather long steer that goes on and on");
        let rows = sized_frame(&mut desk, &mut Painter::default(), width, 16);
        assert!(shows(&rows, "may arrive twice"), "{width}: {rows:#?}");
    }
}

#[test]
fn compact_the_cursor_follows_what_comes_before_the_editor() {
    let (mut desk, _) = steered_uncertain("again");
    desk.focus = Focus::Input;
    typed(&mut desk, "ab");
    let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
    terminal
        .draw(|f| desktop_tui::view::draw(f, &desk, &mut Painter::default()))
        .unwrap();
    let cursor = terminal.get_cursor_position().unwrap();
    let buffer = terminal.backend().buffer();
    let row: Vec<&str> = (0..80).map(|x| buffer[(x, cursor.y)].symbol()).collect();
    let line = row.concat();
    assert!(line.contains("may arrive twice"), "{line}");
    let typed_at = line.find("› ab").expect("the editor's row") + "› ab".len();
    // Cells, not bytes: everything before the cursor is one cell each here
    // but the quotes and the dot, which are one cell too.
    let cells = line[..typed_at].chars().count();
    assert_eq!(usize::from(cursor.x), cells, "{line}");
}

#[test]
fn alt_r_sends_again_only_what_was_shown_with_what_it_risks() {
    let (mut desk, first) = steered_uncertain("first steer");
    typed(&mut desk, "second steer");
    let went = send(&mut desk, key(KeyCode::Enter));
    let second = submission(&went);
    desk.unsent(id(1), second.clone(), "gone", true);
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 100, 16);
    // Held down: nothing.
    let mut held = alt(KeyCode::Char('r'));
    held.kind = ratatui::crossterm::event::KeyEventKind::Repeat;
    assert_eq!(desk.key(held), NONE);
    assert_eq!(desk.conversation().unwrap().uncertain().len(), 2);
    // The one shown goes, and only then is it said.
    desk.key(alt(KeyCode::Char('r')));
    assert_eq!(desk.note, None, "said before it went");
    assert_eq!(submission(&written(&mut desk)), first);
    assert!(desk.note.as_deref().is_some_and(|n| n.contains("twice")));
    // Pressed again before a frame shows the second: nothing.
    desk.key(alt(KeyCode::Char('r')));
    assert_eq!(written(&mut desk), NONE);
    assert_eq!(desk.conversation().unwrap().uncertain(), [second]);
    // Too narrow to show what it risks: nothing either.
    sized_frame(&mut desk, &mut painter, 12, 16);
    desk.key(alt(KeyCode::Char('r')));
    assert_eq!(written(&mut desk), NONE);
}

/// A decision under the `@` picker is not read through it, nor taken by
/// its number: only once the picker goes is it.
#[test]
fn a_decision_under_the_picker_is_neither_read_nor_taken() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.rs", "ab.rs", "abc.rs", "abcd.rs", "abcde.rs"] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    let Event::ApprovalRequested(mut asked) = asking() else {
        unreachable!()
    };
    asked.context.options = vec![option("always", "Always", ApprovalKind::AllowAlways)];
    let mut desk = fresh();
    let mut loaded = loaded(
        1,
        5,
        vec![
            Event::TurnStarted {
                turn: TurnId(1),
                at: UnixMillis(0),
            },
            Event::ApprovalRequested(asked),
        ],
    );
    if let Update::Loaded(l) = &mut loaded {
        l.origin.workspace.path = dir.path().to_str().unwrap().to_owned();
    }
    desk.update(loaded, UnixMillis(5));
    followed(&mut desk, 1);
    desk.focus = Focus::Input;
    typed(&mut desk, "@");
    let effects = desk.key(key(KeyCode::Char('a')));
    let [
        Effect::FindFiles {
            asked,
            roots,
            query,
        },
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    let found = host_files::Finder::new().find(roots, query, 10);
    desk.files(*asked, host_files::labels(roots), found);
    let mut painter = Painter::default();
    let rows = sized_frame(&mut desk, &mut painter, 36, 18);
    assert!(shows(&rows, "Files"), "{rows:#?}");
    assert!(!shows(&rows, "Always"), "the picker covers it: {rows:#?}");
    assert_eq!(desk.key(alt(KeyCode::Char('1'))), NONE);
    // Not read either: Enter in the decision takes nothing.
    assert_eq!(painter.decisions.get(&id(1)).map(|d| d.covered), Some(0));

    // The picker gone, it shows, and its number decides.
    desk.key(key(KeyCode::Esc));
    assert!(desk.picker.is_none());
    let rows = sized_frame(&mut desk, &mut painter, 36, 18);
    assert!(shows(&rows, "Always"), "{rows:#?}");
    let effects = desk.key(alt(KeyCode::Char('1')));
    assert!(
        matches!(effects.as_slice(), [Effect::Resolve { option, .. }] if option == "always"),
        "{effects:?}"
    );
}

/// A tall option back at its first line keeps its scope pinned in the
/// title, its own lines never all showing; too narrow for its scope whole,
/// it is never taken.
#[test]
fn a_tall_option_keeps_its_scope_pinned_and_whole() {
    let long = "allow it to write anywhere under the project ".repeat(6);
    let read_through = |width: u16| {
        let mut desk = deciding_with(vec![
            option("always", &long, ApprovalKind::AllowAlways),
            option("deny", "Deny", ApprovalKind::RejectOnce),
        ]);
        let mut painter = Painter::default();
        sized_frame(&mut desk, &mut painter, width, 8);
        for _ in 0..40 {
            desk.key(key(KeyCode::PageDown));
            if shows(&sized_frame(&mut desk, &mut painter, width, 8), "Deny") {
                break;
            }
        }
        // Back to its first line.
        for _ in 0..40 {
            desk.key(key(KeyCode::PageUp));
            sized_frame(&mut desk, &mut painter, width, 8);
        }
        let rows = sized_frame(&mut desk, &mut painter, width, 8);
        (desk, rows)
    };
    let (mut desk, rows) = read_through(30);
    assert!(shows(&rows, "▸ 1 · allow from now on"), "{rows:#?}");
    assert!(matches!(
        desk.key(key(KeyCode::Enter)).as_slice(),
        [Effect::Resolve { option, .. }] if option == "always"
    ));

    let (mut desk, rows) = read_through(20);
    assert!(!shows(&rows, "allow from now on"), "{rows:#?}");
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
}

/// A picker with room for few rows scrolls by those it shows: the file
/// under the cursor shows, and only it is picked.
#[test]
fn a_short_picker_scrolls_by_the_rows_it_shows() {
    let dir = tempfile::tempdir().unwrap();
    for n in 1..=6 {
        std::fs::write(dir.path().join(format!("lib{n}.rs")), "").unwrap();
    }
    let mut desk = fresh();
    let mut loaded = loaded(1, 5, Vec::new());
    if let Update::Loaded(l) = &mut loaded {
        l.origin.workspace.path = dir.path().to_str().unwrap().to_owned();
    }
    desk.update(loaded, UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "@li");
    let effects = desk.key(key(KeyCode::Char('b')));
    let [
        Effect::FindFiles {
            asked,
            roots,
            query,
        },
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    let found = host_files::Finder::new().find(roots, query, 10);
    let names: Vec<String> = found.hits.iter().map(|h| h.path.clone()).collect();
    desk.files(*asked, host_files::labels(roots), found);
    let mut painter = Painter::default();
    let rows = sized_frame(&mut desk, &mut painter, 60, 7);
    let shown = names.iter().filter(|n| shows(&rows, n)).count();
    assert!(
        (1..names.len()).contains(&shown),
        "{shown} of {names:?}: {rows:#?}"
    );
    // Down to the first file not shown at first: it scrolls into view.
    for _ in 0..shown {
        desk.key(key(KeyCode::Down));
    }
    let rows = sized_frame(&mut desk, &mut painter, 60, 7);
    assert!(shows(&rows, &names[shown]), "{rows:#?}");
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    assert!(desk.picker.is_none(), "the file shown is picked");
    assert!(
        desk.conversation()
            .unwrap()
            .input
            .text()
            .contains(&names[shown]),
        "{}",
        desk.conversation().unwrap().input.text()
    );
}

/// Typed away and back, the hits shown answered an older ask: none is
/// picked until the latest is answered and shown.
#[test]
fn a_query_typed_again_waits_for_its_own_answer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), "").unwrap();
    let mut desk = fresh();
    let mut loaded = loaded(1, 5, Vec::new());
    if let Update::Loaded(l) = &mut loaded {
        l.origin.workspace.path = dir.path().to_str().unwrap().to_owned();
    }
    desk.update(loaded, UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "@l");
    let ask = |effects: Vec<Effect>| match effects.as_slice() {
        [
            Effect::FindFiles {
                asked,
                roots,
                query,
            },
        ] => (*asked, roots.clone(), query.clone()),
        _ => panic!("{effects:?}"),
    };
    let (first, roots, query) = ask(desk.key(key(KeyCode::Char('i'))));
    let found = |q: &str| host_files::Finder::new().find(&roots, q, 10);
    desk.files(first, host_files::labels(&roots), found(&query));
    let mut painter = Painter::default();
    sized_frame(&mut desk, &mut painter, 80, 24);
    // Away and back: "li" asked again.
    ask(desk.key(key(KeyCode::Char('b'))));
    let (again, _, query) = ask(desk.key(key(KeyCode::Backspace)));
    assert_eq!(query, "li");
    // No frame since: what was painted answered the first ask.
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    assert!(desk.picker.is_some(), "the hits shown answer an older ask");
    desk.files(again, host_files::labels(&roots), found(&query));
    sized_frame(&mut desk, &mut painter, 80, 24);
    desk.key(key(KeyCode::Enter));
    assert!(desk.picker.is_none());
}

/// A letter held in one composer repeats only there: the keys moved to
/// another composer by hand, or away and back, it types nothing more.
#[test]
fn a_held_letter_repeats_only_into_the_composer_it_was_pressed_in() {
    use ratatui::crossterm::event::KeyEventKind;
    let x = |kind| KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, kind);
    let mut desk = fresh();
    desk.releases = true;
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.update(loaded(2, 4, Vec::new()), UnixMillis(5));
    followed(&mut desk, 1);
    followed(&mut desk, 2);
    desk.panes.show(Leaf::Conversation(id(1)));
    let a = desk.panes.focused();
    desk.panes
        .beside(a, Leaf::Conversation(id(2)), 500)
        .unwrap();
    desk.panes.focus(a);
    desk.focus = Focus::Input;
    let text = |desk: &Desk, n| desk.sessions[&id(n)].input.text().to_owned();
    desk.key(x(KeyEventKind::Press));
    desk.key(x(KeyEventKind::Repeat));
    assert_eq!(text(&desk, 1), "xx");
    // To the composer beside, by hand: the repeat types nothing there.
    // (As a click on its composer would leave the keys: in its input.)
    prefixed(&mut desk, 'l');
    desk.focus = Focus::Input;
    assert_ne!(desk.panes.focused(), a);
    desk.key(x(KeyEventKind::Repeat));
    assert_eq!(text(&desk, 2), "");
    // And back: what it typed into went, so nothing there either.
    prefixed(&mut desk, 'h');
    desk.focus = Focus::Input;
    assert_eq!(desk.panes.focused(), a);
    desk.key(x(KeyEventKind::Repeat));
    assert_eq!(text(&desk, 1), "xx");
    // A fresh press is its own.
    desk.key(x(KeyEventKind::Press));
    assert_eq!(text(&desk, 1), "xxx");
    // The desk itself giving the keys to the composer beside (as to a new
    // session as it arrives): not where it was pressed either.
    let (_, b) = desk.panes.find(Leaf::Conversation(id(2))).unwrap();
    desk.panes.focus(b);
    desk.key(x(KeyEventKind::Repeat));
    assert_eq!(text(&desk, 2), "");
}
