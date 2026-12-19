//! Behaviour every implementation of a port must share. Run against the
//! in-memory implementations here and against the real adapters in their
//! own crates (SQLite and file stores, the Tailnet transport, local IPC). Each
//! function expects fresh instances and panics on the first violation.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use core_ports::{
    AttachEnd, AttachEvent, BlobStore, Channel, CloseReason, Duplex, EventStore, FrameSink as _,
    FrameSource as _, IndexStore, LinkEnd, LogPage, PortError, RunSpec, SessionEntry, SessionMeta,
    SessionOrigin, SplitDuplex as _, TermAttachment, TermEvent, TermEvents, TermState, TermWait,
    TerminalRuntime, Transport, VtEngine, WorkerEndpoint, WorkerIpc, WorkerListener,
};
use core_schema::codec::MAX_FRAME_LEN;
use core_schema::collab::{SessionRef, SpawnBudget, Workspace, WorkspaceMode};
use core_schema::event::{
    Block, BlockContent, Event, EventKey, MessageUpsert, Persisted, Role, StateField, StateKey,
};
use core_schema::ids::{
    BlobHash, BlockId, DeviceId, FenceEpoch, MessageId, RunId, Seq, SessionId, TermId, TurnId,
    UnixMillis,
};
use core_schema::run::RunMember;
use core_schema::term::{Row, TermFrame};

#[must_use]
pub fn origin(session: SessionId) -> SessionOrigin {
    let root = SessionRef {
        host: DeviceId::from_static("d7"),
        session: SessionId([8; 16]),
    };
    SessionOrigin {
        session,
        agent: "claude".to_owned(),
        workspace: Workspace {
            mode: WorkspaceMode::Snapshot,
            path: "/work/tree".to_owned(),
            base: Some("0123abcd".to_owned()),
            dirs: Vec::new(),
            source: None,
        },
        parent: Some(SessionRef {
            host: DeviceId::from_static("d6"),
            session: SessionId([5; 16]),
        }),
        budget: Some(SpawnBudget {
            remaining_depth: 1,
            root,
        }),
        run: Some(RunMember {
            run: RunId([9; 16]),
            ordinal: 2,
        }),
        created_at: UnixMillis(1_000),
    }
}

fn title(created: u64, updated: u64, name: &str) -> Persisted {
    Persisted {
        created_seq: Seq(created),
        updated_seq: Seq(updated),
        event: Event::StateUpdate(StateField::Title(name.to_owned())),
    }
}

fn message(id: &str, created: u64, updated: u64, text: &str) -> Persisted {
    Persisted {
        created_seq: Seq(created),
        updated_seq: Seq(updated),
        event: Event::MessageUpsert(MessageUpsert {
            id: MessageId(id.to_owned()),
            role: Role::Agent,
            blocks: vec![Block {
                id: BlockId(0),
                content: BlockContent::Text(text.to_owned()),
            }],
        }),
    }
}

fn meta(next_seq: u64) -> SessionMeta {
    SessionMeta {
        fence_epoch: FenceEpoch(1),
        acp_version: 2,
        agent_session: Some("agent-session".to_owned()),
        next_seq: Seq(next_seq),
        turn: TurnId(1),
        updated_at: UnixMillis(2_000),
    }
}

async fn all<S: EventStore>(store: &S) -> Vec<Persisted> {
    store
        .read_since(Seq(0), u32::MAX, usize::MAX)
        .await
        .unwrap()
        .events
}

async fn refused<S: EventStore>(store: &S, events: Vec<Persisted>, meta: SessionMeta, why: &str) {
    let before = (all(store).await, store.meta().await.unwrap());
    let result = store.write(events, meta).await;
    assert!(
        matches!(result, Err(PortError::Refused(_))),
        "{why}: {result:?}"
    );
    assert_eq!(
        (all(store).await, store.meta().await.unwrap()),
        before,
        "{why}: store changed"
    );
}

