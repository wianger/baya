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
        assert_eq!(sessions[0].titles.shown(), Some("迁移存储层"));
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
        .execute("UPDATE info SET events_hash = zeroblob(32)", [])
        .unwrap();
    let index = SqliteIndexStore::open(&root).unwrap();
    assert!(matches!(
        block_on(reconcile(&root, &index)),
        Err(ReconcileError::Open(
            store_sqlite::OpenError::VersionMismatch { .. }
        ))
    ));
}

#[test]
fn a_deleted_index_comes_back_with_the_lineage() {
    use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode};
    use core_schema::ids::DeviceId;
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let host = DeviceId::from_static("d17");
    let (parent, child) = (SessionId([0x1; 16]), SessionId([0x2; 16]));
    let at = |session| SessionRef { host, session };
    // A root and its child.
    let root_origin = core_ports::SessionOrigin {
        session: parent,
        agent: "claude".to_owned(),
        workspace: Workspace {
            mode: WorkspaceMode::Direct,
            path: "/src/app".to_owned(),
            base: None,
            dirs: Vec::new(),
            source: None,
        },
        parent: None,
        budget: None,
        run: None,
        created_at: UnixMillis(1),
    };
    let child_origin = core_ports::SessionOrigin {
        session: child,
        agent: "codex".to_owned(),
        workspace: Workspace {
            mode: WorkspaceMode::Worktree,
            path: "/data/workspaces/worktrees/02".to_owned(),
            base: Some("abc123".to_owned()),
            dirs: Vec::new(),
            source: None,
        },
        parent: Some(at(parent)),
        budget: Some(SpawnBudget {
            remaining_depth: 2,
            root: at(parent),
        }),
        run: Some(core_schema::run::RunMember {
            run: core_schema::ids::RunId([4; 16]),
            ordinal: 1,
        }),
        created_at: UnixMillis(2),
    };
    block_on(async {
        drop(SqliteEventStore::create(&root, &root_origin).unwrap());
        drop(SqliteEventStore::create(&root, &child_origin).unwrap());
        let index = SqliteIndexStore::open(&root).unwrap();
        reconcile(&root, &index).await.unwrap();
        index
            .apply_claims(vec![("port:8080".to_owned(), Some(child))])
            .await
            .unwrap();
        drop(index);

        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", root.index_path().display()));
        }
        let index = SqliteIndexStore::open(&root).unwrap();
        assert!(index.was_recreated());
        let report = reconcile(&root, &index).await.unwrap();
        assert_eq!(report.rebuilt.len(), 2);
        let sessions = index.sessions().await.unwrap();
        let found = |id| sessions.iter().find(|e| e.id == id).unwrap();
        assert_eq!(
            (found(parent).run, found(child).run),
            (None, child_origin.run)
        );
        assert_eq!(
            (
                found(parent).parent,
                found(parent).budget,
                &found(parent).workspace
            ),
            (None, None, &root_origin.workspace)
        );
        assert_eq!(
            (
                found(child).parent,
                found(child).budget,
                &found(child).workspace
            ),
            (
                child_origin.parent,
                child_origin.budget,
                &child_origin.workspace
            )
        );
        // Claims are what live workers report: gone with the index, learned
        // again from the workers.
        assert_eq!(index.claims().await.unwrap(), Vec::new());
    });
}

/// An index's entries (id, titles, how far, when) and texts (session,
/// message, text).
type Held = (
    Vec<(Vec<u8>, (Option<String>, Option<String>), i64, i64)>,
    Vec<(Vec<u8>, String, String)>,
);

