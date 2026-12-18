//! collied's endpoint for clients on its own computer (round M, M5): the
//! desktop asks it for the lifecycle of sessions, and nothing else. Two at
//! once never evict each other, a silent one never holds up another, one
//! speaking another protocol is told which build it met, and none hears the
//! Inbox or the approvals, which a local client reads itself.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use core_ports::{Duplex as _, PortError};
use core_schema::control::{NewSession, Notice, Place, Refused, Reply, Request, ShellOutcome};
use core_schema::frozen::hello::{BuildVersion, Hello};
use std::time::Duration;

use support::local::Local;
use support::phone::{configure_echo, start_daemon};
use support::{Logs, text};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn local_clients_manage_sessions_and_hear_nothing_else() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    let (_host, peers, _seen) = start_daemon(&root).await;
    let listener = collied::local::bind(&root.join("run")).unwrap();
    tokio::spawn(collied::local::serve(listener, peers));

    // Another collied on the same data cannot take the endpoint.
    assert!(collied::local::bind(&root.join("run")).is_err());

    // A client that says nothing holds up no one.
    let endpoint = ipc_local::collied_endpoint(&root.join("run"));
    let _silent = ipc_local::connect(&endpoint).await.unwrap();

    // Greeted with the agents and the aliases, then Ready; never the
    // Inbox or the approvals.
    let mut desk = Local::connect(&root).await;
    let mut other = Local::connect(&root).await;
    for client in [&mut desk, &mut other] {
        let said = client.greeting().await;
        assert_eq!(
            said,
            [
                Notice::Agents(vec!["echo".to_owned()]),
                Notice::Repos(Vec::new()),
                Notice::Ready
            ]
        );
    }

    // Lifecycle only.
    let refused = desk
        .ask(Request::Search {
            query: "x".to_owned(),
            limit: 1,
        })
        .await;
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::NotServed),
        "{refused:?}"
    );

    // A create asked twice makes one session.
    let session = testkit::new_session();
    let create = Request::Create(NewSession {
        session,
        agent: "echo".to_owned(),
        place: Place::Directory {
            path: cwd.path().to_str().unwrap().to_owned(),
        },
        mode: None,
        prompt: text("hello"),
        prompt_id: core_schema::ids::PromptId([1; 16]),
        shell: None,
    });
    assert_eq!(desk.ask(create.clone()).await, Reply::Created { session });
    assert_eq!(other.ask(create).await, Reply::Created { session });
    // Its first prompt, sent again under the client's ID, is taken once.
    let store = store_sqlite::SqliteEventStore::open(
        &store_sqlite::StoreRoot::new(root.clone()),
        session,
        store_sqlite::Access::Reader,
    )
    .unwrap();
    let prompts: Vec<_> = store_sqlite::read_all(&store)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|p| match p.event {
            core_schema::event::Event::PromptQueued(q) => Some(q.id),
            _ => None,
        })
        .collect();
    assert_eq!(prompts, [core_schema::ids::PromptId([1; 16])]);

    // Named from either; a title is one trimmed line.
    let bad = other
        .ask(Request::Rename {
            session,
            title: Some(" padded ".to_owned()),
        })
        .await;
    assert!(
        matches!(&bad, Reply::Refused(r) if r.why == Refused::BadTitle),
        "{bad:?}"
    );
    assert_eq!(
        other
            .ask(Request::Rename {
                session,
                title: Some("mine".to_owned()),
            })
            .await,
        Reply::Done
    );
    // The creator alone hears how its shell came out (this host has no
    // terminals); asked again, the create made nothing more.
    assert!(
        matches!(
            desk.heard.as_slice(),
            [Notice::Companion { session: s, outcome: ShellOutcome::Failed(_) }] if *s == session
        ) && other.heard.is_empty(),
        "a local client heard {:?} {:?}",
        desk.heard,
        other.heard
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_client_of_another_build_is_told_which() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let (_host, peers, _seen) = start_daemon(&root).await;
    let listener = collied::local::bind(&root.join("run")).unwrap();
    tokio::spawn(collied::local::serve(listener, peers));

    let endpoint = ipc_local::collied_endpoint(&root.join("run"));
    let mut stream = ipc_local::connect(&endpoint).await.unwrap();
    let mine = Hello {
        wire_hash: [7; 32],
        build_version: BuildVersion::new("0.0.1-old").unwrap(),
    };
    stream.send(mine.encode()).await.unwrap();
    let theirs = stream.recv().await.unwrap().unwrap();
    let core_schema::frozen::hello::Partial::Complete(theirs, _) =
        Hello::decode_partial(&theirs).unwrap()
    else {
        panic!("collied's hello was cut short");
    };
    assert_eq!(theirs.wire_hash, core_schema::WIRE_HASH);
    // collied hangs up on it.
    assert!(matches!(
        stream.recv().await,
        Ok(None) | Err(PortError::Closed | PortError::Io(_))
    ));
}

/// What the desk's client says next.
async fn next(
    heard: &mut tokio::sync::mpsc::UnboundedReceiver<desktop_tui::collied::Heard>,
) -> desktop_tui::collied::Heard {
    tokio::time::timeout(support::WAIT, heard.recv())
        .await
        .expect("the client said nothing")
        .unwrap()
}