/// After the first writes of [`event_store`]: entities `m` (2, 2) and the
/// mode (1, 4), `next_seq` 5.
async fn refusals<S: EventStore>(store: &S) {
    refused(
        store,
        vec![title(0, 5, "d")],
        meta(6),
        "sequence numbers start at 1",
    )
    .await;
    refused(
        store,
        vec![message("n", 5, 3, "x")],
        meta(6),
        "created_seq <= updated_seq",
    )
    .await;
    refused(
        store,
        vec![title(1, 4, "d")],
        meta(6),
        "updated_seq must advance",
    )
    .await;
    refused(
        store,
        vec![title(9, 5, "d")],
        meta(6),
        "created_seq is immutable",
    )
    .await;
    refused(
        store,
        vec![message("n", 5, 2, "x")],
        meta(6),
        "updated_seq is unique",
    )
    .await;
    refused(
        store,
        vec![message("n", 5, 6, "x")],
        meta(6),
        "updated_seq below next_seq",
    )
    .await;
    refused(
        store,
        vec![message("n", 5, 5, "x"), title(1, 4, "d")],
        meta(6),
        "a batch is atomic",
    )
    .await;
    for (backwards, why) in [
        (
            SessionMeta {
                next_seq: Seq(4),
                ..meta(5)
            },
            "next_seq",
        ),
        (
            SessionMeta {
                fence_epoch: FenceEpoch(0),
                ..meta(5)
            },
            "fence_epoch",
        ),
        (
            SessionMeta {
                turn: TurnId(0),
                ..meta(5)
            },
            "turn",
        ),
        (
            SessionMeta {
                updated_at: UnixMillis(1),
                ..meta(5)
            },
            "updated_at",
        ),
    ] {
        refused(store, Vec::new(), backwards, why).await;
    }
}

/// # Panics
/// On the first deviation from the [`EventStore`] contract.
pub async fn event_store<S: EventStore>(store: &S) {
    assert_eq!(store.meta().await.unwrap(), None);
    assert_eq!(store.max_updated_seq().await.unwrap(), None);
    assert_eq!(all(store).await, Vec::new());

    store
        .write(vec![title(1, 1, "a"), message("m", 2, 2, "hi")], meta(3))
        .await
        .unwrap();
    assert_eq!(store.meta().await.unwrap(), Some(meta(3)));
    // An upsert replaces the entity, keeps created_seq and moves it to the
    // end of the sync order; one batch may advance the same entity twice.
    store
        .write(vec![title(1, 3, "b"), title(1, 4, "c")], meta(5))
        .await
        .unwrap();
    assert_eq!(
        all(store).await,
        vec![message("m", 2, 2, "hi"), title(1, 4, "c")]
    );
    assert_eq!(store.max_updated_seq().await.unwrap(), Some(Seq(4)));
    // Looked up by key, the latest first, or by when they first appeared.
    assert_eq!(
        store
            .entity(EventKey::State(StateKey::Title))
            .await
            .unwrap(),
        Some(title(1, 4, "c"))
    );
    assert_eq!(
        store
            .entity(EventKey::Message(MessageId("none".to_owned())))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store.latest(1).await.unwrap(),
        vec![title(1, 4, "c")],
        "the newest by updated_seq"
    );
    assert_eq!(
        store.latest(10).await.unwrap(),
        vec![title(1, 4, "c"), message("m", 2, 2, "hi")]
    );
    assert_eq!(
        store.created_in(Seq(2), Seq(9)).await.unwrap(),
        vec![message("m", 2, 2, "hi")],
        "by created_seq: the title first appeared at 1"
    );
    assert_eq!(
        store.created_in(Seq(1), Seq(2)).await.unwrap(),
        vec![title(1, 4, "c"), message("m", 2, 2, "hi")]
    );
    let page = |events, more| LogPage { events, more };
    assert_eq!(
        store.read_since(Seq(2), 10, usize::MAX).await.unwrap(),
        page(vec![title(1, 4, "c")], false)
    );
    assert_eq!(
        store.read_since(Seq(0), 1, usize::MAX).await.unwrap(),
        page(vec![message("m", 2, 2, "hi")], true)
    );
    // Past the first, no more than the bytes asked for; the first always.
    assert_eq!(
        store.read_since(Seq(0), 10, 0).await.unwrap(),
        page(vec![message("m", 2, 2, "hi")], true)
    );
    assert_eq!(
        store.read_since(Seq(4), 10, usize::MAX).await.unwrap(),
        page(Vec::new(), false)
    );

    refusals(store).await;

    // A metadata-only write is allowed; the reused seq of a replaced
    // version is free again only for the entity that held it.
    store.write(Vec::new(), meta(5)).await.unwrap();
    store
        .write(vec![message("n", 5, 5, "中文 text")], meta(6))
        .await
        .unwrap();
    assert_eq!(
        all(store).await.last(),
        Some(&message("n", 5, 5, "中文 text"))
    );
}