/// Everything an index holds of its sessions, read from its file.
fn held(root: &StoreRoot) -> Held {
    let db = Connection::open(root.index_path()).unwrap();
    let entries = db
        .prepare(
            "SELECT id, title, user_title, max_updated_seq, updated_at FROM sessions ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?), r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let texts = db
        .prepare("SELECT session, message, text FROM message_text ORDER BY session, message")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    (entries, texts)
}

#[test]
fn an_update_indexes_what_a_rebuild_does() {
    use store_sqlite::{Access, rebuild_session, update_session};
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let fresh = tempfile::tempdir().unwrap();
    let fresh = StoreRoot::new(fresh.path());
    let id = SessionId([0xd; 16]);
    let grown = |seq, id: &str, created, blocks: &[(u32, &str)]| Persisted {
        created_seq: Seq(created),
        updated_seq: Seq(seq),
        event: Event::MessageUpsert(MessageUpsert {
            id: MessageId(id.to_owned()),
            role: Role::Agent,
            blocks: blocks
                .iter()
                .map(|(id, text)| Block {
                    id: BlockId(*id),
                    content: BlockContent::Text((*text).to_owned()),
                })
                .collect(),
        }),
    };
    let steps: Vec<Vec<Persisted>> = vec![
        vec![],
        vec![title(1, "first title"), message(2, "q", &["a question"])],
        vec![grown(3, "r", 3, &[(0, "half")])],
        // The reply grows; its blocks come out of order.
        vec![grown(4, "r", 3, &[(1, "second"), (0, "half an answer")])],
        vec![Persisted {
            created_seq: Seq(5),
            updated_seq: Seq(5),
            event: Event::TurnEnded {
                turn: TurnId(1),
                stop: Some(core_schema::event::StopReason::EndTurn),
                at: UnixMillis(0),
                elapsed_ms: None,
            },
        }],
        // Retitled to nothing, the question emptied.
        vec![title(6, ""), grown(7, "q", 2, &[])],
        vec![],
    ];
    block_on(async {
        let log = SqliteEventStore::create(&root, &testkit::contract::origin(id)).unwrap();
        let index = SqliteIndexStore::open(&root).unwrap();
        let mut next = 1;
        for (step, events) in steps.into_iter().enumerate() {
            next += events.len() as u64;
            log.write(events, meta(next)).await.unwrap();
            update_session(&log, &index).await.unwrap();

            let reader = SqliteEventStore::open(&root, id, Access::Reader).unwrap();
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", fresh.index_path().display()));
            }
            let rebuilt = SqliteIndexStore::open(&fresh).unwrap();
            rebuild_session(&reader, &rebuilt).await.unwrap();
            drop(rebuilt);
            assert_eq!(held(&root), held(&fresh), "after step {step}");
        }
        assert_eq!(index.search("answer", 10).await.unwrap().len(), 1);
        assert_eq!(index.search("question", 10).await.unwrap(), Vec::new());

        // An entry ahead of its log is indexed from the whole log.
        let mut ahead = index.session(id).await.unwrap().unwrap();
        ahead.max_updated_seq = Seq(99);
        ahead.titles.agent = Some("wrong".to_owned());
        index.upsert_session(ahead).await.unwrap();
        update_session(&log, &index).await.unwrap();
        assert_eq!(held(&root), held(&fresh));
    });
}

/// An index whose text writes fail: a rebuild stopped between its entry
/// and its text.
struct TextFails(SqliteIndexStore);

