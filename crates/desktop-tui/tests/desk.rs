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
use desktop_tui::feed::{Loaded, Update};
use desktop_tui::input::Draft;
use desktop_tui::model::{Desk, Effect, Focus, Worker};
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

fn loaded(n: u8, touched: u64, events: Vec<Event>) -> Update {
    Update::Loaded(Box::new(Loaded {
        origin: origin(n),
        events: log(events),
        touched: UnixMillis(touched),
    }))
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
    let mut desk = Desk::default();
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

    // A digit out of range does nothing; one in range decides.
    assert_eq!(desk.key(key(KeyCode::Char('3'))), NONE);
    let effects = desk.key(key(KeyCode::Char('2')));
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
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
    desk.call_failed("the worker went".to_owned());

    // While writing, a digit is text and Alt+digit decides.
    desk.focus = Focus::Input;
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
    assert_eq!(desk.tab().unwrap().input.text(), "1");
    assert!(matches!(
        desk.key(alt(KeyCode::Char('1'))).as_slice(),
        [Effect::Resolve { option, .. }] if option == "allow"
    ));
}

/// A session with a turn running that asks for a decision.
fn deciding() -> Desk {
    let mut desk = Desk::default();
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
    assert!(!shows(&rows, "Allow"), "{rows:#?}");
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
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
    let mut desk = Desk::default();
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
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        [Effect::Steer {
            session: id(1),
            turn: TurnId(3),
            draft: draft("also the docs")
        }]
    );
    assert!(desk.tab().unwrap().input.is_empty());
    typed(&mut desk, "then deploy");
    assert_eq!(
        desk.key(alt(KeyCode::Enter)),
        [Effect::Prompt {
            session: id(1),
            draft: draft("then deploy"),
            again: None,
        }]
    );
    // Shift+Enter is a new line, not a send.
    typed(&mut desk, "a");
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        NONE
    );
    typed(&mut desk, "b");
    assert_eq!(desk.tab().unwrap().input.text(), "a\nb");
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
    let mut desk = Desk::default();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "hello");
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        [Effect::Prompt {
            session: id(1),
            draft: draft("hello"),
            again: None,
        }]
    );
    assert_eq!(
        desk.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        NONE,
        "nothing runs"
    );
}

#[test]
fn sessions_asking_come_first_then_running_then_the_newest() {
    let mut desk = Desk::default();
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
    // Only a worker that runs makes a session asking or running.
    assert_eq!(desk.order(), [id(4), id(1), id(3), id(2)]);
    followed(&mut desk, 2);
    followed(&mut desk, 3);
    assert_eq!(desk.order(), [id(3), id(2), id(4), id(1)]);
    // Something said in an idle session brings it up among the idle.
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
    assert_eq!(desk.order(), [id(3), id(2), id(1), id(4)]);
}

#[test]
fn a_run_member_says_its_run_and_which_sample_it_is() {
    let mut desk = Desk::default();
    let mut member = origin(1);
    member.run = Some(RunMember {
        run: RunId([0xab; 16]),
        ordinal: 1,
    });
    desk.update(
        Update::Loaded(Box::new(Loaded {
            origin: member,
            events: Vec::new(),
            touched: UnixMillis(1),
        })),
        UnixMillis(0),
    );
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(0));
    let rows = screen(&desk, 100, 12);
    assert!(shows(&rows, "claude · app1 · run ababab/2"), "{rows:#?}");
    // A session of no run says nothing of runs.
    assert!(shows(&rows, "claude · app2"), "{rows:#?}");
    assert!(!shows(&rows, "app2 · run"), "{rows:#?}");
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
    desk.laid_out(painter.shown, painter.offered.clone());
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
    let mut desk = Desk::default();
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
    assert!(
        shows(&rows, "more"),
        "the rest is counted on the border: {rows:#?}"
    );
    // Paging reaches the middle, which was out of reach before.
    desk.key(key(KeyCode::PageDown));
    let rows = frame(&mut desk, &mut painter);
    assert!(!shows(&rows, "line 1 "), "{rows:#?}");
    assert!(shows(&rows, "↑"), "{rows:#?}");
    // To its end, and only then on to the next item.
    for _ in 0..20 {
        desk.key(key(KeyCode::PageDown));
        frame(&mut desk, &mut painter);
        if desk.tabs[&id(1)].cursor == Some(2) {
            break;
        }
    }
    assert_eq!(desk.tabs[&id(1)].cursor, Some(2), "moved on past the end");
    // Back up: into the long one from its bottom.
    desk.key(key(KeyCode::PageUp));
    let rows = frame(&mut desk, &mut painter);
    assert_eq!(desk.tabs[&id(1)].cursor, Some(1));
    assert!(shows(&rows, "line 60"), "its bottom: {rows:#?}");
    // A half page back keeps most of what showed.
    desk.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let rows = frame(&mut desk, &mut painter);
    assert!(!shows(&rows, "line 60"), "{rows:#?}");
    assert!(shows(&rows, "line 55"), "{rows:#?}");
}