fn entry(id: u8, updated_at: u64) -> SessionEntry {
    // Odd sessions are roots in a plain directory; even ones are children.
    let child = id.is_multiple_of(2);
    let root = SessionRef {
        host: DeviceId::new(&format!("d{id}")).unwrap(),
        session: SessionId([id.wrapping_add(1); 16]),
    };
    SessionEntry {
        id: SessionId([id; 16]),
        titles: core_schema::event::Titles {
            agent: Some(format!("session {id}")),
            user: None,
        },
        agent: "codex".to_owned(),
        workspace: Workspace {
            mode: if child {
                WorkspaceMode::Worktree
            } else {
                WorkspaceMode::Direct
            },
            path: "/w".to_owned(),
            base: child.then(|| "abc".to_owned()),
            dirs: Vec::new(),
            source: child.then(|| core_schema::collab::WorkspaceSource {
                repo: "/r".to_owned(),
                branch: Some("main".to_owned()),
            }),
        },
        parent: child.then_some(root),
        budget: child.then_some(SpawnBudget {
            remaining_depth: 2,
            root,
        }),
        // Bound to the agent's own session, for the roots.
        run: child.then_some(RunMember {
            run: RunId([id; 16]),
            ordinal: id,
        }),
        agent_session: (!child).then(|| format!("agent-{id}")),
        max_updated_seq: Seq(u64::from(id)),
        updated_at: UnixMillis(updated_at),
    }
}

async fn hits<S: IndexStore>(store: &S, query: &str) -> BTreeSet<(SessionId, String)> {
    let hits = store.search(query, 50).await.unwrap();
    for hit in &hits {
        assert!(
            hit.snippet
                .to_ascii_lowercase()
                .contains(&query.to_ascii_lowercase()),
            "snippet {:?} lacks {query:?}",
            hit.snippet
        );
    }
    hits.into_iter().map(|h| (h.session, h.message.0)).collect()
}

fn set(items: &[(u8, &str)]) -> BTreeSet<(SessionId, String)> {
    items
        .iter()
        .map(|(s, m)| (SessionId([*s; 16]), (*m).to_owned()))
        .collect()
}

/// # Panics
/// On the first deviation from the [`IndexStore`] contract.
pub async fn index_store<S: IndexStore>(store: &S) {
    assert_eq!(store.sessions().await.unwrap(), Vec::new());
    assert_eq!(
        store.index_text(SessionId([1; 16]), Vec::new()).await,
        Err(PortError::NotFound),
        "text needs a session"
    );
    for e in [entry(1, 10), entry(2, 30), entry(3, 20)] {
        store.upsert_session(e).await.unwrap();
    }
    let mut renamed = entry(1, 40);
    renamed.titles.user = Some("renamed".to_owned());
    store.upsert_session(renamed.clone()).await.unwrap();
    assert_eq!(
        store.sessions().await.unwrap(),
        vec![renamed, entry(2, 30), entry(3, 20)],
        "most recently updated first"
    );

    let text = |m: &str, t: &str| (MessageId(m.to_owned()), t.to_owned());
    store
        .index_text(
            SessionId([1; 16]),
            vec![
                text("a", "Refactor the Reducer into pure functions"),
                text("b", "修复终端里的中文输入法问题"),
                text("c", "100% done_with literal \"quotes\""),
            ],
        )
        .await
        .unwrap();
    store
        .index_text(SessionId([2; 16]), vec![text("a", "the reducer again")])
        .await
        .unwrap();

    assert_eq!(
        hits(store, "REDUCER").await,
        set(&[(1, "a"), (2, "a")]),
        "ASCII case folding"
    );
    assert_eq!(
        hits(store, "中文输入").await,
        set(&[(1, "b")]),
        "CJK substring"
    );
    assert_eq!(
        hits(store, "终端").await,
        set(&[(1, "b")]),
        "two-character query"
    );
    assert_eq!(hits(store, "x").await, BTreeSet::new());
    assert_eq!(hits(store, "%").await, set(&[(1, "c")]), "% is literal");
    assert_eq!(hits(store, "e_w").await, set(&[(1, "c")]), "_ is literal");
    assert_eq!(hits(store, "0% d").await, set(&[(1, "c")]));
    assert_eq!(
        hits(store, "\"quotes\"").await,
        set(&[(1, "c")]),
        "quotes are literal"
    );
    assert_eq!(
        hits(store, "reducer into").await,
        set(&[(1, "a")]),
        "phrase, not words"
    );
    assert_eq!(hits(store, "").await, BTreeSet::new());
    assert_eq!(store.search("reducer", 1).await.unwrap().len(), 1, "limit");

    // Re-indexing a message replaces its text.
    store
        .index_text(SessionId([2; 16]), vec![text("a", "nothing to see")])
        .await
        .unwrap();
    assert_eq!(hits(store, "reducer").await, set(&[(1, "a")]));

    store.remove_session(SessionId([1; 16])).await.unwrap();
    assert_eq!(
        hits(store, "reducer").await,
        BTreeSet::new(),
        "text leaves with the session"
    );
    assert_eq!(
        store.sessions().await.unwrap(),
        vec![entry(2, 30), entry(3, 20)]
    );
    assert_eq!(
        store.remove_session(SessionId([1; 16])).await,
        Err(PortError::NotFound)
    );
    deliveries(store).await;
    claims(store).await;
}

