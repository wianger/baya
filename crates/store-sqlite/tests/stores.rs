//! The SQLite and file stores against the shared port contracts, plus
//! creation, versioning and access rules.

use core_ports::{EventStore, IndexStore, PortError, SessionMeta};
use core_schema::event::{Event, Persisted, StateField};
use core_schema::ids::{FenceEpoch, Seq, SessionId, TurnId, UnixMillis};
use futures::executor::block_on;
use rusqlite::Connection;
use store_sqlite::{
    Access, FileBlobStore, HostPush, INDEX_DB_VERSION, OpenError, SqliteEventStore,
    SqliteIndexStore, StaleStore, StoreRoot,
};
use testkit::contract;

const ID: SessionId = SessionId([0x5e; 16]);

fn root() -> (tempfile::TempDir, StoreRoot) {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path().join("data"));
    (dir, root)
}

fn title(seq: u64) -> Persisted {
    Persisted {
        created_seq: Seq(1),
        updated_seq: Seq(seq),
        event: Event::StateUpdate(StateField::Title(format!("title {seq}"))),
    }
}

fn meta(next: u64) -> SessionMeta {
    SessionMeta {
        fence_epoch: FenceEpoch(1),
        acp_version: 2,
        agent_session: None,
        next_seq: Seq(next),
        turn: TurnId(0),
        updated_at: UnixMillis(next),
    }
}

#[test]
fn sqlite_stores_meet_the_contracts() {
    let (_dir, root) = root();
    block_on(async {
        let events = SqliteEventStore::create(&root, &contract::origin(ID)).unwrap();
        contract::event_store(&events).await;
        contract::index_store(&SqliteIndexStore::open(&root).unwrap()).await;
        contract::blob_store(&FileBlobStore::new(root.blobs_dir())).await;
    });
}

#[test]
fn logs_persist_and_readers_cannot_write() {
    let (_dir, root) = root();
    block_on(async {
        let writer = SqliteEventStore::create(&root, &contract::origin(ID)).unwrap();
        writer.write(vec![title(1)], meta(2)).await.unwrap();
        let reader = SqliteEventStore::open(&root, ID, Access::Reader).unwrap();
        assert_eq!(reader.origin(), &contract::origin(ID));
        assert_eq!(reader.read_since(Seq(0), 10).await.unwrap(), vec![title(1)]);
        assert!(matches!(
            reader.write(vec![title(2)], meta(3)).await,
            Err(PortError::Refused(_))
        ));
        // The writer's later commits are visible to an open reader.
        writer.write(vec![title(2)], meta(3)).await.unwrap();
        assert_eq!(reader.max_updated_seq().await.unwrap(), Some(Seq(2)));
        drop((writer, reader));

        let reopened = SqliteEventStore::open(&root, ID, Access::Writer).unwrap();
        assert_eq!(reopened.meta().await.unwrap(), Some(meta(3)));
        assert_eq!(
            reopened.read_since(Seq(0), 10).await.unwrap(),
            vec![title(2)]
        );
    });
}

#[test]
fn creation_is_exclusive_and_opening_needs_the_file() {
    let (_dir, root) = root();
    assert!(matches!(
        SqliteEventStore::open(&root, ID, Access::Reader),
        Err(OpenError::Missing(_))
    ));
    let _first = SqliteEventStore::create(&root, &contract::origin(ID)).unwrap();
    assert!(matches!(
        SqliteEventStore::create(&root, &contract::origin(ID)),
        Err(OpenError::Exists(_))
    ));
}

#[test]
fn logs_from_another_build_are_refused() {
    let (_dir, root) = root();
    drop(SqliteEventStore::create(&root, &contract::origin(ID)).unwrap());
    let path = root.session_path(ID);

    let conn = Connection::open(&path).unwrap();
    conn.execute("UPDATE info SET schema_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let err = SqliteEventStore::open(&root, ID, Access::Writer).unwrap_err();
    assert!(matches!(err, OpenError::VersionMismatch { .. }), "{err}");
    assert!(err.to_string().contains("cockpit reset-store"), "{err}");

    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE info SET schema_hash = ?1",
        [&core_schema::SCHEMA_HASH[..]],
    )
    .unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    assert!(matches!(
        SqliteEventStore::open(&root, ID, Access::Reader),
        Err(OpenError::VersionMismatch { .. })
    ));
}

