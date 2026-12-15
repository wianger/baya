//! Property tests for the invariants of design §2: duplicated, reordered and
//! truncated-then-replayed event streams converge; display order follows
//! `created_seq`; turns and approvals behave as lattices; live text never
//! shows twice; terminal diffs never apply on the wrong base.

use std::collections::{BTreeMap, BTreeSet};

use core_reducer::{
    LiveOutcome, Session, SessionView, TermOutcome, Terminal, TimelineItem, TurnStatus,
};
use core_schema::event::{
    ApprovalContext, ApprovalRequested, ApprovalResolved, Block, BlockContent, Decision, Event,
    EventKey, MessageUpsert, Persisted, PromptQueued, Role, StateField, StopReason, ToolCallUpsert,
    ToolKind, ToolStatus,
};
use core_schema::ids::{
    BlockId, DeviceId, FenceEpoch, MessageId, PromptId, RequestId, Seq, StyleId, TermId,
    ToolCallId, TurnId, UnixMillis,
};
use core_schema::live::{LiveBlockKind, LiveBody, LiveDelta, LiveSnapshot};
use core_schema::term::{
    Cell, CellWidth, ChangedRow, Color, Cursor, CursorShape, Row, Run, Style, StyleEntry, TermDiff,
    TermFrame, TermModes, TermSnapshot, Underline,
};
use proptest::prelude::*;

// ---------------------------------------------------------------- history model

/// What a user or agent did; [`write_history`] turns it into the events the
/// session's single writer would persist.
#[derive(Clone, Debug)]
enum Op {
    Message(u8, String),
    Tool(u8, u8),
    Title(u8),
    BumpFence,
    Request(u8),
    Resolve(u8),
    StartTurn,
    EndTurn,
    Queue(u8, u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3u8, "[a-z]{0,6}").prop_map(|(k, t)| Op::Message(k, t)),
        (0..2u8, 0..4u8).prop_map(|(k, s)| Op::Tool(k, s)),
        (0..3u8).prop_map(Op::Title),
        Just(Op::BumpFence),
        (0..3u8).prop_map(Op::Request),
        (0..3u8).prop_map(Op::Resolve),
        Just(Op::StartTurn),
        Just(Op::EndTurn),
        (0..4u8, 0..3u8).prop_map(|(k, o)| Op::Queue(k, o)),
    ]
}

fn write_history(ops: &[Op]) -> Vec<Persisted> {
    let mut seq = 0;
    let mut created: BTreeMap<EventKey, Seq> = BTreeMap::new();
    let mut out = Vec::new();
    let mut fence = 0;
    let mut requests: BTreeMap<u8, FenceEpoch> = BTreeMap::new();
    let mut resolved = BTreeSet::new();
    let mut turn = 0;
    let mut running = false;
    let mut emit = |event: Event| {
        seq += 1;
        let created_seq = *created.entry(event.key()).or_insert(Seq(seq));
        out.push(Persisted {
            created_seq,
            updated_seq: Seq(seq),
            event,
        });
    };
    for op in ops {
        match op {
            Op::Message(k, text) => emit(Event::MessageUpsert(MessageUpsert {
                id: MessageId(format!("m{k}")),
                role: Role::Agent,
                blocks: vec![Block {
                    id: BlockId(0),
                    content: BlockContent::Text(text.clone()),
                }],
            })),
            Op::Tool(k, status) => emit(Event::ToolCallUpsert(tool(*k, *status))),
            Op::Title(m) => emit(Event::StateUpdate(StateField::Title(format!("title{m}")))),
            Op::BumpFence => {
                fence += 1;
                emit(Event::StateUpdate(StateField::FenceEpoch(FenceEpoch(
                    fence,
                ))));
            }
            Op::Request(k) if !requests.contains_key(k) => {
                requests.insert(*k, FenceEpoch(fence));
                emit(Event::ApprovalRequested(ApprovalRequested {
                    request_id: rid(*k),
                    fence_epoch: FenceEpoch(fence),
                    context: context(*k),
                }));
            }
            Op::Resolve(k) if requests.contains_key(k) && resolved.insert(*k) => {
                emit(Event::ApprovalResolved(ApprovalResolved {
                    request_id: rid(*k),
                    fence_epoch: requests[k],
                    by_device: Some(DeviceId::from_static("d7")),
                    decision: Decision::Selected("allow".to_owned()),
                }));
            }
            Op::StartTurn if !running => {
                turn += 1;
                running = true;
                emit(Event::TurnStarted {
                    turn: TurnId(turn),
                    at: UnixMillis(0),
                });
            }
            Op::EndTurn if running => {
                running = false;
                emit(Event::TurnEnded {
                    turn: TurnId(turn),
                    stop: Some(StopReason::EndTurn),
                    at: UnixMillis(0),
                    elapsed_ms: None,
                });
            }
            Op::Queue(k, offset) => emit(Event::PromptQueued(PromptQueued {
                id: PromptId([*k; 16]),
                turn_target: TurnId(turn + 1 + u32::from(*offset)),
                content: Vec::new(),
            })),
            _ => {}
        }
    }
    out
}