/// What callers' prompts reached in targets: replaced by a later one,
/// and gone with either session. Removes session 3.
async fn deliveries<S: IndexStore>(store: &S) {
    use core_ports::Reached;
    let at = |host: &str, n: u8| SessionRef {
        host: DeviceId::new(host).unwrap(),
        session: SessionId([n; 16]),
    };
    let (two, three, nine) = (SessionId([2; 16]), SessionId([3; 16]), SessionId([9; 16]));
    let queued = Reached::Prompt(core_schema::ids::PromptId([7; 16]));
    for (caller, target, reached) in [
        (at("a", 2), three, Reached::Turn(TurnId(4))),
        (at("b", 9), three, queued),
        (at("a", 3), two, Reached::Turn(TurnId(1))),
        (at("a", 2), nine, Reached::Turn(TurnId(2))),
        (at("a", 2), three, Reached::Turn(TurnId(6))),
        (at("a", 2), nine, queued),
    ] {
        store
            .record_delivery(caller, target, reached)
            .await
            .unwrap();
    }
    assert_eq!(
        store.deliveries().await.unwrap(),
        [
            (at("a", 2), three, Reached::Turn(TurnId(6))),
            (at("a", 2), nine, queued),
            (at("a", 3), two, Reached::Turn(TurnId(1))),
            (at("b", 9), three, queued),
        ],
        "the latest of each, ordered"
    );
    store.remove_session(three).await.unwrap();
    assert_eq!(
        store.deliveries().await.unwrap(),
        [(at("a", 2), nine, queued)],
        "gone with the session, as caller or as target"
    );
}

/// The coordination claims of an [`IndexStore`].
async fn claims<S: IndexStore>(store: &S) {
    let (a, b) = (SessionId([1; 16]), SessionId([2; 16]));
    let claims = |list: &[(&str, SessionId)]| {
        list.iter()
            .map(|(r, s)| ((*r).to_owned(), *s))
            .collect::<Vec<_>>()
    };
    assert_eq!(store.claims().await.unwrap(), Vec::new());
    let held = |r: &str, s| (r.to_owned(), Some(s));
    store
        .apply_claims(vec![
            held("r2", b),
            held("r1", a),
            held("r3", b),
            held("r2", a),
        ])
        .await
        .unwrap();
    assert_eq!(
        store.claims().await.unwrap(),
        claims(&[("r1", a), ("r2", a), ("r3", b)]),
        "in order, ordered by resource"
    );
    store
        .apply_claims(vec![("r2".to_owned(), None), ("never".to_owned(), None)])
        .await
        .unwrap();
    store
        .replace_claims(b, vec!["r4".to_owned(), "r1".to_owned()])
        .await
        .unwrap();
    assert_eq!(
        store.claims().await.unwrap(),
        claims(&[("r1", b), ("r4", b)]),
        "a report replaces the session's rows and takes over what it names"
    );
    store.replace_claims(b, Vec::new()).await.unwrap();
    assert_eq!(store.claims().await.unwrap(), Vec::new());
}

