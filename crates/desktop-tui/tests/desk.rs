//! The desktop's model and what it draws, fed by hand.

use core_ports::SessionOrigin;
use core_schema::collab::{Workspace, WorkspaceMode};
use core_schema::event::{
    ApprovalContext, ApprovalKind, ApprovalOption, ApprovalRequested, Block, BlockContent, Event,
    MessageUpsert, Persisted, Role, ToolCallUpsert, ToolContent, ToolKind, ToolStatus,
};
use core_schema::ids::{
    BlockId, FenceEpoch, MessageId, RequestId, Seq, SessionId, ToolCallId, TurnId, UnixMillis,
};
use core_schema::live::{LiveBlockKind, LiveBody, LiveDelta};
use desktop_tui::feed::{Loaded, Update};
use desktop_tui::model::{Desk, Effect, Focus};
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
        },
        parent: None,
        budget: None,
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
            desktop_tui::view::draw(frame, desk, &mut desktop_tui::view::Painter::default());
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
        loaded(1, 5, vec![Event::TurnStarted { turn: TurnId(1) }, asking()]),
        UnixMillis(5),
    );
    let rows = screen(&desk, 100, 30);
    assert!(shows(&rows, "Decision needed"), "{rows:#?}");
    assert!(shows(&rows, "1 Allow"), "{rows:#?}");
    assert!(shows(&rows, "2 Deny"), "{rows:#?}");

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

    // While writing, a digit is text and Alt+digit decides.
    desk.focus = Focus::Input;
    assert_eq!(desk.key(key(KeyCode::Char('1'))), NONE);
    assert_eq!(desk.tab().unwrap().input.text(), "1");
    assert!(matches!(
        desk.key(alt(KeyCode::Char('1'))).as_slice(),
        [Effect::Resolve { option, .. }] if option == "allow"
    ));
}

#[test]
fn enter_steers_a_running_turn_and_alt_enter_queues() {
    let mut desk = Desk::default();
    desk.update(
        loaded(1, 5, vec![Event::TurnStarted { turn: TurnId(3) }]),
        UnixMillis(5),
    );
    desk.focus = Focus::Input;
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE, "nothing to send");
    typed(&mut desk, "also the docs");
    assert_eq!(
        desk.key(key(KeyCode::Enter)),
        [Effect::Steer {
            session: id(1),
            turn: TurnId(3),
            text: "also the docs".to_owned()
        }]
    );
    assert!(desk.tab().unwrap().input.is_empty());
    typed(&mut desk, "then deploy");
    assert_eq!(
        desk.key(alt(KeyCode::Enter)),
        [Effect::Prompt {
            session: id(1),
            text: "then deploy".to_owned()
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
            text: "hello".to_owned()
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
        loaded(2, 10, vec![Event::TurnStarted { turn: TurnId(1) }]),
        UnixMillis(0),
    );
    desk.update(loaded(3, 20, vec![asking()]), UnixMillis(0));
    desk.update(loaded(4, 40, Vec::new()), UnixMillis(0));
    assert_eq!(desk.order(), [id(3), id(2), id(4), id(1)]);
    // Something said in an idle session brings it up among the idle.
    desk.update(
        Update::Said {
            session: id(1),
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
    let delta = |offset: u32, text: &str| Update::Said {
        session: id(1),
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