fn tool(k: u8, status: u8) -> ToolCallUpsert {
    ToolCallUpsert {
        id: ToolCallId(format!("t{k}")),
        name: None,
        title: format!("tool {k}"),
        kind: ToolKind::Execute,
        status: [
            ToolStatus::Pending,
            ToolStatus::InProgress,
            ToolStatus::Completed,
            ToolStatus::Failed,
        ][usize::from(status)]
        .clone(),
        locations: Vec::new(),
        content: Vec::new(),
        raw_input: None,
        raw_output: None,
    }
}

fn rid(k: u8) -> RequestId {
    RequestId([k; 16])
}

fn context(k: u8) -> ApprovalContext {
    ApprovalContext {
        tool_call: Some(ToolCallId(format!("t{k}"))),
        command: None,
        title: "run".to_owned(),
        summary: None,
        options: Vec::new(),
        expires_at: UnixMillis(0),
    }
}

fn fold(events: impl IntoIterator<Item = Persisted>) -> Session {
    events.into_iter().fold(Session::default(), Session::reduce)
}

/// The history, shuffled, with duplicates, after a truncated replay.
fn delivery() -> impl Strategy<Value = (Vec<Persisted>, Vec<Persisted>)> {
    prop::collection::vec(op(), 0..40).prop_flat_map(|ops| {
        let history = write_history(&ops);
        let n = history.len();
        (
            Just(history.clone()),
            prop::collection::vec(0..n.max(1), 0..n * 2 + 1),
            0..=n,
            Just(history).prop_shuffle(),
        )
            .prop_map(|(history, dup_idx, cut, shuffled)| {
                let mut stream: Vec<Persisted> = history[..cut].to_vec();
                stream.extend(shuffled);
                if !history.is_empty() {
                    stream.extend(dup_idx.into_iter().map(|i| history[i].clone()));
                }
                (history, stream)
            })
    })
}

/// A client told only what changed since it was last told: its view and
/// the revision it holds.
#[derive(Default)]
struct Follower(SessionView, u64);

impl Follower {
    /// Takes what changed in `session` and checks it now shows its view.
    fn follow(&mut self, session: &Session) -> Result<(), TestCaseError> {
        let changes = session.changes_since(self.1);
        self.1 = changes.rev;
        self.0.apply(changes);
        prop_assert_eq!(&self.0, &session.view());
        Ok(())
    }
}

