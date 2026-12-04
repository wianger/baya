//! A person's sessions from a phone (design §7, P7): cockpitd in this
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
use core_schema::ids::{PromptId, SessionId, TurnId};
use core_schema::worker::WorkerReply;
use support::phone::{Phone, start_daemon};
use support::{Logs, bin, text};

/// `cockpit.toml` with the fake agent as `echo`.
fn configure(root: &std::path::Path) {
    let agent = bin("fake-acp-agent");
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join("cockpit.toml"),
        format!(
            "[agents.echo]\ncommand = [{:?}, \"v2\", \"echo\"]\n",
            agent.to_str().unwrap()
        ),
    )
    .unwrap();
}

/// The phone's next news of `session` that `wanted` accepts.
async fn until(
    phone: &mut Phone,
    session: SessionId,
    wanted: impl Fn(&HostSession) -> bool,
) -> HostSession {
    phone
        .notice(|n| match n {
            Notice::Session(s) if s.id == session && wanted(s) => Some(s.clone()),
            _ => None,
        })
        .await
}

fn ended(turn: u32) -> impl Fn(&HostSession) -> bool {
    move |s| s.liveness == Liveness::Live && s.running.is_none() && s.ended == Some(TurnId(turn))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_starts_drives_finds_and_deletes_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    configure(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, _sink, _seen) = start_daemon(&root).await;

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
            agent: agent.to_owned(),
            place: Place::Directory {
                path: path.to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
        })
    };
    let Reply::Refused(why) = phone.ask(new("nobody", cwd.path())).await else {
        panic!("an unknown agent started");
    };
    assert!(why.contains("this host has: echo"), "{why}");
    let missing = cwd.path().join("missing");
    assert!(matches!(
        phone.ask(new("echo", &missing)).await,
        Reply::Refused(_)
    ));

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
        matches!(reply, Reply::Worker(Ok(WorkerReply::PromptAccepted { .. }))),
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

    shut_resume_delete(&mut phone, &mut other, session, &after).await;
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
) {
    assert!(matches!(
        phone.ask(Request::Resume { session }).await,
        Reply::Refused(_)
    ));
    assert!(matches!(
        phone.ask(Request::Delete { session }).await,
        Reply::Refused(_)
    ));

    // Shut down, it stays, dead; resumed, it is live again with its log.
    let shutdown = Request::Command {
        session,
        command: SessionCommand::Shutdown,
    };
    assert!(matches!(
        phone.ask(shutdown.clone()).await,
        Reply::Worker(Ok(WorkerReply::ShuttingDown))
    ));
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
    assert_eq!(phone.ask(Request::Resume { session }).await, Reply::Done);
    let resumed = until(phone, session, |s| s.liveness == Liveness::Live).await;
    assert_eq!(resumed.max_seq, before.max_seq);

    // Deleted once it is dead again: gone from every phone and the disk.
    phone.ask(shutdown).await;
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
    assert_eq!(phone.ask(Request::Delete { session }).await, Reply::Done);
    for phone in [phone, other] {
        phone
            .notice(|n| matches!(n, Notice::SessionGone(s) if *s == session).then_some(()))
            .await;
    }
}
