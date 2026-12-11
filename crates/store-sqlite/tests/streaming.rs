//! Acceptance (design P2): after a 100 000-token stream every message is one
//! row, in the right order, written in a bounded number of transactions.

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{EventStore, SessionMeta};
use core_reducer::{Session, TimelineItem};
use core_schema::event::{
    Block, BlockContent, Event, EventKey, MessageUpsert, Persisted, Role, StopReason,
    ToolCallUpsert, ToolKind, ToolStatus,
};
use core_schema::ids::{
    BlockId, FenceEpoch, MessageId, Seq, SessionId, ToolCallId, TurnId, UnixMillis,
};
use futures::executor::block_on;
use store_sqlite::{SqliteEventStore, StoreRoot, WriteBatcher, read_all};

const TOKENS: usize = 100_000;
const MESSAGES: usize = 40;
const TOKEN_INTERVAL: Duration = Duration::from_millis(3);
const PIECES: [&str; 6] = ["foo ", "中文", "é", "🙂", "bar\n", "x"];

/// The single-writer side of an acp-worker: assigns sequence numbers,
/// batches, writes.
struct Worker {
    store: SqliteEventStore,
    batcher: WriteBatcher,
    /// Each entity as it is now.
    entities: BTreeMap<EventKey, Persisted>,
    next_seq: u64,
    turn: u32,
    writes: usize,
    now: Duration,
}

impl Worker {
    fn seq(&mut self) -> Seq {
        self.next_seq += 1;
        Seq(self.next_seq - 1)
    }

    async fn flush(&mut self) {
        if self.batcher.is_empty() {
            return;
        }
        let meta = SessionMeta {
            fence_epoch: FenceEpoch(1),
            acp_version: 2,
            agent_session: None,
            next_seq: Seq(self.next_seq),
            turn: TurnId(self.turn),
            updated_at: UnixMillis(u64::try_from(self.now.as_millis()).unwrap()),
        };
        let mut batch: Vec<Persisted> = self
            .batcher
            .take()
            .iter()
            .map(|key| self.entities[key].clone())
            .collect();
        batch.sort_by_key(|p| p.updated_seq);
        self.store.write(batch, meta).await.unwrap();
        self.writes += 1;
    }

    /// A new entity: created now.
    async fn emit_new(&mut self, event: Event) {
        self.emit(Seq(self.next_seq), event, None).await;
    }

    /// `streamed`: the bytes a streamed chunk added.
    async fn emit(&mut self, created_seq: Seq, event: Event, streamed: Option<usize>) {
        // The worker's timer fires before the next event if a batch is due.
        if self.batcher.is_due(self.now) {
            self.flush().await;
        }
        let updated_seq = self.seq();
        let key = event.key();
        let persisted = Persisted {
            created_seq,
            updated_seq,
            event,
        };
        self.entities.insert(key.clone(), persisted);
        if self.batcher.push(key, streamed, self.now) {
            self.flush().await;
        }
    }
}

fn message(id: usize, text: &str) -> Event {
    Event::MessageUpsert(MessageUpsert {
        id: MessageId(format!("m{id}")),
        role: Role::Agent,
        blocks: vec![Block {
            id: BlockId(0),
            content: BlockContent::Text(text.to_owned()),
        }],
    })
}

fn tool(id: usize) -> Event {
    Event::ToolCallUpsert(ToolCallUpsert {
        id: ToolCallId(format!("t{id}")),
        name: None,
        title: format!("tool {id}"),
        kind: ToolKind::Read,
        status: ToolStatus::Completed,
        locations: Vec::new(),
        content: Vec::new(),
        raw_input: None,
        raw_output: None,
    })
}

fn turn_started(turn: u32) -> Event {
    Event::TurnStarted {
        turn: TurnId(turn),
        at: UnixMillis(0),
    }
}

fn turn_ended(turn: u32) -> Event {
    Event::TurnEnded {
        turn: TurnId(turn),
        stop: Some(StopReason::EndTurn),
        at: UnixMillis(0),
        elapsed_ms: None,
    }
}

#[test]
fn a_long_stream_is_one_row_per_message_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let origin = testkit::contract::origin(SessionId([9; 16]));
    let mut worker = Worker {
        store: SqliteEventStore::create(&root, &origin).unwrap(),
        batcher: WriteBatcher::default(),
        entities: BTreeMap::new(),
        next_seq: 1,
        turn: 0,
        writes: 0,
        now: Duration::ZERO,
    };
    let mut expected = Vec::new();
    let mut streamed_bytes = 0;
    let mut other_events = 0;

    block_on(async {
        for m in 0..MESSAGES {
            if m % 10 == 0 {
                worker.turn += 1;
                worker.emit_new(turn_started(worker.turn)).await;
                other_events += 1;
            }
            let created = Seq(worker.next_seq);
            let mut text = String::new();
            for t in 0..TOKENS / MESSAGES {
                worker.now += TOKEN_INTERVAL;
                let piece = PIECES[(m + t) % PIECES.len()];
                text.push_str(piece);
                streamed_bytes += piece.len();
                worker
                    .emit(created, message(m, &text), Some(piece.len()))
                    .await;
            }
            expected.push(format!("m{m}"));
            worker.emit_new(tool(m)).await;
            expected.push(format!("t{m}"));
            other_events += 1;
            if m % 10 == 9 {
                worker.emit_new(turn_ended(worker.turn)).await;
                other_events += 1;
            }
        }
        worker.flush().await;

        // One row per message.
        let conn = rusqlite::Connection::open(root.session_path(SessionId([9; 16]))).unwrap();
        let rows: i64 = conn
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'MessageUpsert'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, i64::try_from(MESSAGES).unwrap());

        // Display order and final text.
        let events = read_all(&worker.store).await.unwrap();
        let view = events
            .into_iter()
            .fold(Session::default(), Session::reduce)
            .view();
        // A turn's end stands where it ended; this test orders the rest.
        let shown: Vec<_> = view
            .timeline
            .iter()
            .filter(|item| !matches!(item, TimelineItem::Event(Event::TurnEnded { .. })))
            .collect();
        let order: Vec<String> = shown
            .iter()
            .map(|item| match item {
                TimelineItem::Message(m) => m.id.0.clone(),
                TimelineItem::Event(Event::ToolCallUpsert(t)) => t.id.0.clone(),
                TimelineItem::Event(other) => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(order, expected);
        let TimelineItem::Message(last) = shown[shown.len() - 2] else {
            panic!("message expected");
        };
        let tokens = TOKENS / MESSAGES;
        let m = MESSAGES - 1;
        let text: String = (0..tokens)
            .map(|t| PIECES[(m + t) % PIECES.len()])
            .collect();
        assert_eq!(last.blocks[0].content.text(), Some(text.as_str()));
    });

    // Writes are bounded by time and bytes, not by tokens.
    let elapsed = TOKEN_INTERVAL * u32::try_from(TOKENS).unwrap();
    let by_time = usize::try_from(elapsed.as_millis() / 250).unwrap();
    let by_bytes = streamed_bytes / store_sqlite::MAX_BATCH_BYTES;
    assert!(
        worker.writes <= by_time + by_bytes + other_events + 1,
        "{} writes for {TOKENS} tokens (time {by_time}, bytes {by_bytes}, others {other_events})",
        worker.writes
    );
}
