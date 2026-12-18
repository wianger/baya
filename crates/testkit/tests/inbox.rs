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
            .notice(|n| support::phone::listed_sessions(n).map(|s| s.len()))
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
            prompt_id: PromptId([1; 16]),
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
    let listed = other.notice(support::phone::listed_sessions).await;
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
        Reply::Refused(r) if r.why == Refused::SessionStarting
    ));
    // Found by the host's scan meanwhile, it is starting for a resume too.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(matches!(
        phone.ask(Request::Resume { session }).await,
        Reply::Refused(r) if r.why == Refused::SessionStarting
    ));
    assert!(
        store_sqlite::StoreRoot::new(root)
            .session_path(session)
            .exists()
    );
    // Let go: deleted once the host's next scan finds no worker on it.
    drop(starting);
    let deleted = loop {
        match phone
            .ask(Request::Delete {
                session,
                stop_shells: Vec::new(),
            })
            .await
        {
            Reply::Refused(r) if r.why == Refused::SessionStarting => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => break other,
        }
    };
    assert_eq!(deleted, Reply::Deleted(ShellCleanup::default()));
    for phone in [phone, other] {
        phone
            .notice(|n| matches!(n, Notice::SessionGone(s) if *s == session).then_some(()))
            .await;
    } // Out of the index too, for good.
    let index = store_sqlite::SqliteIndexStore::open(&store_sqlite::StoreRoot::new(root)).unwrap();
    let indexed = core_ports::IndexStore::sessions(&index).await.unwrap();
    assert!(indexed.iter().all(|e| e.id != session));
}

/// `session`'s log as if it had run, working in `path` in `mode`, under
/// `parent`.
fn kept_session(
    root: &std::path::Path,
    session: SessionId,
    (mode, path): (WorkspaceMode, &std::path::Path),
    parent: Option<SessionId>,
) {
    let mut origin = testkit::contract::origin(session);
    "echo".clone_into(&mut origin.agent);
    origin.workspace.mode = mode;
    path.to_str()
        .unwrap()
        .clone_into(&mut origin.workspace.path);
    origin.workspace.base = None;
    origin.parent = parent.map(|session| core_schema::collab::SessionRef {
        host: origin.parent.unwrap().host,
        session,
    });
    origin.budget = None;
    origin.run = None;
    let store = store_sqlite::StoreRoot::new(root);
    drop(store_sqlite::SqliteEventStore::create(&store, &origin).unwrap());
}