/// The next of the client's answers; what it says of shells meanwhile
/// goes in `companions`.
async fn answer(
    heard: &mut tokio::sync::mpsc::UnboundedReceiver<desktop_tui::collied::Heard>,
    companions: &mut Vec<desktop_tui::collied::Heard>,
) -> desktop_tui::collied::Heard {
    loop {
        match next(heard).await {
            said @ desktop_tui::collied::Heard::Companion { .. } => companions.push(said),
            said => return said,
        }
    }
}

/// The desktop's own client: greeted, it starts a session the desktop's
/// feed then reads, and names it; asked while collied is away, it says
/// nothing was done.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn the_desks_client_starts_and_names_a_session_the_feed_shows() {
    use desktop_tui::collied::{Collied, Heard};
    use tokio::sync::mpsc;

    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();

    // Before collied: down, and an ask is refused at once.
    let (tx, mut heard) = mpsc::unbounded_channel();
    let client = Collied::spawn(root.join("run"), move |h| {
        let _ = tx.send(h);
    });
    assert!(matches!(next(&mut heard).await, Heard::Down(_)));
    client.ask(
        1,
        Request::Resume {
            session: testkit::new_session(),
        },
    );
    assert!(matches!(
        next(&mut heard).await,
        Heard::NotSent { asked: 1, .. }
    ));

    let (_host, peers, _seen) = start_daemon(&root).await;
    let listener = collied::local::bind(&root.join("run")).unwrap();
    tokio::spawn(collied::local::serve(listener, peers));
    // Reached again by itself, and greeted.
    let mut said = Vec::new();
    while said.last() != Some(&Heard::Ready) {
        let h = next(&mut heard).await;
        if !matches!(h, Heard::Down(_)) {
            said.push(h);
        }
    }
    assert_eq!(
        said,
        [
            Heard::Up,
            Heard::Agents(vec!["echo".to_owned()]),
            Heard::Repos(Vec::new()),
            Heard::Ready
        ]
    );

    let session = testkit::new_session();
    client.ask(
        2,
        Request::Create(NewSession {
            session,
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: cwd.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: Vec::new(),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: None,
        }),
    );
    // Its shell is said of whenever it is settled, among the answers.
    let mut companions = Vec::new();
    assert_eq!(
        answer(&mut heard, &mut companions).await,
        Heard::Replied {
            asked: 2,
            reply: Reply::Created { session }
        }
    );
    client.ask(
        3,
        Request::Rename {
            session,
            title: Some("from the desk".to_owned()),
        },
    );
    assert_eq!(
        answer(&mut heard, &mut companions).await,
        Heard::Replied {
            asked: 3,
            reply: Reply::Done
        }
    );
    if companions.is_empty() {
        companions.push(next(&mut heard).await);
    }
    // No terminals here: said once, to the desk that created it.
    let [
        Heard::Companion {
            session: of,
            outcome: ShellOutcome::Failed(why),
        },
    ] = &companions[..]
    else {
        panic!("{companions:?}");
    };
    assert_eq!(*of, session);
    assert!(why.starts_with("no terminals on this computer"), "{why}");

    // The feed reads it, named.
    assert_eq!(
        shown_by_feed(&root, session, "from the desk").await,
        Some("from the desk".to_owned())
    );
}

/// The title the desktop's feed shows for `session`, once it is `wanted`;
/// the last one shown if never.
async fn shown_by_feed(
    root: &std::path::Path,
    session: core_schema::ids::SessionId,
    wanted: &str,
) -> Option<String> {
    use core_schema::event::Titles;
    use desktop_tui::feed::{Feed, Update};
    let (_feed, mut updates) = Feed::start(root.to_owned(), ipc_local::LocalIpc);
    let mut reduced: Option<core_reducer::Session> = None;
    let mut shown = None;
    let _ = tokio::time::timeout(support::WAIT, async {
        while shown.as_deref() != Some(wanted) {
            match updates.recv().await.expect("the feed stopped") {
                Update::Loaded(loaded) if loaded.origin.session == session => {
                    reduced = Some(loaded.reduced);
                }
                Update::Said {
                    session: s, body, ..
                } if s == session => {
                    if let core_schema::live::LiveBody::Event(event) = *body
                        && let Some(r) = reduced.take()
                    {
                        reduced = Some(r.reduce(event));
                    }
                }
                _ => {}
            }
            shown = reduced
                .as_ref()
                .and_then(|r| Titles::of(&r.view().state).shown().map(str::to_owned));
        }
    })
    .await;
    shown
}

/// A client that reaches collied before its first look at its workers
/// hears Ready once it has looked, whichever of the two it takes first.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_client_there_before_the_first_scan_hears_ready() {
    // Each round a coin toss for the old order: eight lose it for sure.
    for _ in 0..8 {
        let dir = support::scratch();
        let root = dir.path().join("data");
        configure_echo(&root);
        let hc = term_herdr::HcCommand {
            program: root.join("no-hc"),
            ..term_herdr::HcCommand::default()
        };
        let (_host, peers, _seen, run) = support::phone::held_daemon(&root, hc, None).await;
        let listener = collied::local::bind(&root.join("run")).unwrap();
        tokio::spawn(collied::local::serve(listener, peers));
        let mut desk = Local::connect(&root).await;
        // Its arrival waits in collied's inbox, beside the first scan.
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::spawn(run);
        assert!(desk.greeting().await.contains(&Notice::Ready));
    }
}