#[test]
fn paging_up_while_following_starts_from_the_newest_bottom() {
    let mut desk = Desk::default();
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
    assert_eq!(desk.tabs[&id(1)].cursor, Some(1), "still the newest item");
    assert!(
        !shows(&rows, "row 60") && shows(&rows, "row 55"),
        "{rows:#?}"
    );
}

#[test]
fn tool_calls_unfold_and_copy_as_what_they_are() {
    let mut desk = Desk::default();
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
    let mut desk = Desk::default();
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
    let mut desk = Desk::default();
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
    let mut desk = Desk::default();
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
    // Every change asks again; digits are the query's, not a decision.
    assert_eq!(
        press(&mut desk, KeyCode::Char('1')),
        [Effect::Search {
            asked: 1,
            query: "1".to_owned()
        }]
    );
    press(&mut desk, KeyCode::Backspace);
    assert_eq!(desk.search.as_ref().unwrap().asked, 2);
    let mut asked = 2;
    for c in "parse".chars() {
        asked += 1;
        assert_eq!(
            press(&mut desk, KeyCode::Char(c)),
            [Effect::Search {
                asked,
                query: "parse"
                    .chars()
                    .take(usize::try_from(asked - 2).unwrap())
                    .collect()
            }]
        );
    }
    // An answer to an older query is dropped.
    desk.found(asked - 1, Ok(vec![hit(2, "x", "stale")]));
    assert_eq!(desk.search.as_ref().unwrap().hits, []);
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
    assert_eq!(desk.selected, Some(id(1)));
    let tab = desk.tab().unwrap();
    let at = tab.cursor.expect("the message is under the cursor");
    assert!(matches!(
        &tab.view.timeline[at],
        core_reducer::TimelineItem::Message(m) if m.id.0 == "a1"
    ));
}

#[test]
fn a_search_without_an_index_says_why_and_esc_closes_it() {
    let mut desk = Desk::default();
    desk.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    press(&mut desk, KeyCode::Char('x'));
    desk.found(1, Err("No search index yet: collied builds it.".to_owned()));
    let screen = screen(&desk, 80, 10).join("\n");
    assert!(screen.contains("No search index yet"), "{screen}");
    assert_eq!(press(&mut desk, KeyCode::Esc), NONE);
    assert_eq!((desk.search.is_none(), desk.focus), (true, Focus::Sessions));
}

#[test]
fn a_refused_prompt_goes_back_into_the_input() {
    let mut desk = Desk::default();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    desk.focus = Focus::Input;
    typed(&mut desk, "first");
    assert_eq!(desk.key(key(KeyCode::Enter)).len(), 1);
    typed(&mut desk, "second");
    desk.unsent(id(1), draft("first"), "the worker refused", None);
    // Sent again as it was, with what was typed since after it.
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        [Effect::Prompt {
            session: id(1),
            draft: draft("first\nsecond"),
            again: None,
        }]
    );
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
    let mut desk = Desk::default();
    desk.update(loaded(1, 5, Vec::new()), UnixMillis(5));
    assert_eq!(desk.key(ctrl('g')), NONE);
    assert!(
        desk.troubles
            .last()
            .is_some_and(|t| t.contains("no repository"))
    );

    let mut worktree = origin(2);
    worktree.workspace.mode = WorkspaceMode::Worktree;
    worktree.workspace.base = Some("1a2b3c4d".to_owned());
    desk.update(
        Update::Loaded(Box::new(Loaded {
            origin: worktree,
            events: Vec::new(),
            touched: UnixMillis(9),
        })),
        UnixMillis(9),
    );
    desk.selected = Some(id(2));
    let source = ChangesSource {
        dir: "/src/app2".to_owned(),
        base: "1a2b3c4d".to_owned(),
        landed: None,
    };
    let listing = desk.key(ctrl('g'));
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

    assert_eq!(desk.key(key(KeyCode::Esc)), NONE);
    assert_eq!(
        (desk.focus, desk.changes.is_none()),
        (Focus::Sessions, true)
    );
}

