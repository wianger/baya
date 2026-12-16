//! The SQLite and file stores against the shared port contracts, plus
//! creation, versioning and access rules.

use core_ports::{EventStore, IndexStore, PortError, SessionMeta};
use core_schema::event::{Block, BlockContent, Event, MessageUpsert, Persisted, Role, StateField};
use core_schema::ids::{BlockId, FenceEpoch, MessageId, Seq, SessionId, TurnId, UnixMillis};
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
        let read = reader.read_since(Seq(0), 10, usize::MAX).await.unwrap();
        assert_eq!(read.events, vec![title(1)]);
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
            reopened
                .read_since(Seq(0), 10, usize::MAX)
                .await
                .unwrap()
                .events,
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
    conn.execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let err = SqliteEventStore::open(&root, ID, Access::Writer).unwrap_err();
    assert!(matches!(err, OpenError::VersionMismatch { .. }), "{err}");
    assert!(err.to_string().contains("collie reset-store"), "{err}");

    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE info SET events_hash = ?1",
        [&core_schema::EVENTS_HASH[..]],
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
    assert_eq!(root.stale_stores().unwrap(), []);

    let conn = Connection::open(root.session_path(old)).unwrap();
    conn.execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();
    drop(conn);
    let bytes = std::fs::read(root.session_path(old)).unwrap();

    let stale = root.stale_stores().unwrap();
    let sessions: Vec<_> = stale.iter().map(|s| s.session).collect();
    assert_eq!(sessions, [old]);
    assert!(
        stale[0].mismatch.found.starts_with("events 0000"),
        "{:?}",
        stale[0]
    );
    // Looking changed nothing.
    assert_eq!(std::fs::read(root.session_path(old)).unwrap(), bytes);

    for store in &stale {
        store.remove().unwrap();
    }
    assert!(!root.session_path(old).exists());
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
                titles: core_schema::event::Titles {
                    agent: Some("t".to_owned()),
                    user: None,
                },
                agent: "a".to_owned(),
                workspace: core_schema::collab::Workspace {
                    mode: core_schema::collab::WorkspaceMode::Direct,
                    path: "w".to_owned(),
                    base: None,
                    dirs: Vec::new(),
                    source: None,
                },
                parent: None,
                budget: None,
                run: None,
                agent_session: None,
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
fn a_reader_searches_the_index_beside_collied() {
    let (_dir, root) = root();
    // No index yet, then one from another build: both are "not there".
    assert_eq!(
        store_sqlite::search_index(&root, "anything", 10),
        Err(PortError::NotFound)
    );
    block_on(async {
        let index = SqliteIndexStore::open(&root).unwrap();
        index
            .upsert_session(core_ports::SessionEntry {
                id: ID,
                titles: core_schema::event::Titles {
                    agent: Some("t".to_owned()),
                    user: None,
                },
                agent: "a".to_owned(),
                workspace: core_schema::collab::Workspace {
                    mode: core_schema::collab::WorkspaceMode::Direct,
                    path: "w".to_owned(),
                    base: None,
                    dirs: Vec::new(),
                    source: None,
                },
                parent: None,
                budget: None,
                run: None,
                agent_session: None,
                max_updated_seq: Seq(1),
                updated_at: UnixMillis(1),
            })
            .await
            .unwrap();
        index
            .index_text(
                ID,
                vec![(
                    MessageId("m1".to_owned()),
                    "the reader finds 中文 too".to_owned(),
                )],
            )
            .await
            .unwrap();
        // collied still has it open: the reader shares its WAL.
        let hits = store_sqlite::search_index(&root, "中文", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session, ID);
        assert_eq!(hits[0].message.0, "m1");
        assert_eq!(
            store_sqlite::search_index(&root, "READER", 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store_sqlite::search_index(&root, "absent", 10).unwrap(),
            Vec::new()
        );
        drop(index);
    });
    let conn = Connection::open(root.index_path()).unwrap();
    conn.pragma_update(None, "user_version", INDEX_DB_VERSION + 1)
        .unwrap();
    drop(conn);
    assert_eq!(
        store_sqlite::search_index(&root, "reader", 10),
        Err(PortError::NotFound)
    );
}

/// What a host keeps is its user's alone: the data directory, everything
/// made in it, and every database and blob, whatever the umask, and even
/// when the directory was made open beforehand.
#[cfg(unix)]
#[test]
fn a_hosts_data_is_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let (_dir, root) = root();
    std::fs::create_dir_all(root.path()).unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

    let index = SqliteIndexStore::open(&root).unwrap();
    drop(SqliteEventStore::create(&root, &contract::origin(ID)).unwrap());
    let blob = block_on(core_ports::BlobStore::put(
        &FileBlobStore::new(root.blobs_dir()),
        b"secret".to_vec(),
        "text/plain".to_owned(),
    ))
    .unwrap();
    root.keep_host(core_schema::ids::DeviceId::from_static("h1"))
        .unwrap();
    drop(index);

    for dir in [
        root.path().to_owned(),
        root.sessions_dir(),
        root.blobs_dir(),
    ] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    let blob = root.blob_path(blob.hash);
    for file in [
        root.index_path(),
        root.session_path(ID),
        root.host_path(),
        blob.clone(),
    ] {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
    assert_eq!(mode(blob.parent().unwrap()), 0o700);
}

/// An imported session's log appears with its history in it, or not at
/// all: refused events leave no file behind, and the session can be
/// imported again.
#[test]
fn an_imported_log_appears_whole_or_not_at_all() {
    let (_dir, root) = root();
    let origin = contract::origin(ID);
    let bound = SessionMeta {
        agent_session: Some("agent-1".to_owned()),
        ..meta(3)
    };
    // `next_seq` below an event's seq: refused.
    let refused = SqliteEventStore::import(&root, &origin, &[title(5)], &bound);
    assert!(
        matches!(refused, Err(OpenError::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(root.session_ids().unwrap(), Vec::<SessionId>::new());
    let leftovers = std::fs::read_dir(root.sessions_dir()).unwrap().count();
    assert_eq!(leftovers, 0, "no draft is left behind");

    let store = SqliteEventStore::import(&root, &origin, &[title(2)], &bound).unwrap();
    block_on(async {
        assert_eq!(
            store_sqlite::read_all(&store).await.unwrap(),
            vec![title(2)]
        );
        assert_eq!(store.meta().await.unwrap(), Some(bound.clone()));
    });
    assert!(matches!(
        SqliteEventStore::import(&root, &origin, &[title(2)], &bound),
        Err(OpenError::Exists(_))
    ));
}

/// A page of large events stops at its bytes, the next one left unread:
/// 400 KiB each, ten fit in 4 MiB.
#[test]
fn a_page_of_large_events_stops_at_its_bytes() {
    let (_dir, root) = root();
    block_on(async {
        let store = SqliteEventStore::create(&root, &contract::origin(ID)).unwrap();
        let large = |seq: u64| Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event: Event::MessageUpsert(MessageUpsert {
                id: MessageId(format!("m{seq}")),
                role: Role::Agent,
                blocks: vec![Block {
                    id: BlockId(0),
                    content: BlockContent::Text("x".repeat(400 << 10)),
                }],
            }),
        };
        store
            .write((1..=20).map(large).collect(), meta(21))
            .await
            .unwrap();
        let page = store.read_since(Seq(0), 4096, 4 << 20).await.unwrap();
        assert_eq!(page.events.len(), 10);
        assert!(page.more);
        let rest = store.read_since(Seq(10), 4096, 4 << 20).await.unwrap();
        assert_eq!((rest.events.len(), rest.more), (10, false));
    });
}

#[test]
fn leftovers_are_drafts_and_the_write_ahead_files_of_logs_gone() {
    let (_dir, root) = root();
    let log = SqliteEventStore::create(&root, &contract::origin(ID)).unwrap();
    let sessions = root.sessions_dir();
    let named = |session: SessionId, rest: &str| {
        let path = sessions.join(format!("{}.db{rest}", core_schema::hex::hex(&session.0)));
        std::fs::write(&path, b"").unwrap();
        path
    };
    let other = SessionId([0x0f; 16]);
    let mut expected = vec![
        (ID, named(ID, ".draft-7-3")),
        (ID, named(ID, ".draft-7-3-wal")),
        (other, named(other, "-wal")),
        (other, named(other, "-shm")),
        (other, named(other, "-journal")),
    ];
    expected.sort();
    // Not leftovers: the open log's own write-ahead files, and names not
    // a session's.
    assert!(
        sessions
            .join(format!("{}.db-wal", core_schema::hex::hex(&ID.0)))
            .exists()
    );
    std::fs::write(sessions.join("notes.db-wal"), b"").unwrap();
    std::fs::write(sessions.join("readme"), b"").unwrap();
    assert_eq!(root.leftovers().unwrap(), expected);
    drop(log);
}