impl IndexStore for TextFails {
    async fn upsert_session(&self, entry: core_ports::SessionEntry) -> core_ports::PortResult<()> {
        self.0.upsert_session(entry).await
    }
    async fn remove_session(&self, id: SessionId) -> core_ports::PortResult<()> {
        self.0.remove_session(id).await
    }
    async fn sessions(&self) -> core_ports::PortResult<Vec<core_ports::SessionEntry>> {
        self.0.sessions().await
    }
    async fn session(
        &self,
        id: SessionId,
    ) -> core_ports::PortResult<Option<core_ports::SessionEntry>> {
        self.0.session(id).await
    }
    fn index_text(
        &self,
        _: SessionId,
        _: Vec<(MessageId, String)>,
    ) -> impl Future<Output = core_ports::PortResult<()>> + Send {
        std::future::ready(Err(core_ports::PortError::Io(
            "the disk is full".to_owned(),
        )))
    }
    async fn search(
        &self,
        query: &str,
        limit: u32,
    ) -> core_ports::PortResult<Vec<core_ports::SearchHit>> {
        self.0.search(query, limit).await
    }
    async fn claims(&self) -> core_ports::PortResult<Vec<(String, SessionId)>> {
        self.0.claims().await
    }
    async fn deliveries(
        &self,
    ) -> core_ports::PortResult<
        Vec<(
            core_schema::collab::SessionRef,
            SessionId,
            core_ports::Reached,
        )>,
    > {
        self.0.deliveries().await
    }
    async fn record_delivery(
        &self,
        caller: core_schema::collab::SessionRef,
        target: SessionId,
        reached: core_ports::Reached,
    ) -> core_ports::PortResult<()> {
        self.0.record_delivery(caller, target, reached).await
    }
    async fn apply_claims(
        &self,
        changes: Vec<(String, Option<SessionId>)>,
    ) -> core_ports::PortResult<()> {
        self.0.apply_claims(changes).await
    }
    async fn replace_claims(
        &self,
        session: SessionId,
        resources: Vec<String>,
    ) -> core_ports::PortResult<()> {
        self.0.replace_claims(session, resources).await
    }
}

/// A rebuild that stops before the text leaves an entry the next reconcile
/// rebuilds, never one that says it is up to date without its text.
#[test]
fn a_rebuild_stopped_before_its_text_is_done_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let a = SessionId([0xa; 16]);
    block_on(async {
        let log = SqliteEventStore::create(&root, &testkit::contract::origin(a)).unwrap();
        log.write(vec![message(1, "q", &["needle in a log"])], meta(2))
            .await
            .unwrap();
        let failing = TextFails(SqliteIndexStore::open(&root).unwrap());
        assert!(store_sqlite::rebuild_session(&log, &failing).await.is_err());
        drop((failing, log));

        let index = SqliteIndexStore::open(&root).unwrap();
        let report = reconcile(&root, &index).await.unwrap();
        assert_eq!(report.rebuilt, vec![a]);
        assert_eq!(index.search("needle", 10).await.unwrap().len(), 1);
    });
}

/// The agent session the index says `a` is bound to.
async fn bound(index: &SqliteIndexStore, a: SessionId) -> Option<String> {
    index
        .session(a)
        .await
        .unwrap()
        .and_then(|e| e.agent_session)
}

/// A worker binds its session to the agent's own one in the log's meta,
/// with no event of its own: the index follows, by an update and by
/// reconcile, and keeps it across a rebuild.
#[test]
fn the_binding_to_the_agents_session_reaches_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = StoreRoot::new(dir.path());
    let a = SessionId([0xa; 16]);
    block_on(async {
        let log = SqliteEventStore::create(&root, &testkit::contract::origin(a)).unwrap();
        log.write(vec![title(1, "t")], meta(2)).await.unwrap();
        let index = SqliteIndexStore::open(&root).unwrap();
        store_sqlite::update_session(&log, &index).await.unwrap();
        assert_eq!(bound(&index, a).await, None);

        let with = |id: &str| SessionMeta {
            agent_session: Some(id.to_owned()),
            ..meta(2)
        };
        log.write(Vec::new(), with("agent-1")).await.unwrap();
        store_sqlite::update_session(&log, &index).await.unwrap();
        assert_eq!(bound(&index, a).await.as_deref(), Some("agent-1"));

        // collied was not running when it changed.
        log.write(Vec::new(), with("agent-2")).await.unwrap();
        let report = reconcile(&root, &index).await.unwrap();
        assert_eq!(report.rebuilt, vec![a]);
        assert_eq!(bound(&index, a).await.as_deref(), Some("agent-2"));
        store_sqlite::rebuild_session(&log, &index).await.unwrap();
        assert_eq!(bound(&index, a).await.as_deref(), Some("agent-2"));
    });
}