/// An `@` where a word starts asks for the session's files; Tab picks the
/// one under the cursor into the editor, and the prompt sent carries it
/// in its place.
#[test]
fn a_picked_file_goes_with_the_prompt() {
    use core_schema::event::BlockContent;
    use core_schema::prompt::{FileRef, Part};

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
    let mut desk = Desk::default();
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
    assert_eq!(desk.tab().unwrap().input.text(), "see a@b @src/lib.rs ");
    typed(&mut desk, "now");
    let sent = desk.key(key(KeyCode::Enter));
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

/// Esc closes the picker for the query typed, which goes on as text.
#[test]
fn a_closed_picker_stays_closed_for_its_query() {
    let mut desk = Desk::default();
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

/// A window narrower than the list leaves the terminal pane no cells: it
/// asks for no size, as the terminal cannot have none.
#[test]
fn a_pane_with_no_cells_asks_for_no_size() {
    let mut desk = Desk::default();
    desk.pane = desktop_tui::model::Pane::Terminals;
    desk.shell = Some(desktop_tui::model::Shell {
        term: core_schema::ids::TermId(1),
        screen: None,
        ended: None,
        images: Vec::new(),
    });
    let mut painter = Painter::default();
    let mut terminal = Terminal::new(TestBackend::new(32, 14)).unwrap();
    terminal
        .draw(|frame| desktop_tui::view::draw(frame, &desk, &mut painter))
        .unwrap();
    assert_eq!(painter.shell_size, None);
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal
        .draw(|frame| desktop_tui::view::draw(frame, &desk, &mut painter))
        .unwrap();
    assert!(
        painter
            .shell_size
            .is_some_and(|(cols, rows)| cols > 0 && rows > 0)
    );
}

fn term(n: u32) -> core_ports::TermInfo {
    core_ports::TermInfo {
        id: core_schema::ids::TermId(n),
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

/// One session, caught up with its worker.
fn one(events: Vec<Event>) -> Desk {
    let mut desk = Desk::default();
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
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.key(ctrl('t'));
    assert_eq!(press(&mut desk, KeyCode::Enter), [Effect::RunShell]);
    // Asked twice, it starts once.
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
    desk.key(ctrl('t'));
    assert_eq!(desk.terms_news(News::Started(term(1))), NONE);
    assert_eq!(desk.focus, Focus::Sessions);
    assert_eq!(press(&mut desk, KeyCode::Char('x')), NONE);
    // It is listed, to be opened when wanted.
    assert_eq!(desk.terms.len(), 1);
}

#[test]
fn keys_reach_a_shell_only_once_its_screen_is_in() {
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.key(ctrl('t'));
    press(&mut desk, KeyCode::Enter);
    assert_eq!(
        desk.terms_news(News::Started(term(1))),
        [Effect::Attach(core_schema::ids::TermId(1))]
    );
    assert_eq!(desk.focus, Focus::Shell);
    assert!(!desk.shell_ready());
    assert_eq!(press(&mut desk, KeyCode::Char('x')), NONE);
    assert_eq!(desk.paste("text"), NONE);
}

#[test]
fn the_terminal_under_the_cursor_stays_under_it() {
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = one(Vec::new());
    desk.key(ctrl('t'));
    desk.terms_news(News::Listed(vec![term(2), term(3)]));
    press(&mut desk, KeyCode::Down);
    desk.terms_news(News::Changed(term(1)));
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Attach(TermId(3))]
    );
    press(&mut desk, KeyCode::Char('\u{1d}'));
    // Gone from under the cursor: Enter starts nothing in its place.
    let mut desk = one(Vec::new());
    desk.key(ctrl('t'));
    desk.terms_news(News::Listed(vec![term(2), term(3)]));
    press(&mut desk, KeyCode::Down);
    desk.terms_news(News::Removed(TermId(3)));
    assert_eq!(press(&mut desk, KeyCode::Enter), NONE);
    press(&mut desk, KeyCode::Up);
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Attach(TermId(2))]
    );
}

#[test]
fn a_paste_goes_only_into_an_editor_that_shows() {
    let mut desk = one(Vec::new());
    desk.key(ctrl('t'));
    assert_eq!(desk.paste("for a shell"), NONE);
    desk.key(ctrl('t'));
    assert_eq!(desk.tab().unwrap().input.text(), "");
    desk.paste("for the agent");
    assert_eq!(desk.focus, Focus::Input);
    assert_eq!(desk.tab().unwrap().input.text(), "for the agent");
}

#[test]
fn a_session_deleted_elsewhere_keeps_its_text_and_never_passes_it_on() {
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.selected = Some(id(1));
    press(&mut desk, KeyCode::Enter);
    typed(&mut desk, "only for one");
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    typed(&mut desk, ", still");
    assert_eq!(desk.selected, Some(id(1)));
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Copy("only for one, still".to_owned())]
    );
    assert!(desk.tab().unwrap().gone);
    // An empty one goes, and the keys go to the list, not to another.
    let mut desk = one(Vec::new());
    desk.update(loaded(2, 2, Vec::new()), UnixMillis(2));
    desk.selected = Some(id(1));
    press(&mut desk, KeyCode::Enter);
    desk.update(Update::Removed(id(1)), UnixMillis(5));
    assert_eq!(desk.focus, Focus::Sessions);
    typed(&mut desk, "x");
    assert_eq!(desk.tab().unwrap().input.text(), "");
}

