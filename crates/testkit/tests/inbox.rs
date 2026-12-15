//! A person's sessions from a phone (design §7, P7): collied in this
//! process, workers it starts for the phone, the fake agent. The phone
//! hears every session of the host and each change, starts a session,
//! drives it, finds its text, shuts it down, resumes it and deletes it.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use core_schema::collab::{Liveness, WorkspaceMode};
use core_schema::control::{
    HostSession, NewSession, Notice, Place, Reply, Request, SessionCommand,
};
use core_schema::control::{Refusal, Refused, ShellCleanup};
use core_schema::ids::{PromptId, SessionId};
use support::phone::{Phone, configure_echo, ended, start_daemon, until};
use support::{Logs, text};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_starts_drives_finds_and_deletes_a_session() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, _seen) = start_daemon(&root).await;

    // The greeting: what the host can start, where, and no sessions yet.
    let mut phone = Phone::connect(1, host, &peers).await;
    assert_eq!(
        phone
            .notice(|n| match n {
                Notice::Agents(a) => Some(a.clone()),
                _ => None,
            })
            .await,
        ["echo"]
    );
    assert_eq!(
        phone
            .notice(|n| match n {
                Notice::Sessions(s) => Some(s.len()),
                _ => None,
            })
            .await,
        0
    );

    // An agent the host does not have, a directory it does not have.
    let new = |agent: &str, path: &std::path::Path| {
        Request::Create(NewSession {
            session: testkit::new_session(),
            agent: agent.to_owned(),
            place: Place::Directory {
                path: path.to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
            shell: None,
        })
    };
    let Reply::Refused(why) = phone.ask(new("nobody", cwd.path())).await else {
        panic!("an unknown agent started");
    };
    assert_eq!(
        why.why,
        Refused::NoSuchAgent {
            agent: "nobody".to_owned()
        }
    );
    assert!(why.detail.contains("this host has: echo"), "{why}");
    let missing = cwd.path().join("missing");
    assert_eq!(
        phone.ask(new("echo", &missing)).await,
        Reply::Refused(Refusal::new(
            Refused::NotADirectory {
                path: missing.to_str().unwrap().to_owned()
            },
            format!("{} is not a directory of this host", missing.display()),
        ))
    );

    // Started: live, in the directory, its first turn over.
    let Reply::Created { session } = phone.ask(new("echo", cwd.path())).await else {
        panic!("the session did not start");
    };
    let shown = until(&mut phone, session, ended(1)).await;
    assert_eq!(shown.agent, "echo");
    assert_eq!(shown.workspace.mode, WorkspaceMode::Direct);
    assert_eq!(shown.parent, None);
    assert_eq!(shown.approvals, 0);

    // Driven: a second turn, then its text is found.
    let reply = phone
        .ask(Request::Command {
            session,
            command: SessionCommand::Prompt {
                id: PromptId([2; 16]),
                content: text("needle in a haystack"),
            },
        })
        .await;
    assert!(
        matches!(reply, Reply::Turn { queued: false, .. }),
        "{reply:?}"
    );
    let after = until(&mut phone, session, ended(2)).await;
    assert!(after.max_seq > shown.max_seq);
    found(&mut phone, session, "needle").await;

    // A second phone hears of the session as it stands.
    let mut other = Phone::connect(2, host, &peers).await;
    let listed = other
        .notice(|n| match n {
            Notice::Sessions(s) => Some(s.clone()),
            _ => None,
        })
        .await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, session);
    assert_eq!(listed[0].max_seq, after.max_seq);

    shut_resume_delete(&mut phone, &mut other, session, &after, &root).await;
    let log = store_sqlite::StoreRoot::new(&root).session_path(session);
    assert!(!log.exists(), "{}", log.display());
    assert!(
        cwd.path().exists(),
        "a directory session's directory is the user's"
    );
}

/// Waits until a search for `word` finds it in `session`.
async fn found(phone: &mut Phone, session: SessionId, word: &str) {
    let deadline = tokio::time::Instant::now() + support::WAIT;
    loop {
        let Reply::Hits(hits) = phone
            .ask(Request::Search {
                query: word.to_owned(),
                limit: 10,
            })
            .await
        else {
            panic!("the search failed");
        };
        if hits
            .iter()
            .any(|h| h.session == session && h.snippet.contains(word))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never indexed: {hits:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A live session is neither resumed nor deleted; shut down it stays,
/// dead, and resumes with its log; deleted, every phone hears it is gone.
async fn shut_resume_delete(
    phone: &mut Phone,
    other: &mut Phone,
    session: SessionId,
    before: &HostSession,
    root: &std::path::Path,
) {
    assert!(matches!(
        phone.ask(Request::Resume { session }).await,
        Reply::Refused(r) if r.why == Refused::SessionLive
    ));
    assert!(matches!(
        phone.ask(Request::Delete { session, stop_shells: Vec::new() }).await,
        Reply::Refused(r) if r.why == Refused::SessionLive
    ));

    // Shut down, it stays, dead; resumed, it is live again with its log.
    let shutdown = Request::Command {
        session,
        command: SessionCommand::Shutdown,
    };
    assert!(matches!(phone.ask(shutdown.clone()).await, Reply::Done));
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
    assert_eq!(phone.ask(Request::Resume { session }).await, Reply::Done);
    let resumed = until(phone, session, |s| s.liveness == Liveness::Live).await;
    assert_eq!(resumed.max_seq, before.max_seq);

    // Named while it runs, by its worker; the user's name shows over the
    // agent's.
    let agents = resumed.title.clone();
    let rename = |title: Option<&str>| Request::Rename {
        session,
        title: title.map(str::to_owned),
    };
    assert_eq!(phone.ask(rename(Some("live name"))).await, Reply::Done);
    until(phone, session, |s| s.title == "live name").await;

    // Named once stopped, by a one-shot worker; taken back, the agent's
    // shows again.
    phone.ask(shutdown.clone()).await;
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
    assert_eq!(phone.ask(rename(Some("stopped name"))).await, Reply::Done);
    until(phone, session, |s| s.title == "stopped name").await;
    assert_eq!(phone.ask(rename(None)).await, Reply::Done);
    until(phone, session, |s| s.title == agents).await;
    // Taking back what is not there is done at once.
    assert_eq!(phone.ask(rename(None)).await, Reply::Done);
    assert!(matches!(
        phone.ask(rename(Some("two\nlines"))).await,
        Reply::Refused(r) if r.why == Refused::BadTitle
    ));

    // Deleted once it is dead: gone from every phone and the disk.
    // A worker starting on it holds its lock: not deleted from under it.
    let workers = root.join("run").join("workers");
    let starting = ipc_local::presence::Presence::claim(&workers, session).unwrap();
    assert!(matches!(
        phone.ask(Request::Delete { session, stop_shells: Vec::new() }).await,
        Reply::Refused(r) if r.why == Refused::SessionLive
    ));
    assert!(
        store_sqlite::StoreRoot::new(root)
            .session_path(session)
            .exists()
    );
    drop(starting);
    assert_eq!(
        phone
            .ask(Request::Delete {
                session,
                stop_shells: Vec::new()
            })
            .await,
        Reply::Deleted(ShellCleanup::default())
    );
    for phone in [phone, other] {
        phone
            .notice(|n| matches!(n, Notice::SessionGone(s) if *s == session).then_some(()))
            .await;
    }
}