/// # Panics
/// On the first deviation from the [`BlobStore`] contract.
pub async fn blob_store<S: BlobStore>(store: &S) {
    let big: Vec<u8> = (0..300_000u32)
        .flat_map(|i| (i % 251).to_le_bytes())
        .collect();
    let a = store
        .put(big.clone(), "application/octet-stream".to_owned())
        .await
        .unwrap();
    assert_eq!(a.hash, BlobHash(*blake3::hash(&big).as_bytes()));
    assert_eq!(a.size, big.len() as u64);
    assert_eq!(a.mime, "application/octet-stream");
    assert_eq!(
        store
            .put(big.clone(), "application/octet-stream".to_owned())
            .await
            .unwrap(),
        a
    );
    assert_eq!(store.get(a.hash, a.size).await.unwrap(), big);
    for wrong in [a.size - 1, a.size + 1] {
        assert!(
            matches!(store.get(a.hash, wrong).await, Err(PortError::Corrupt(_))),
            "announced size {wrong} must match exactly"
        );
    }
    assert_eq!(
        store.get(BlobHash([7; 32]), 1).await,
        Err(PortError::NotFound)
    );

    let empty = store
        .put(Vec::new(), "text/plain".to_owned())
        .await
        .unwrap();
    assert_eq!(store.get(empty.hash, 0).await.unwrap(), Vec::<u8>::new());

    let marked: BTreeSet<BlobHash> = [a.hash].into();
    assert_eq!(
        store
            .sweep(BTreeSet::new(), Duration::from_secs(3600))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store.sweep(marked.clone(), Duration::ZERO).await.unwrap(),
        1
    );
    assert_eq!(store.get(empty.hash, 0).await, Err(PortError::NotFound));
    assert_eq!(store.get(a.hash, a.size).await.unwrap(), big);
    // Kept: only what is there.
    assert_eq!(store.keep(a.hash).await, Ok(true));
    assert_eq!(store.keep(empty.hash).await, Ok(false));
    assert_eq!(store.sweep(marked, Duration::ZERO).await.unwrap(), 0);
    // A swept blob can be stored again.
    assert_eq!(
        store
            .put(Vec::new(), "text/plain".to_owned())
            .await
            .unwrap(),
        empty
    );
    assert_eq!(store.get(empty.hash, 0).await.unwrap(), Vec::<u8>::new());
}

// ---------------------------------------------------------------- framed streams

async fn exchange<A: Duplex, B: Duplex>(a: &mut A, b: &mut B) {
    // Frames arrive whole and in order, empty ones included.
    a.send(b"first".to_vec()).await.unwrap();
    a.send(Vec::new()).await.unwrap();
    assert_eq!(b.recv().await.unwrap(), Some(b"first".to_vec()));
    assert_eq!(b.recv().await.unwrap(), Some(Vec::new()));
    b.send("回复 🙂".as_bytes().to_vec()).await.unwrap();
    assert_eq!(a.recv().await.unwrap(), Some("回复 🙂".as_bytes().to_vec()));

    // One byte over the limit is refused before anything is sent; the
    // largest frame passes. Sending and receiving run concurrently: a real
    // stream applies back-pressure long before 8 MiB.
    assert!(matches!(
        a.send(vec![7; MAX_FRAME_LEN + 1]).await,
        Err(PortError::Refused(_))
    ));
    let (sent, big) = futures::join!(a.send(vec![7; MAX_FRAME_LEN]), b.recv());
    sent.unwrap();
    assert_eq!(big.unwrap().map(|f| f.len()), Some(MAX_FRAME_LEN));

    // Finishing ends the peer's receive side for good, and this side's
    // sending; the other direction goes on.
    a.finish().await.unwrap();
    assert_eq!(a.send(b"late".to_vec()).await, Err(PortError::Closed));
    assert_eq!(b.recv().await.unwrap(), None);
    assert_eq!(b.recv().await.unwrap(), None);
    b.send(b"after".to_vec()).await.unwrap();
    assert_eq!(a.recv().await.unwrap(), Some(b"after".to_vec()));
    b.finish().await.unwrap();
    assert_eq!(a.recv().await.unwrap(), None);
}

