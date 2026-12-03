//! The SQLite and file stores against the shared port contracts, plus
//! creation, versioning and access rules.

use core_ports::{EventStore, IndexStore, PortError, SessionMeta};
use core_schema::event::{Event, Persisted, StateField};
use core_schema::ids::{FenceEpoch, Seq, SessionId, TurnId, UnixMillis};
use futures::executor::block_on;
use rusqlite::Connection;
use store_sqlite::{
    Access, FileBlobStore, INDEX_DB_VERSION, OpenError, SqliteEventStore, SqliteIndexStore,
    StoreRoot,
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
fn the_host_key_is_made_once_and_kept() {
    let (_dir, root) = root();
    let first = store_sqlite::HostTrust::open(&root, || [7; 32]).unwrap();
    assert_eq!(first.secret_key().unwrap(), [7; 32]);
    drop(first);
    let again = store_sqlite::HostTrust::open(&root, || panic!("made a second key")).unwrap();
    assert_eq!(again.secret_key().unwrap(), [7; 32]);
    drop(again);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(root.trust_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let conn = Connection::open(root.trust_path()).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);
    assert!(matches!(
        store_sqlite::HostTrust::open(&root, || [1; 32]),
        Err(OpenError::VersionMismatch { .. })
    ));
}

#[test]
fn the_trust_store_keeps_ring_crl_cards_and_registrations() {
    use store_sqlite::{CardStored, HostTrust, PushRegistration, Ring};
    let (_dir, root) = root();
    let mut trust = HostTrust::open(&root, || [7; 32]).unwrap();
    assert_eq!(trust.ring().unwrap(), None);
    let ring = Ring {
        root_key: [1; 32],
        host_cert: vec![2; 40],
        admin_cert: vec![3; 40],
    };
    trust
        .enroll(&ring, &[([4; 16], vec![3; 40])], b"crl-1")
        .unwrap();
    assert!(
        trust.enroll(&ring, &[], b"crl-1").is_err(),
        "enrolled twice"
    );
    assert_eq!(trust.ring().unwrap(), Some(ring));
    assert_eq!(trust.crl().unwrap(), Some(b"crl-1".to_vec()));

    // The merged CRL and the Admins its entries need.
    let issuers = [([5; 16], vec![5; 40]), ([4; 16], vec![3; 40])];
    trust.set_crl(b"crl-2", &issuers).unwrap();
    assert_eq!(trust.crl().unwrap(), Some(b"crl-2".to_vec()));
    assert_eq!(trust.admins().unwrap(), vec![vec![3; 40], vec![5; 40]]);

    // The newest card of each host.
    let stored = CardStored::Stored;
    let older = CardStored::Older;
    assert_eq!(trust.put_card(&[9; 32], 10, b"ten").unwrap(), stored);
    assert_eq!(trust.put_card(&[9; 32], 10, b"also ten").unwrap(), older);
    assert_eq!(trust.put_card(&[9; 32], 5, b"five").unwrap(), older);
    assert_eq!(trust.put_card(&[9; 32], 11, b"eleven").unwrap(), stored);
    assert_eq!(trust.put_card(&[8; 32], 1, b"other").unwrap(), stored);
    assert_eq!(
        trust.cards().unwrap(),
        vec![b"other".to_vec(), b"eleven".to_vec()]
    );
    trust.forget_card(&[8; 32]).unwrap();
    assert_eq!(trust.cards().unwrap(), vec![b"eleven".to_vec()]);

    // A token the push service dropped goes; a newer one stays.
    let registration = |token: &str| PushRegistration {
        device: [6; 32],
        token: token.to_owned(),
        push_key: [7; 32],
        kid: [8; 8],
        binding: vec![9; 64],
    };
    trust.register(&registration("old")).unwrap();
    trust.register(&registration("new")).unwrap();
    assert_eq!(trust.registrations().unwrap(), vec![registration("new")]);
    assert!(!trust.token_invalidated(&[6; 32], "old").unwrap());
    assert_eq!(trust.registrations().unwrap().len(), 1);
    assert!(trust.token_invalidated(&[6; 32], "new").unwrap());
    assert_eq!(trust.registrations().unwrap(), Vec::new());
    trust.register(&registration("again")).unwrap();
    trust.unregister(&[6; 32]).unwrap();
    assert_eq!(trust.registrations().unwrap(), Vec::new());

    // All of it survives a reopen.
    drop(trust);
    let trust = HostTrust::open(&root, || unreachable!()).unwrap();
    assert_eq!(trust.crl().unwrap(), Some(b"crl-2".to_vec()));
    assert_eq!(trust.cards().unwrap().len(), 1);
}
