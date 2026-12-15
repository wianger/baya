//! The feed reads on a log that changed while no worker of it was
//! followed: one that started and ended between two scans.

use std::time::Duration;

use core_ports::{EventStore as _, SessionMeta};
use core_schema::event::{Event, Persisted, StateField};
use core_schema::ids::{FenceEpoch, Seq, SessionId, TurnId, UnixMillis};
use core_schema::live::LiveBody;
use desktop_tui::feed::{Feed, Update};
use store_sqlite::{SqliteEventStore, StoreRoot};

fn title(seq: u64, text: &str) -> Persisted {
    Persisted {
        created_seq: Seq(1),
        updated_seq: Seq(seq),
        event: Event::StateUpdate(StateField::Title(text.to_owned())),
    }
}

fn meta(next: u64) -> SessionMeta {
    SessionMeta {
        fence_epoch: FenceEpoch(1),
        acp_version: 2,
        agent_session: None,
        next_seq: Seq(next),
        turn: TurnId(1),
        updated_at: UnixMillis(next),
    }
}

/// The feed's next update.
async fn next(updates: &mut tokio::sync::mpsc::UnboundedReceiver<Update>) -> Update {
    tokio::time::timeout(Duration::from_secs(10), updates.recv())
        .await
        .expect("the feed said nothing")
        .expect("the feed stopped")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_written_while_no_worker_was_followed_is_read_on() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let session = SessionId([3; 16]);
    let log = SqliteEventStore::create(&root, &testkit::contract::origin(session)).unwrap();
    log.write(vec![title(1, "first")], meta(2)).await.unwrap();

    let (_feed, mut updates) = Feed::start(dir.path().to_owned(), testkit::MemWorkerIpc::default());
    let Update::Loaded(loaded) = next(&mut updates).await else {
        panic!("the log was not loaded first");
    };
    assert_eq!(loaded.events, [title(1, "first")]);
    assert!(matches!(next(&mut updates).await, Update::Scanned));

    // Written with no worker to follow: the next scans read it, once.
    log.write(vec![title(2, "second")], meta(3)).await.unwrap();
    match next(&mut updates).await {
        Update::Said {
            session: s, body, ..
        } if s == session => {
            assert_eq!(*body, LiveBody::Event(title(2, "second")));
        }
        other => panic!("{other:?}"),
    }
    let again = tokio::time::timeout(Duration::from_secs(3), updates.recv()).await;
    assert!(again.is_err(), "read twice: {again:?}");
}