#[test]
fn stale_stores_are_listed_without_touching_them_and_removed_whole() {
    let (_dir, root) = root();
    assert_eq!(root.stale_stores().unwrap(), []);
    let old = SessionId([0x01; 16]);
    drop(SqliteEventStore::create(&root, &contract::origin(old)).unwrap());
    drop(SqliteEventStore::create(&root, &contract::origin(ID)).unwrap());
    drop(HostPush::open(&root).unwrap());
    assert_eq!(root.stale_stores().unwrap(), []);

    let conn = Connection::open(root.session_path(old)).unwrap();
    conn.execute("UPDATE info SET schema_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let conn = Connection::open(root.push_path()).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    let bytes = std::fs::read(root.session_path(old)).unwrap();

    let stale = root.stale_stores().unwrap();
    let stores: Vec<_> = stale.iter().map(|s| s.store).collect();
    assert_eq!(stores, [StaleStore::Session(old), StaleStore::Push]);
    assert_eq!(stale[1].mismatch.found, "layout 99");
    // Looking changed nothing.
    assert_eq!(std::fs::read(root.session_path(old)).unwrap(), bytes);

    for store in &stale {
        store.remove().unwrap();
    }
    assert!(!root.session_path(old).exists());
    assert!(!root.push_path().exists());
    assert_eq!(root.session_ids().unwrap(), [ID]);
    assert_eq!(root.stale_stores().unwrap(), []);
    SqliteEventStore::open(&root, ID, Access::Reader).unwrap();
}

#[test]
fn a_log_under_the_wrong_name_is_corrupt() {
    let (_dir, root) = root();
    drop(SqliteEventStore::create(&root, &contract::origin(ID)).unwrap());
    let other = SessionId([1; 16]);
    std::fs::rename(root.session_path(ID), root.session_path(other)).unwrap();
    assert!(matches!(
        SqliteEventStore::open(&root, other, Access::Reader),
        Err(OpenError::Corrupt { .. })
    ));
}

#[test]
fn an_index_from_another_build_is_recreated_empty() {
    let (_dir, root) = root();
    block_on(async {
        let index = SqliteIndexStore::open(&root).unwrap();
        index
            .upsert_session(core_ports::SessionEntry {
                id: ID,
                title: "t".to_owned(),
                agent: "a".to_owned(),
                workspace: core_schema::collab::Workspace {
                    mode: core_schema::collab::WorkspaceMode::Direct,
                    path: "w".to_owned(),
                    base: None,
                },
                parent: None,
                budget: None,
                max_updated_seq: Seq(1),
                updated_at: UnixMillis(1),
            })
            .await
            .unwrap();
        drop(index);
        let conn = Connection::open(root.index_path()).unwrap();
        conn.pragma_update(None, "user_version", INDEX_DB_VERSION + 1)
            .unwrap();
        drop(conn);
        let index = SqliteIndexStore::open(&root).unwrap();
        assert_eq!(index.sessions().await.unwrap(), Vec::new());
    });
}

#[test]
fn push_registrations_are_kept_apart_and_private() {
    use core_schema::ids::{DeviceId, UnixMillis};
    use store_sqlite::{HostPush, PushRegistration};
    let (_dir, root) = root();
    let mut push = HostPush::open(&root).unwrap();
    let phone = DeviceId::from_static("nPhone1CNTRL");
    let tablet = DeviceId::from_static("nTablet1CNTRL");
    let registration = |device, token: &str, at| PushRegistration {
        device,
        token: token.to_owned(),
        push_key: [7; 32],
        kid: [8; 8],
        updated_at: UnixMillis(at),
    };
    assert!(!format!("{:?}", registration(phone, "secret-token", 1)).contains("secret-token"));

    // A token the push service dropped goes; a newer one stays.
    push.register(&registration(phone, "old", 1)).unwrap();
    push.register(&registration(phone, "new", 2)).unwrap();
    assert_eq!(
        push.registrations().unwrap(),
        vec![registration(phone, "new", 2)]
    );
    assert!(!push.token_invalidated(phone, "old").unwrap());
    assert!(push.token_invalidated(phone, "new").unwrap());
    assert_eq!(push.registrations().unwrap(), Vec::new());

    // Devices that left the network go.
    push.register(&registration(phone, "p", 3)).unwrap();
    push.register(&registration(tablet, "t", 3)).unwrap();
    assert_eq!(push.retain(&[tablet].into()).unwrap(), vec![phone]);
    assert_eq!(
        push.registrations().unwrap(),
        vec![registration(tablet, "t", 3)]
    );

    // It survives a reopen, and the index does not hold it.
    drop(push);
    let push = HostPush::open(&root).unwrap();
    assert_eq!(push.registrations().unwrap().len(), 1);
    drop(push);
    std::fs::remove_file(root.index_path()).ok();
    assert_eq!(
        HostPush::open(&root)
            .unwrap()
            .registrations()
            .unwrap()
            .len(),
        1
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(root.push_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let conn = Connection::open(root.push_path()).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    assert!(matches!(
        HostPush::open(&root),
        Err(OpenError::VersionMismatch { .. })
    ));
}