/// A snapshot is never removed while another session, running or not,
/// works inside it: deleting its session is refused, naming them, and the
/// host keeps an orphan one at start. One nobody uses goes.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_snapshot_another_session_works_in_is_never_removed() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let snapshots = root.join("workspaces").join("snapshots");
    let hex = |s: SessionId| core_schema::hex::hex(&s.0);

    // A parent in its snapshot, a child working in a folder of it, named
    // the long way round.
    let (parent, child) = (testkit::new_session(), testkit::new_session());
    let parent_dir = snapshots.join(hex(parent));
    std::fs::create_dir_all(parent_dir.join("sub")).unwrap();
    kept_session(&root, parent, (WorkspaceMode::Snapshot, &parent_dir), None);
    let roundabout = parent_dir.join("sub").join("..").join("sub");
    kept_session(
        &root,
        child,
        (WorkspaceMode::Direct, &roundabout),
        Some(parent),
    );
    // Orphans: one a session works inside, kept; one nobody uses, gone.
    let used = snapshots.join(hex(SessionId([0x0a; 16])));
    std::fs::create_dir_all(used.join("deep")).unwrap();
    let inside = (WorkspaceMode::Direct, used.join("deep"));
    kept_session(&root, testkit::new_session(), (inside.0, &inside.1), None);
    let unused = snapshots.join(hex(SessionId([0x0b; 16])));
    std::fs::create_dir_all(&unused).unwrap();

    let (host, peers, _seen) = start_daemon(&root).await;
    // Swept off the start, in the background.
    let swept = std::time::Instant::now();
    while unused.exists() {
        assert!(
            swept.elapsed() < std::time::Duration::from_secs(10),
            "never swept"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(used.exists());
    let mut phone = Phone::connect(1, host, &peers).await;
    let delete = |session| Request::Delete {
        session,
        stop_shells: Vec::new(),
    };
    // Asked again while the host is still finding its workers.
    let refused = loop {
        match phone.ask(delete(parent)).await {
            Reply::Refused(r) if r.why == Refused::SessionStarting => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => break other,
        }
    };
    match refused {
        Reply::Refused(r) => {
            assert_eq!(r.why, Refused::SnapshotInUse);
            assert!(r.detail.contains(&hex(child)[..8]), "{}", r.detail);
        }
        other => panic!("deleted under its child: {other:?}"),
    }
    assert!(parent_dir.join("sub").exists());
    assert_eq!(
        phone.ask(delete(child)).await,
        Reply::Deleted(ShellCleanup::default())
    );
    assert_eq!(
        phone.ask(delete(parent)).await,
        Reply::Deleted(ShellCleanup::default())
    );
    gone_soon(&parent_dir).await;
    // Known to the phone only from its greeting, each is told gone.
    for gone in [child, parent] {
        phone
            .notice(|n| matches!(n, Notice::SessionGone(s) if *s == gone).then_some(()))
            .await;
    }
}

/// A worker that never comes up: whoever asked is told once the time is
/// up, it is stopped, and only then is the session free to ask for again.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_launch_given_up_on_is_stopped_and_reserved_until_it_is() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    // It says who it is, then waits for ever.
    let pids = dir.path().join("pids");
    let worker = dir.path().join("stuck-worker");
    std::fs::write(
        &worker,
        format!("#!/bin/sh\necho $$ >> {}\nexec sleep 300\n", pids.display()),
    )
    .unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hc = term_herdr::HcCommand {
        program: root.join("no-hc"),
        ..term_herdr::HcCommand::default()
    };
    let (host, peers, _seen, run) = support::phone::tuned_daemon(&root, hc, None, |s| {
        s.worker = worker.clone();
        s.launch_timeout = std::time::Duration::from_millis(500);
    })
    .await;
    tokio::spawn(run);
    let mut phone = Phone::connect(1, host, &peers).await;
    let cwd = tempfile::tempdir().unwrap();
    let session = testkit::new_session();
    let create = Request::Create(NewSession {
        session,
        agent: "echo".to_owned(),
        place: Place::Directory {
            path: cwd.path().to_str().unwrap().to_owned(),
        },
        mode: None,
        prompt: text("hello"),
        prompt_id: PromptId([1; 16]),
        shell: None,
    });
    let asked = std::time::Instant::now();
    let refused = loop {
        match phone.ask(create.clone()).await {
            Reply::Refused(r) if r.why == Refused::HostStarting => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => break other,
        }
    };
    assert!(
        matches!(&refused, Reply::Refused(r) if r.why == Refused::LaunchFailed && r.detail.contains("did not come up")),
        "{refused:?}"
    );
    assert!(asked.elapsed() < std::time::Duration::from_secs(10));
    // Stopped: its process is gone.
    let pid: u32 = std::fs::read_to_string(&pids)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let gone = std::time::Instant::now();
    while proc.exists() && gone.elapsed() < std::time::Duration::from_secs(5) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Reaped by the host as it ends.
    assert!(!proc.exists(), "the worker given up on runs on");
    // Free again once its end is heard: asked for anew, it is launched
    // anew, and given up on.
    let again = loop {
        match phone.ask(create.clone()).await {
            Reply::Refused(r) if r.why == Refused::SessionStarting => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            other => break other,
        }
    };
    assert!(
        matches!(&again, Reply::Refused(r) if r.why == Refused::LaunchFailed),
        "{again:?}"
    );
    assert_eq!(std::fs::read_to_string(&pids).unwrap().lines().count(), 2);
}

/// What a crash left of a log being made or removed goes at start, unless
/// a process still holds the session: a draft is built only under its
/// session's hold.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn what_a_crash_left_of_a_log_goes_at_start() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let store = store_sqlite::StoreRoot::new(&root);
    let sessions = store.sessions_dir();
    std::fs::create_dir_all(&sessions).unwrap();
    let file = |session: SessionId, rest: &str| {
        let path = sessions.join(format!("{}.db{rest}", core_schema::hex::hex(&session.0)));
        std::fs::write(&path, b"left").unwrap();
        path
    };
    let (gone, held) = (testkit::new_session(), testkit::new_session());
    let gone_draft = file(gone, ".draft-1-0");
    let gone_wal = file(gone, ".draft-1-0-wal");
    let gone_log_wal = file(testkit::new_session(), "-wal");
    let held_draft = file(held, ".draft-2-0");
    let workers = root.join("run").join("workers");
    std::fs::create_dir_all(&workers).unwrap();
    let holding = ipc_local::presence::Presence::claim(&workers, held).unwrap();

    let (_host, _peers, _seen) = start_daemon(&root).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while gone_draft.exists() || gone_wal.exists() || gone_log_wal.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "leftovers not removed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(held_draft.exists(), "a held session's draft is its maker's");
    drop(holding);
}

/// Waits for `path`, removed in the background, to be gone.
async fn gone_soon(path: &std::path::Path) {
    let asked = std::time::Instant::now();
    while path.exists() {
        assert!(
            asked.elapsed() < std::time::Duration::from_secs(10),
            "{} was never removed",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