#[test]
fn text_refused_after_its_session_went_is_put_on_the_clipboard() {
    let mut desk = one(Vec::new());
    assert_eq!(
        desk.unsent(id(9), draft("lost?"), "no worker", None),
        [Effect::Copy("lost?".to_owned())]
    );
}

#[test]
fn enter_picks_only_an_answer_to_what_is_typed_now() {
    let dir = tempfile::tempdir().unwrap();
    let roots = vec![dir.path().to_owned()];
    std::fs::write(dir.path().join("alpha.rs"), "").unwrap();
    let mut desk = one(Vec::new());
    press(&mut desk, KeyCode::Enter);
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
    assert_eq!(desk.tab().unwrap().input.mentions(), []);
    // Escape closes the picker; Enter then sends the text as it is.
    press(&mut desk, KeyCode::Esc);
    assert!(matches!(
        press(&mut desk, KeyCode::Enter).as_slice(),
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
        desk.search.as_ref().unwrap().hits,
        [] as [core_ports::SearchHit; 0]
    );
    // Hits of "b" stay while "bc" is asked; Enter opens none of them.
    desk.found(second, Ok(vec![hit(1, "m", "b")]));
    typed(&mut desk, "c");
    press(&mut desk, KeyCode::Enter);
    assert_eq!(desk.focus, Focus::Search);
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
    assert!(desk.tab().unwrap().running().is_some());
    desk.update(stopped(1, 1, None), UnixMillis(5));
    assert!(!shows(&screen(&desk, 90, 20), "stored unsaved"));
    let tab = desk.tab().unwrap();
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
    assert_eq!(desk.tab().unwrap().worker, Worker::Joining);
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
    assert_eq!(desk.tab().unwrap().worker, Worker::Live);
}

#[test]
fn a_worker_that_cannot_be_joined_says_why_and_stops_joining() {
    let mut desk = Desk::default();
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
    assert_eq!(desk.tab().unwrap().worker, Worker::Stopped);
    assert!(desk.troubles.iter().any(|t| t.contains("in time")));
}

#[test]
fn a_prompt_that_may_have_been_taken_goes_again_under_its_id_only_unchanged() {
    use core_schema::ids::PromptId;
    let mut desk = one(Vec::new());
    desk.focus = Focus::Input;
    typed(&mut desk, "build it");
    assert_eq!(press(&mut desk, KeyCode::Enter).len(), 1);
    assert_eq!(desk.tab().unwrap().sending(), 1);
    assert!(shows(&screen(&desk, 80, 24), "sending…"));
    desk.unsent(
        id(1),
        draft("build it"),
        "the session's worker is gone",
        Some(PromptId([5; 16])),
    );
    assert_eq!(desk.tab().unwrap().sending(), 0);
    assert!(shows(&screen(&desk, 80, 24), "maybe not sent"));
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Prompt {
            session: id(1),
            draft: draft("build it"),
            again: Some(PromptId([5; 16])),
        }]
    );
    // Changed, it is another prompt.
    desk.unsent(id(1), draft("build it"), "gone", Some(PromptId([5; 16])));
    typed(&mut desk, " now");
    assert_eq!(
        press(&mut desk, KeyCode::Enter),
        [Effect::Prompt {
            session: id(1),
            draft: draft("build it now"),
            again: None,
        }]
    );
    desk.delivered(id(1));
    assert_eq!(desk.tab().unwrap().sending(), 0);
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
    let mut desk = Desk::default();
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
    let mut desk = Desk::default();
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
    let mut desk = Desk::default();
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
    desk.selected = Some(id(3));
    desk.key(ctrl('t'));
    desk.key(ctrl('o'));
    assert_eq!((desk.selected, desk.focus), (Some(id(2)), Focus::Decision));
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
    assert_eq!(kept.sessions[0].1.sending, [draft("sent")]);
    // Closing while sending asks first.
    desk.key(ctrl('q'));
    assert!(!desk.quit);
    desk.key(ctrl('q'));
    assert!(desk.quit);

    // The next desk puts it back once the session is read.
    let mut next = Desk::default();
    next.restore(kept.clone());
    assert_eq!(next.kept(), kept);
    next.update(loaded(1, 1, Vec::new()), UnixMillis(1));
    assert_eq!(next.tab().unwrap().input.text(), "sent\nhalf");
    assert!(
        next.troubles
            .iter()
            .any(|t| t.contains("may have been sent"))
    );
    // Kept text of a session gone meanwhile goes on the clipboard.
    let mut gone = Desk::default();
    gone.restore(kept);
    assert_eq!(
        gone.update(Update::Scanned, UnixMillis(1)),
        [Effect::Copy("sent\n\nhalf".to_owned())]
    );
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