/// `a` and `b` are the two ends of one fresh link between the devices
/// `a_id` and `b_id`. Closes the link.
///
/// # Panics
/// On the first violation.
pub async fn transport<A: Transport, B: Transport>(a: &A, b: &B, a_id: DeviceId, b_id: DeviceId) {
    assert_eq!(a.remote(), b_id);
    assert_eq!(b.remote(), a_id);

    // Every channel is there once, on both sides, and keeps to itself.
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    for channel in Channel::ALL {
        ours.push(a.take(channel).unwrap());
        theirs.push(b.take(channel).unwrap());
        assert!(matches!(a.take(channel), Err(PortError::Refused(_))));
    }
    for (i, stream) in ours.iter_mut().enumerate() {
        stream.send(vec![u8::try_from(i).unwrap()]).await.unwrap();
    }
    for (i, stream) in theirs.iter_mut().enumerate() {
        assert_eq!(
            stream.recv().await.unwrap(),
            Some(vec![u8::try_from(i).unwrap()])
        );
    }

    // A stream other than Control is a full Duplex: finishing it ends only
    // it.
    let terminal = Channel::ALL
        .iter()
        .position(|c| *c == Channel::Terminal)
        .unwrap();
    exchange(&mut ours[terminal], &mut theirs[terminal]).await;

    // Closing ends the whole link, once, on both sides.
    a.close(CloseReason::Removed);
    assert_eq!(a.ended().await, LinkEnd::Closed(CloseReason::Removed));
    assert_eq!(b.ended().await, LinkEnd::ClosedByPeer(CloseReason::Removed));
    a.close(CloseReason::Normal);
    assert_eq!(a.ended().await, LinkEnd::Closed(CloseReason::Removed));
    let control = 0;
    assert_eq!(theirs[control].recv().await, Err(PortError::Closed));
    assert_eq!(ours[control].send(vec![1]).await, Err(PortError::Closed));
}

/// `endpoint` must be unused.
///
/// # Panics
/// On the first violation.
pub async fn worker_ipc<I: WorkerIpc>(ipc: &I, endpoint: &WorkerEndpoint) {
    assert_eq!(ipc.connect(endpoint).await.err(), Some(PortError::NotFound));

    let mut listener = ipc.listen(endpoint).await.unwrap();
    assert!(
        matches!(ipc.listen(endpoint).await, Err(PortError::Refused(_))),
        "an endpoint has one listener"
    );

    let mut first = ipc.connect(endpoint).await.unwrap();
    let mut second = ipc.connect(endpoint).await.unwrap();
    let mut first_server = listener.accept().await.unwrap();
    let mut second_server = listener.accept().await.unwrap();
    // Connections are told apart by what they carry, not by accept order.
    first.send(b"1".to_vec()).await.unwrap();
    second.send(b"2".to_vec()).await.unwrap();
    let a = first_server.recv().await.unwrap().unwrap();
    let b = second_server.recv().await.unwrap().unwrap();
    let (mut one, mut two) = if a == b"1" {
        (first_server, second_server)
    } else {
        assert_eq!(a, b"2");
        (second_server, first_server)
    };
    assert_eq!(b, if a == b"1" { b"2" } else { b"1" });
    exchange(&mut first, &mut one).await;
    exchange(&mut second, &mut two).await;

    // Once the listener and its connections are gone (the worker exited),
    // the endpoint is free again.
    drop((listener, first, second, one, two));
    assert_eq!(ipc.connect(endpoint).await.err(), Some(PortError::NotFound));
    let mut again = ipc.listen(endpoint).await.unwrap();
    let mut client = ipc.connect(endpoint).await.unwrap();
    let server = again.accept().await.unwrap();
    client.send(b"again".to_vec()).await.unwrap();

    // Split halves: a pending receive does not hold up sending.
    let (mut sink, mut source) = server.split();
    assert_eq!(source.recv().await.unwrap(), Some(b"again".to_vec()));
    let (sent, received) = futures::join!(
        async {
            sink.send(b"while waiting".to_vec()).await.unwrap();
            assert_eq!(
                client.recv().await.unwrap(),
                Some(b"while waiting".to_vec())
            );
            client.send(b"answer".to_vec()).await.unwrap();
        },
        source.recv()
    );
    let () = sent;
    assert_eq!(received.unwrap(), Some(b"answer".to_vec()));
    sink.finish().await.unwrap();
    assert_eq!(client.recv().await.unwrap(), None);
}