proptest! {
    #[test]
    fn converges_under_duplication_reordering_and_replay((history, stream) in delivery()) {
        prop_assert_eq!(fold(stream).view(), fold(history).view());
    }

    #[test]
    fn what_changed_brings_a_follower_to_the_view((_, stream) in delivery()) {
        let mut session = Session::default();
        let mut follower = Follower::default();
        for event in stream {
            session = session.reduce(event);
            follower.follow(&session)?;
        }
    }

    #[test]
    fn timeline_follows_created_seq(ops in prop::collection::vec(op(), 0..40)) {
        let history = write_history(&ops);
        let mut expected = Vec::new();
        for p in &history {
            let key = p.event.key();
            let shown = matches!(
                key,
                EventKey::Message(_) | EventKey::ToolCall(_) | EventKey::ApprovalRequest(_) | EventKey::ApprovalResolution(_) | EventKey::TurnEnded(_)
            );
            if shown && !expected.contains(&key) {
                expected.push(key);
            }
        }
        let actual: Vec<EventKey> = fold(history)
            .view()
            .timeline
            .iter()
            .map(|item| match item {
                TimelineItem::Message(m) => EventKey::Message(m.id.clone()),
                TimelineItem::Event(e) => e.key(),
            })
            .collect();
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn turns_and_queue_respect_known_turns((history, stream) in delivery()) {
        let view = fold(stream).view();
        let ended = history.iter().filter_map(|p| match p.event {
            Event::TurnEnded { turn, .. } => Some(turn),
            _ => None,
        }).max();
        let started = history.iter().filter_map(|p| match p.event {
            Event::TurnStarted { turn, .. } => Some(turn),
            _ => None,
        }).max();
        // A prompt is delivered once its target turn has started or ended.
        for prompt in &view.queued_prompts {
            prop_assert!(started.max(ended).is_none_or(|t| prompt.turn_target > t));
        }
        match view.turn {
            TurnStatus::Running(t) => {
                prop_assert_eq!(Some(t), started);
                prop_assert!(ended.is_none_or(|e| t > e));
            }
            TurnStatus::Idle { last } => {
                prop_assert_eq!(last.map(|(t, _)| t), ended);
                prop_assert!(started <= ended);
            }
        }
    }

    #[test]
    fn resolutions_absorb_requests_and_stale_requests_never_pend((history, stream) in delivery()) {
        let view = fold(stream).view();
        let resolved: BTreeSet<RequestId> = history.iter().filter_map(|p| match &p.event {
            Event::ApprovalResolved(r) => Some(r.request_id),
            _ => None,
        }).collect();
        let fence = history.iter().filter_map(|p| match &p.event {
            Event::StateUpdate(StateField::FenceEpoch(e)) => Some(*e),
            _ => None,
        }).max();
        for pending in &view.pending_approvals {
            prop_assert!(!resolved.contains(&pending.request_id));
            prop_assert!(fence.is_none_or(|f| pending.fence_epoch >= f));
        }
    }
}

// ---------------------------------------------------------------- live text

#[derive(Clone, Debug)]
enum Wire {
    /// Delta number `i` (re)delivered.
    Delta(usize),
    /// The worker persisted the first `n` chunks.
    Persist(usize),
    /// The worker stopped.
    Stop,
}

fn message_text(session: &Session) -> Option<String> {
    session.view().timeline.iter().find_map(|item| match item {
        TimelineItem::Message(m) => m
            .blocks
            .first()
            .and_then(|b| b.content.text())
            .map(str::to_owned),
        TimelineItem::Event(_) => None,
    })
}

proptest! {
    #[test]
    fn live_text_never_ghosts_and_converges(
        chunks in prop::collection::vec("[a-zé中]{1,4}", 1..12),
        wire in prop::collection::vec(prop_oneof![
            (0..12usize).prop_map(Wire::Delta),
            (0..=12usize).prop_map(Wire::Persist),
            Just(Wire::Stop),
        ], 0..60),
    ) {
        let id = MessageId("m".to_owned());
        let full: String = chunks.concat();
        let prefix = |n: usize| chunks[..n.min(chunks.len())].concat();
        let persisted = |n: usize, seq: u64| Persisted {
            created_seq: Seq(1),
            updated_seq: Seq(seq),
            event: Event::MessageUpsert(MessageUpsert {
                id: id.clone(),
                role: Role::Agent,
                blocks: vec![Block { id: BlockId(0), content: BlockContent::Text(prefix(n)) }],
            }),
        };

        let mut session = Session::default();
        let mut follower = Follower::default();
        // The host has streamed `sent` chunks; deltas and persists never run ahead of it.
        let mut sent = 0;
        let mut seq = 1;
        for step in wire {
            let body = match step {
                // The worker went: what it streamed and never persisted
                // goes, and a follower sees it go.
                Wire::Stop => {
                    session = session.without_live();
                    follower.follow(&session)?;
                    continue;
                }
                Wire::Delta(i) => {
                    let i = i % chunks.len();
                    sent = sent.max(i + 1);
                    LiveBody::Delta(LiveDelta {
                        message_id: id.clone(),
                        block_id: BlockId(0),
                        kind: LiveBlockKind::Text,
                        byte_offset: u32::try_from(prefix(i).len()).unwrap(),
                        text: chunks[i].clone(),
                    })
                }
                Wire::Persist(n) => {
                    seq += 1;
                    LiveBody::Event(persisted(n.min(sent), seq))
                }
            };
            let outcome;
            (session, outcome) = session.apply_live(body);
            if let LiveOutcome::NeedSnapshot(m) = outcome {
                prop_assert_eq!(&m, &id);
                (session, _) = session.apply_live(LiveBody::Snapshot(LiveSnapshot {
                    message_id: id.clone(),
                    blocks: vec![Block { id: BlockId(0), content: BlockContent::Text(prefix(sent)) }],
                    as_of_seq: Seq(seq),
                }));
            }
            if let Some(text) = message_text(&session) {
                prop_assert!(full.starts_with(&text), "ghost text {text:?} not a prefix of {full:?}");
            }
            follower.follow(&session)?;
        }
        // The final persisted message settles everything.
        seq += 1;
        session = session.reduce(persisted(chunks.len(), seq));
        prop_assert_eq!(message_text(&session), Some(full));
        prop_assert_eq!(session.view(), fold([persisted(chunks.len(), seq)]).view());
    }
}

#[test]
fn delta_on_unknown_block_at_nonzero_offset_needs_a_snapshot() {
    let id = MessageId("m".to_owned());
    let (_, outcome) = Session::default().apply_live(LiveBody::Delta(LiveDelta {
        message_id: id.clone(),
        block_id: BlockId(3),
        kind: LiveBlockKind::Text,
        byte_offset: 5,
        text: "x".to_owned(),
    }));
    assert_eq!(outcome, LiveOutcome::NeedSnapshot(id));
}

#[test]
fn delta_of_another_kind_needs_a_snapshot() {
    let id = MessageId("m".to_owned());
    let open = |kind| {
        LiveBody::Delta(LiveDelta {
            message_id: id.clone(),
            block_id: BlockId(0),
            kind,
            byte_offset: 0,
            text: String::new(),
        })
    };
    let (session, first) = Session::default().apply_live(open(LiveBlockKind::Thinking));
    assert_eq!(first, LiveOutcome::Applied);
    let (_, second) = session.apply_live(LiveBody::Delta(LiveDelta {
        message_id: id.clone(),
        block_id: BlockId(0),
        kind: LiveBlockKind::Text,
        byte_offset: 0,
        text: "x".to_owned(),
    }));
    assert_eq!(second, LiveOutcome::NeedSnapshot(id));
}

// ---------------------------------------------------------------- terminal

const COLS: u16 = 6;
const ROWS: u16 = 3;

fn style() -> Style {
    Style {
        fg: Color::Default,
        bg: Color::Default,
        underline_color: Color::Default,
        underline: Underline::None,
        attrs: 0,
    }
}

fn row(text: &str) -> Row {
    let mut runs: Vec<Run> = text
        .chars()
        .map(|c| Run {
            cell: Cell {
                grapheme: c.to_string(),
                width: CellWidth::Narrow,
                style: StyleId(0),
            },
            count: 1,
        })
        .collect();
    let pad = COLS - u16::try_from(text.chars().count()).unwrap();
    if pad > 0 {
        runs.push(Run {
            cell: Cell {
                grapheme: String::new(),
                width: CellWidth::Narrow,
                style: StyleId(0),
            },
            count: pad,
        });
    }
    Row {
        runs,
        wrapped: false,
        links: Vec::new(),
    }
}

fn cursor() -> Cursor {
    Cursor {
        col: 0,
        row: 0,
        visible: true,
        blinking: false,
        shape: CursorShape::Block,
    }
}

fn modes() -> TermModes {
    TermModes {
        bits: 0,
        kitty_keyboard: 0,
    }
}

fn snapshot(frame_no: u64, lines: &[Row]) -> TermFrame {
    TermFrame::Snapshot(TermSnapshot {
        term_id: TermId(1),
        frame_no,
        cols: COLS,
        rows: ROWS,
        cursor: cursor(),
        modes: modes(),
        history: history(),
        styles: vec![StyleEntry {
            id: StyleId(0),
            style: style(),
        }],
        lines: lines.to_vec(),
        cell_px: core_schema::term::CellPx {
            width: 10,
            height: 20,
        },
        images: Vec::new(),
    })
}

proptest! {
    #[test]
    fn diffs_apply_only_on_their_base(
        edits in prop::collection::vec((0..ROWS, "[a-z]{0,6}"), 1..20),
        delivered in prop::collection::vec(any::<bool>(), 20),
    ) {
        // The host's authoritative frames 0..=n and the diffs between them.
        let mut frames = vec![vec![row(""); usize::from(ROWS)]];
        let mut diffs = Vec::new();
        for (i, (index, text)) in edits.iter().enumerate() {
            let mut next = frames.last().unwrap().clone();
            next[usize::from(*index)] = row(text);
            frames.push(next.clone());
            diffs.push(TermFrame::Diff(TermDiff {
                term_id: TermId(1),
                base_frame: i as u64,
                frame_no: i as u64 + 1,
                cursor: cursor(),
                modes: modes(),
                history: history(),
                styles: Vec::new(),
                changed: vec![ChangedRow { index: *index, row: row(text) }],
                images: None,
            }));
        }

        let (mut terminal, _) = Terminal::default().apply(snapshot(0, &frames[0]));
        for (i, diff) in diffs.into_iter().enumerate() {
            if !delivered[i] {
                continue;
            }
            let outcome;
            (terminal, outcome) = terminal.apply(diff);
            match outcome {
                TermOutcome::Applied => {}
                TermOutcome::NeedSnapshot => {
                    (terminal, _) = terminal.apply(snapshot(i as u64 + 1, &frames[i + 1]));
                }
                TermOutcome::Rejected(why) => prop_assert!(false, "rejected: {}", why),
                TermOutcome::Held => prop_assert!(false, "a diff held"),
            }
            let screen = terminal.screen().unwrap();
            let frame_no = usize::try_from(screen.frame_no).unwrap();
            prop_assert_eq!(&screen.lines, &frames[frame_no], "screen differs at frame {}", frame_no);
        }
    }
}

#[test]
fn inconsistent_frames_are_rejected() {
    let lines = vec![row(""); usize::from(ROWS)];
    let mut short = lines.clone();
    short.pop();
    assert_eq!(
        Terminal::default().apply(snapshot(0, &short)).1,
        TermOutcome::Rejected("line count differs from rows")
    );

    let (terminal, _) = Terminal::default().apply(snapshot(0, &lines));
    let diff = |changed: Vec<ChangedRow>, styles: Vec<StyleEntry>| {
        TermFrame::Diff(TermDiff {
            term_id: TermId(1),
            base_frame: 0,
            frame_no: 1,
            cursor: cursor(),
            modes: modes(),
            history: history(),
            styles,
            changed,
            images: None,
        })
    };
    let wide = Row {
        runs: vec![Run {
            cell: Cell {
                grapheme: "中".to_owned(),
                width: CellWidth::Wide,
                style: StyleId(0),
            },
            count: 4,
        }],
        wrapped: false,
        links: Vec::new(),
    };
    assert_eq!(
        terminal
            .clone()
            .apply(diff(
                vec![ChangedRow {
                    index: 0,
                    row: wide
                }],
                Vec::new()
            ))
            .1,
        TermOutcome::Rejected("row width differs from cols")
    );
    assert_eq!(
        terminal
            .clone()
            .apply(diff(
                vec![ChangedRow {
                    index: ROWS,
                    row: row("")
                }],
                Vec::new()
            ))
            .1,
        TermOutcome::Rejected("changed row outside the screen")
    );
    let restyled = StyleEntry {
        id: StyleId(0),
        style: Style {
            attrs: Style::BOLD,
            ..style()
        },
    };
    assert_eq!(
        terminal.apply(diff(Vec::new(), vec![restyled])).1,
        TermOutcome::Rejected("style redefined")
    );
}

#[test]
fn links_and_history_must_make_sense() {
    use core_schema::term::{History, Link, RowId};
    let link = |from, to, uri: &str| Link {
        from,
        to,
        uri: uri.to_owned(),
    };
    let linked = |links: Vec<Link>| {
        let mut lines = vec![row(""); usize::from(ROWS)];
        lines[0].links = links;
        Terminal::default().apply(snapshot(0, &lines)).1
    };
    assert_eq!(
        linked(vec![link(0, 2, "https://a"), link(2, COLS, "https://b")]),
        TermOutcome::Applied
    );
    for bad in [
        vec![link(2, 2, "https://a")],
        vec![link(0, COLS + 1, "https://a")],
        vec![link(0, 3, "https://a"), link(2, 4, "https://b")],
        vec![link(2, 4, "https://a"), link(0, 1, "https://b")],
    ] {
        assert_eq!(
            linked(bad),
            TermOutcome::Rejected("link outside the row or over another")
        );
    }
    assert_eq!(
        linked(vec![link(0, 1, "")]),
        TermOutcome::Rejected("link to no address or too long a one")
    );
    assert_eq!(
        linked(vec![link(
            0,
            1,
            &"x".repeat(core_schema::term::MAX_URI + 1)
        )]),
        TermOutcome::Rejected("link to no address or too long a one")
    );

    let TermFrame::Snapshot(mut backwards) = snapshot(0, &vec![row(""); usize::from(ROWS)]) else {
        unreachable!()
    };
    backwards.history = History {
        generation: 1,
        first: RowId(5),
        top: RowId(4),
        image_rev: 0,
    };
    assert_eq!(
        Terminal::default().apply(TermFrame::Snapshot(backwards)).1,
        TermOutcome::Rejected("history ends before it starts")
    );
}

fn history() -> core_schema::term::History {
    core_schema::term::History {
        generation: 0,
        first: core_schema::term::RowId(0),
        top: core_schema::term::RowId(0),
        image_rev: 0,
    }
}

fn image(source_width: u32) -> core_schema::term::ImageDraw {
    use core_schema::term::{CellRect, ImageDraw, ImageLayer, ImageRect};
    ImageDraw {
        key: core_schema::ids::ImageKey([1; 32]),
        image_width: 4,
        image_height: 4,
        source: ImageRect {
            x: 0,
            y: 0,
            width: source_width,
            height: 4,
        },
        x: -5,
        y: -40,
        width: 40,
        height: 40,
        clip: CellRect {
            col: 0,
            row: -2,
            cols: 4,
            rows: 2,
        },
        layer: ImageLayer::BelowText,
    }
}

#[test]
fn images_drawn_from_outside_themselves_or_too_many_are_rejected() {
    let blank = vec![row(""); usize::from(ROWS)];
    let with = |images: Vec<core_schema::term::ImageDraw>| {
        let TermFrame::Snapshot(mut s) = snapshot(0, &blank) else {
            unreachable!()
        };
        s.images = images;
        Terminal::default().apply(TermFrame::Snapshot(s)).1
    };
    // Partly above the screen is fine.
    assert_eq!(with(vec![image(4)]), TermOutcome::Applied);
    assert_eq!(
        with(vec![image(5)]),
        TermOutcome::Rejected("an image drawn from outside itself")
    );
    assert_eq!(
        with(vec![image(4); core_schema::term::MAX_IMAGE_DRAWS + 1]),
        TermOutcome::Rejected("too many images")
    );
    let TermFrame::Snapshot(mut sizeless) = snapshot(0, &blank) else {
        unreachable!()
    };
    sizeless.cell_px.height = 0;
    assert_eq!(
        Terminal::default().apply(TermFrame::Snapshot(sizeless)).1,
        TermOutcome::Rejected("cells without a size")
    );
}

/// A reply replaced while the phone was away (the replacement's blocks
/// take fresh IDs) shows only the replacement, not the text streamed
/// before it beside it.
#[test]
fn a_replaced_reply_leaves_no_old_live_block_behind() {
    use core_schema::event::{Event, MessageUpsert, Persisted, Role};
    let id = MessageId("m".to_owned());
    let (session, _) = Session::default().apply_live(LiveBody::Delta(LiveDelta {
        message_id: id.clone(),
        block_id: BlockId(0),
        kind: LiveBlockKind::Text,
        byte_offset: 0,
        text: "partial".to_owned(),
    }));
    let replaced = Persisted {
        created_seq: Seq(1),
        updated_seq: Seq(2),
        event: Event::MessageUpsert(MessageUpsert {
            id: id.clone(),
            role: Role::Agent,
            blocks: vec![Block {
                id: BlockId(1),
                content: BlockContent::Text("replacement".to_owned()),
            }],
        }),
    };
    let session = session.reduce(replaced.clone());
    assert_eq!(all_text(&session), "replacement");
    // And a block above it, still streaming, stays.
    let (session, outcome) = session.apply_live(LiveBody::Delta(LiveDelta {
        message_id: id,
        block_id: BlockId(2),
        kind: LiveBlockKind::Text,
        byte_offset: 0,
        text: " more".to_owned(),
    }));
    assert_eq!(outcome, LiveOutcome::Applied);
    let session = session.reduce(replaced);
    assert_eq!(all_text(&session), "replacement more");
}

/// Every block's text of the session's first message, in order.
fn all_text(session: &Session) -> String {
    session
        .view()
        .timeline
        .iter()
        .find_map(|item| match item {
            TimelineItem::Message(m) => Some(
                m.blocks
                    .iter()
                    .filter_map(|b| b.content.text())
                    .collect::<String>(),
            ),
            TimelineItem::Event(_) => None,
        })
        .unwrap_or_default()
}
