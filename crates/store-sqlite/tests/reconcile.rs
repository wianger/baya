//! Reconcile rebuilds exactly the drifted index entries from the logs.

use core_ports::{EventStore, IndexStore, SessionMeta};
use core_schema::event::{Block, BlockContent, Event, MessageUpsert, Persisted, Role, StateField};
use core_schema::ids::{BlockId, FenceEpoch, MessageId, Seq, SessionId, TurnId, UnixMillis};
use futures::executor::block_on;
use rusqlite::Connection;
use store_sqlite::{ReconcileError, SqliteEventStore, SqliteIndexStore, StoreRoot, reconcile};

fn meta(next: u64) -> SessionMeta {
    SessionMeta {
        fence_epoch: FenceEpoch(1),
        acp_version: 2,
        agent_session: None,
        next_seq: Seq(next),
        turn: TurnId(1),
        updated_at: UnixMillis(10 * next),
    }
}

fn title(seq: u64, text: &str) -> Persisted {
    Persisted {
        created_seq: Seq(1),
        updated_seq: Seq(seq),
        event: Event::StateUpdate(StateField::Title(text.to_owned())),
    }
}

fn message(seq: u64, id: &str, blocks: &[&str]) -> Persisted {
    Persisted {
        created_seq: Seq(seq),
        updated_seq: Seq(seq),
        event: Event::MessageUpsert(MessageUpsert {
            id: MessageId(id.to_owned()),
            role: Role::User,
            blocks: blocks
                .iter()
                .zip(0..)
                .map(|(text, id)| Block {
                    id: BlockId(id),
                    content: BlockContent::Text((*text).to_owned()),
                })
                .collect(),
        }),
    }
}

#[test]
fn reconcile_rebuilds_drift_and_drops_orphans() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let (a, b) = (SessionId([0xa; 16]), SessionId([0xb; 16]));
    block_on(async {
        let log_a = SqliteEventStore::create(&root, &testkit::contract::origin(a)).unwrap();
        log_a
            .write(
                vec![
                    title(1, "迁移存储层"),
                    message(2, "q", &["first line", "second line"]),
                ],
                meta(3),
            )
            .await
            .unwrap();
        let log_b = SqliteEventStore::create(&root, &testkit::contract::origin(b)).unwrap();
        log_b
            .write(vec![message(1, "q", &["hello world"])], meta(2))
            .await
            .unwrap();

        let index = SqliteIndexStore::open(&root).unwrap();
        let report = reconcile(&root, &index).await.unwrap();
        assert_eq!(report.rebuilt, vec![a, b]);
        let sessions = index.sessions().await.unwrap();
        assert_eq!(sessions[0].id, a, "most recently updated first");
        assert_eq!(sessions[0].title, "迁移存储层");
        assert_eq!(sessions[0].max_updated_seq, Seq(2));
        assert_eq!(sessions[0].updated_at, UnixMillis(30));
        assert_eq!(sessions[1].agent, "claude");
        assert_eq!(
            index.search("line\nsecond", 10).await.unwrap().len(),
            1,
            "blocks joined by lines"
        );

        let again = reconcile(&root, &index).await.unwrap();
        assert_eq!((again.rebuilt.len(), again.unchanged), (0, 2));

        // b grows; a's log disappears.
        log_b
            .write(vec![message(2, "r", &["goodbye moon"])], meta(3))
            .await
            .unwrap();
        drop((log_a, log_b));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", root.session_path(a).display()));
        }
        let report = reconcile(&root, &index).await.unwrap();
        assert_eq!(
            (report.rebuilt, report.removed, report.unchanged),
            (vec![b], vec![a], 0)
        );
        assert_eq!(index.search("moon", 10).await.unwrap().len(), 1);
        assert_eq!(
            index.search("迁移", 10).await.unwrap().len(),
            0,
            "a's text left with it"
        );
    });
}

#[test]
fn a_log_from_another_build_stops_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let id = SessionId([0xc; 16]);
    drop(SqliteEventStore::create(&root, &testkit::contract::origin(id)).unwrap());
    Connection::open(root.session_path(id))
        .unwrap()
        .execute("UPDATE info SET schema_hash = zeroblob(32)", [])
        .unwrap();
    let index = SqliteIndexStore::open(&root).unwrap();
    assert!(matches!(
        block_on(reconcile(&root, &index)),
        Err(ReconcileError::Open(
            store_sqlite::OpenError::VersionMismatch { .. }
        ))
    ));
}