/// The next attachment event that is not output (nor a repaint).
async fn next_change<A: TermAttachment>(attachment: &mut A) -> Option<AttachEvent> {
    loop {
        match attachment.next().await.unwrap() {
            Some(AttachEvent::Output(_) | AttachEvent::Repaint(_)) => {}
            other => return other,
        }
    }
}

/// Skips events until one about `id` satisfies `matches`.
async fn event_about<E: TermEvents>(
    events: &mut E,
    id: TermId,
    matches: impl Fn(&TermEvent) -> bool,
) -> TermEvent {
    loop {
        let event = events.next().await.unwrap().expect("events ended");
        let about = match &event {
            TermEvent::Upsert(info) => info.id == id,
            TermEvent::Removed(removed) => *removed == id,
            TermEvent::Reset(all) => all.iter().any(|t| t.id == id),
        };
        if about && matches(&event) {
            return event;
        }
    }
}

/// `long_running` must run until killed; `cwd` must exist.
///
/// # Panics
/// On the first violation.
pub async fn terminal_runtime<R: TerminalRuntime>(runtime: &R, long_running: &[String], cwd: &str) {
    let mut events = runtime.events().await.unwrap();
    assert!(matches!(
        events.next().await.unwrap(),
        Some(TermEvent::Reset(_))
    ));
    let spec = RunSpec {
        argv: long_running.to_vec(),
        cwd: cwd.to_owned(),
        env: BTreeMap::new(),
        labels: BTreeMap::from([("contract".to_owned(), "yes".to_owned())]),
        cols: 40,
        rows: 10,
    };
    let info = runtime.run(spec.clone()).await.unwrap();
    let id = info.id;
    assert_eq!(info.state, TermState::Live);
    assert_eq!((info.cols, info.rows), (40, 10));
    assert_eq!(info.argv, long_running);
    assert_eq!(info.labels["contract"], "yes");
    assert_eq!(runtime.get(id).await.unwrap().id, id);
    assert!(runtime.list().await.unwrap().iter().any(|t| t.id == id));
    event_about(&mut events, id, |e| matches!(e, TermEvent::Upsert(_))).await;

    // An attachment starts with the size, then follows every change.
    let mut attached = runtime.attach(id, 0).await.unwrap();
    assert_eq!(
        next_change(&mut attached).await,
        Some(AttachEvent::Resized { cols: 40, rows: 10 })
    );
    attached.resize(50, 12).await.unwrap();
    assert_eq!(
        next_change(&mut attached).await,
        Some(AttachEvent::Resized { cols: 50, rows: 12 })
    );
    let resized = runtime.get(id).await.unwrap();
    assert_eq!((resized.cols, resized.rows), (50, 12));
    attached.input(b"x".to_vec()).await.unwrap();
    // What was typed has left once flushed.
    attached.flush(Duration::from_secs(5)).await.unwrap();

    // Labels: an empty value removes one.
    runtime
        .label(
            id,
            BTreeMap::from([
                ("contract".to_owned(), String::new()),
                ("k".to_owned(), "v".to_owned()),
            ]),
        )
        .await
        .unwrap();
    let labels = runtime.get(id).await.unwrap().labels;
    assert_eq!(labels, BTreeMap::from([("k".to_owned(), "v".to_owned())]));
    event_about(
        &mut events,
        id,
        |e| matches!(e, TermEvent::Upsert(info) if info.labels.contains_key("k")),
    )
    .await;

    // A live terminal is not removed; a killed one ends its streams.
    assert!(matches!(
        runtime.remove(id).await,
        Err(PortError::Refused(_))
    ));
    runtime.kill(id).await.unwrap();
    assert!(matches!(
        runtime.wait(id).await.unwrap(),
        TermWait::Exited(_)
    ));
    // Its viewers hear how, after the last of its output, then nothing.
    assert!(matches!(
        next_change(&mut attached).await,
        Some(AttachEvent::Ended(AttachEnd::Exited(_)))
    ));
    assert_eq!(next_change(&mut attached).await, None);
    assert!(matches!(
        runtime.get(id).await.unwrap().state,
        TermState::Finished(_)
    ));
    event_about(&mut events, id, |e| {
        matches!(
            e,
            TermEvent::Upsert(info) if matches!(info.state, TermState::Finished(_))
        )
    })
    .await;
    assert!(runtime.attach(id, 0).await.is_err());
    assert!(matches!(
        runtime.send(id, "late".to_owned()).await,
        Err(PortError::Refused(_))
    ));
    assert!(matches!(
        runtime.keys(id, vec!["enter".to_owned()]).await,
        Err(PortError::Refused(_))
    ));

    runtime.remove(id).await.unwrap();
    assert_eq!(runtime.get(id).await.err(), Some(PortError::NotFound));
    assert_eq!(runtime.remove(id).await.err(), Some(PortError::NotFound));
    event_about(&mut events, id, |e| matches!(e, TermEvent::Removed(_))).await;
    assert_eq!(
        runtime.get(TermId(u32::MAX)).await.err(),
        Some(PortError::NotFound)
    );
}

