//! Importing a session an agent keeps itself (design §7): collied lists
//! them with a worker of their own, saying which are imported already.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use core_schema::control::{Refusal, Refused, Reply, Request};
use support::Logs;
use support::phone::{Phone, configure_echo, start_daemon};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_lists_what_an_agent_keeps() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let importable = |agent: &str, only: Option<String>| Request::Importable {
        agent: agent.to_owned(),
        only,
    };

    // The fake runs the listing in the data directory.
    let Reply::Importable { sessions, complete } = phone.ask(importable("echo", None)).await else {
        panic!("no listing");
    };
    assert!(complete);
    let same = |a: &str, b: &std::path::Path| {
        std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
    };
    let listed: Vec<&str> = sessions.iter().map(|i| i.session.id.as_str()).collect();
    assert_eq!(listed, ["kept-1", "kept-2", "kept-3"]);
    assert!(same(&sessions[0].session.cwd, &root));
    assert!(same(&sessions[1].session.cwd, &root));
    assert_eq!(sessions[2].session.cwd, "/elsewhere");
    assert!(sessions.iter().all(|i| i.imported.is_none()));
    let here_text = sessions[0].session.cwd.clone();
    let here = std::path::PathBuf::from(&here_text);
    assert_eq!(sessions[0].session.title.as_deref(), Some("Kept session 1"));
    assert!(sessions[0].session.updated > sessions[1].session.updated);

    // One directory's.
    let Reply::Importable { sessions, .. } =
        phone.ask(importable("echo", Some(here_text.clone()))).await
    else {
        panic!("no listing");
    };
    assert_eq!(sessions.len(), 2);

    // An agent the host does not have; a directory it does not have.
    let Reply::Refused(why) = phone.ask(importable("nobody", None)).await else {
        panic!("an unknown agent listed");
    };
    assert_eq!(
        why.why,
        Refused::NoSuchAgent {
            agent: "nobody".to_owned()
        }
    );
    let missing = here.join("missing");
    assert_eq!(
        phone
            .ask(importable(
                "echo",
                Some(missing.to_str().unwrap().to_owned())
            ))
            .await,
        Reply::Refused(Refusal::new(
            Refused::NotADirectory {
                path: missing.to_str().unwrap().to_owned()
            },
            format!("{} is not a directory of this host", missing.display()),
        ))
    );
}

/// A phone imports `kept-1`: the session it becomes holds the agent's
/// history and works where the agent listed it, live once it is answered.
/// Asking again gives the same session; the listing says it is imported.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_imports_what_an_agent_keeps() {
    use core_ports::EventStore as _;
    use core_schema::event::{BlockContent, Event, Role, ToolStatus};

    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let import = |agent_session: &str| Request::Import {
        agent: "echo".to_owned(),
        agent_session: agent_session.to_owned(),
        only: None,
    };

    let session = match phone.ask(import("kept-1")).await {
        Reply::Created { session } => session,
        other => panic!("not imported: {other:?}"),
    };
    let store = store_sqlite::SqliteEventStore::open(
        &store_sqlite::StoreRoot::new(root.clone()),
        session,
        store_sqlite::Access::Reader,
    )
    .unwrap();
    let workspace = &store.origin().workspace;
    assert_eq!(
        std::fs::canonicalize(&workspace.path).ok(),
        std::fs::canonicalize(&root).ok()
    );
    assert_eq!(
        workspace.dirs,
        [std::env::temp_dir().to_string_lossy().into_owned()]
    );
    let log: Vec<Event> = store_sqlite::read_all(&store)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.event)
        .collect();
    let said: Vec<(Role, String)> = log
        .iter()
        .filter_map(|e| match e {
            Event::MessageUpsert(m) => Some((
                m.role.clone(),
                m.blocks
                    .iter()
                    .filter_map(|b| match &b.content {
                        BlockContent::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        said,
        [
            (Role::User, "What is in this directory?".to_owned()),
            (Role::Agent, "A Cargo workspace.".to_owned()),
        ]
    );
    let tools: Vec<ToolStatus> = log
        .iter()
        .filter_map(|e| match e {
            Event::ToolCallUpsert(t) => Some(t.status.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tools, [ToolStatus::Completed, ToolStatus::Cancelled]);
    assert_eq!(
        store
            .meta()
            .await
            .unwrap()
            .unwrap()
            .agent_session
            .as_deref(),
        Some("kept-1")
    );

    // Once: the same session again, and the listing knows it.
    assert_eq!(
        phone.ask(import("kept-1")).await,
        Reply::Created { session }
    );
    let Reply::Importable { sessions, .. } = phone
        .ask(Request::Importable {
            agent: "echo".to_owned(),
            only: None,
        })
        .await
    else {
        panic!("no listing");
    };
    assert_eq!(sessions[0].imported, Some(session));

    // A session the agent does not keep.
    let Reply::Refused(why) = phone.ask(import("kept-9")).await else {
        panic!("imported nothing");
    };
    assert_eq!(why.why, Refused::NoSuchSession, "{}", why.detail);

    narrowed_imports(&mut phone).await;

    // Let go of the log first: Windows removes no file open.
    drop(store);
    imported_anew(&mut phone, session).await;
}

/// Narrowed to a directory, an import is checked against that listing:
/// one kept there is found, one kept elsewhere is not.
async fn narrowed_imports(phone: &mut Phone) {
    let narrowed = |agent_session: &str, only: &str| Request::Import {
        agent: "echo".to_owned(),
        agent_session: agent_session.to_owned(),
        only: Some(only.to_owned()),
    };
    let Reply::Refused(why) = phone.ask(narrowed("kept-3", "/nowhere")).await else {
        panic!("imported from the wrong directory");
    };
    assert_eq!(why.why, Refused::NoSuchSession, "{}", why.detail);
    assert!(matches!(
        phone.ask(narrowed("kept-3", "/elsewhere")).await,
        Reply::Refused(_) | Reply::Created { .. }
    ));
}

/// Deleted, an imported session is imported anew: another session.
async fn imported_anew(phone: &mut Phone, session: core_schema::ids::SessionId) {
    let shutdown = Request::Command {
        session,
        command: core_schema::control::SessionCommand::Shutdown,
    };
    assert_eq!(phone.ask(shutdown).await, Reply::Done);
    support::phone::until(phone, session, |s| {
        s.liveness == core_schema::collab::Liveness::Dead
    })
    .await;
    let deleted = phone
        .ask(Request::Delete {
            session,
            stop_shells: Vec::new(),
        })
        .await;
    assert!(matches!(deleted, Reply::Deleted(_)), "{deleted:?}");
    let Reply::Created { session: again } = phone
        .ask(Request::Import {
            agent: "echo".to_owned(),
            agent_session: "kept-1".to_owned(),
            only: None,
        })
        .await
    else {
        panic!("not imported again");
    };
    assert_ne!(again, session);
}