/// The text of a row, blanks as spaces.
#[must_use]
pub fn row_text(row: &Row) -> String {
    row.runs
        .iter()
        .flat_map(|run| {
            let text = if run.cell.grapheme.is_empty() {
                " ".to_owned()
            } else {
                run.cell.grapheme.clone()
            };
            std::iter::repeat_n(text, usize::from(run.count))
        })
        .collect()
}

/// `make(cols, rows)` gives a fresh engine. Plain text only.
///
/// # Panics
/// On the first violation.
pub fn vt_engine<E: VtEngine>(make: impl Fn(u16, u16) -> E) {
    let mut vt = make(10, 3);
    let start = vt.frame_no();
    assert_eq!(vt.frame_since(start), None, "nothing new");
    let snapshot = vt.snapshot();
    assert_eq!((snapshot.cols, snapshot.rows), (10, 3));
    assert_eq!(snapshot.lines.len(), 3);
    assert!(snapshot.lines.iter().all(|l| l.columns() == 10));

    vt.feed(b"");
    assert_eq!(vt.frame_no(), start, "no change, no frame");
    vt.feed(b"ab");
    let first = vt.frame_no();
    assert!(first > start);
    let Some(TermFrame::Diff(diff)) = vt.frame_since(start) else {
        panic!("a diff from a known frame")
    };
    assert_eq!((diff.base_frame, diff.frame_no), (start, first));
    assert_eq!(diff.changed.len(), 1);
    assert_eq!(diff.changed[0].index, 0);
    assert_eq!(row_text(&diff.changed[0].row), "ab        ");
    assert_eq!((diff.cursor.col, diff.cursor.row), (2, 0));

    vt.feed(b"\r\ncd");
    // Changes accumulate: from the start both rows, from `first` one.
    let rows = |frame: Option<TermFrame>| match frame {
        Some(TermFrame::Diff(d)) => d.changed.iter().map(|c| c.index).collect::<Vec<_>>(),
        other => panic!("expected a diff, got {other:?}"),
    };
    assert_eq!(rows(vt.frame_since(start)), [0, 1]);
    assert_eq!(rows(vt.frame_since(first)), [1]);
    // A frame the engine never produced gets a snapshot.
    assert!(matches!(
        vt.frame_since(vt.frame_no() + 1),
        Some(TermFrame::Snapshot(_))
    ));

    // A resize cuts the history: older receivers need a snapshot.
    let before = vt.frame_no();
    vt.resize(12, 4);
    assert!(vt.frame_no() > before);
    let Some(TermFrame::Snapshot(snapshot)) = vt.frame_since(before) else {
        panic!("a snapshot across a resize")
    };
    assert_eq!((snapshot.cols, snapshot.rows), (12, 4));
    assert_eq!(snapshot.frame_no, vt.frame_no());
    assert_eq!(vt.frame_since(vt.frame_no()), None);
}
