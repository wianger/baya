//! Companion shells against a private hc (round M, M6): a session a person
//! starts gets one shell in its folder, labelled as its own, which asking
//! again finds rather than doubles; stopping and resuming the agent keep
//! it, and nothing makes a second. Deleting the session keeps it as the
//! user's own unless told to stop it; its worktree goes only once it may.
//!
//! Needs the binaries and hc: run through `cargo xtask e2e`.

mod support;

#[path = "../../term-herdr/tests/common/isolated.rs"]
#[allow(dead_code, reason = "its root is for tests that read hc's files")]
mod isolated;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use core_ports::{TermState, TerminalRuntime as _, labels};
use core_schema::control::{
    NewSession, Notice, Place, Refused, Reply, Request, ShellCleanup, ShellOutcome,
};
use core_schema::ids::{SessionId, TermId};
use core_schema::term::TermSize;
use isolated::Isolated;
use support::Logs;
use support::local::Local;
use support::phone::{Phone, configure_echo, start_daemon_with};
use term_herdr::HerdrRuntime;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    repo
}

/// How the creating client heard `session`'s shell came out.
async fn companion(desk: &mut Local, session: SessionId) -> ShellOutcome {
    desk.notice(|n| match n {
        Notice::Companion {
            session: s,
            outcome,
        } if *s == session => Some(outcome.clone()),
        _ => None,
    })
    .await
}

/// `session`'s live companions in hc.
async fn companions(hc: &HerdrRuntime, root: &Path, session: SessionId) -> Vec<TermId> {
    hc.list()
        .await
        .unwrap()
        .into_iter()
        .filter(|t| {
            t.state == TermState::Live
                && labels::is_companion(&root.to_string_lossy(), session, &t.labels)
        })
        .map(|t| t.id)
        .collect()
}

/// Waits until the shell, asked to leave a mark where it is, leaves it
/// in `dir`: whatever the shell, however narrow its screen.
async fn works_in(hc: &HerdrRuntime, term: TermId, dir: &str) {
    let mark = Path::new(dir).join("collie-was-here");
    hc.send(term, "echo here > collie-was-here".to_owned())
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + support::WAIT;
    while !mark.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the shell left no mark in {dir}:\n{}",
            hc.read(term, 0).await.unwrap()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // On Windows a file the shell is still writing cannot be removed:
    // once it has let go, it can.
    while let Err(e) = std::fs::remove_file(&mark) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the mark in {dir} stays: {e}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Stops `session`'s agent through its worker.
async fn stop(root: &Path, session: SessionId) {
    support::Client::connect(root, session)
        .await
        .shutdown()
        .await;
}

/// Asks `request` until collied has seen the agent stop.
async fn until_stopped(desk: &mut Local, request: impl Fn() -> Request) -> Reply {
    let deadline = tokio::time::Instant::now() + support::WAIT;
    loop {
        match desk.ask(request()).await {
            Reply::Refused(r) if r.why == Refused::SessionLive => {}
            reply => return reply,
        }
        assert!(tokio::time::Instant::now() < deadline, "never seen stopped");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Stops `session`'s agent through its worker, then resumes it once
/// collied has seen it stop.
async fn stop_and_resume(root: &Path, desk: &mut Local, session: SessionId) {
    stop(root, session).await;
    let resumed = until_stopped(desk, || Request::Resume { session }).await;
    assert_eq!(resumed, Reply::Done);
}

/// Starts a session at `place`: its one shell, as asked, where it works,
/// found again, and kept while its agent stops and comes back.
async fn one_shell(
    desk: &mut Local,
    hc: &HerdrRuntime,
    root: &Path,
    place: &Place,
    repo: &Path,
) -> (SessionId, TermId) {
    let session = testkit::new_session();
    let size = TermSize { cols: 46, rows: 30 };
    let created = desk
        .ask(Request::Create(NewSession {
            session,
            agent: "echo".to_owned(),
            place: place.clone(),
            mode: None,
            prompt: Vec::new(),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: Some(size),
        }))
        .await;
    assert_eq!(created, Reply::Created { session }, "{place:?}");
    let ShellOutcome::Opened {
        term,
        created: true,
    } = companion(desk, session).await
    else {
        panic!("no shell for {place:?}");
    };
    let info = hc.get(term).await.unwrap();
    assert_eq!((info.cols, info.rows), (46, 30));
    let cwd = match &place {
        Place::Directory { path } => path.clone(),
        Place::Worktree { .. } => {
            // The session's own worktree, not the repository.
            assert_ne!(Path::new(&info.cwd), repo);
            assert!(Path::new(&info.cwd).join("a.txt").is_file(), "{}", info.cwd);
            info.cwd.clone()
        }
    };
    assert_eq!(info.cwd, cwd);
    works_in(hc, term, &cwd).await;

    // Asked again: the same one.
    assert_eq!(
        desk.ask(Request::OpenShell {
            session,
            size: None
        })
        .await,
        Reply::Shell(ShellOutcome::Opened {
            term,
            created: false
        })
    );

    // The agent stops and comes back; the shell stays, alone.
    stop_and_resume(root, desk, session).await;
    assert_eq!(companions(hc, root, session).await, [term]);
    (session, term)
}

/// Deleted, its shell kept: the user's own now, still running.
async fn deleted_keeps(
    desk: &mut Local,
    hc: &HerdrRuntime,
    root: &Path,
    folder_session: SessionId,
    folder_shell: TermId,
) {
    stop(root, folder_session).await;
    let deleted = until_stopped(desk, || Request::Delete {
        session: folder_session,
        stop_shells: Vec::new(),
    })
    .await;
    assert_eq!(
        deleted,
        Reply::Deleted(ShellCleanup {
            stopped: Vec::new(),
            kept: vec![folder_shell],
            failed: Vec::new(),
            unseen: None,
            uncertain: Vec::new(),
            phase: core_schema::control::CleanupPhase::Settled,
        })
    );
    let kept = hc.get(folder_shell).await.unwrap();
    assert_eq!(kept.state, TermState::Live);
    assert_eq!(
        labels::scope(&root.to_string_lossy(), &kept.labels),
        labels::Scope::Ours(None)
    );
}

/// Its worktree goes only once its shell may stop: landing and
/// discarding are a phone's to ask.
async fn discard_waits_for(
    phone: &mut Phone,
    hc: &HerdrRuntime,
    root: &Path,
    tree_session: SessionId,
    tree_shell: TermId,
) {
    stop(root, tree_session).await;
    let deadline = tokio::time::Instant::now() + support::WAIT;
    let asked = loop {
        let asked = phone
            .ask(Request::Discard {
                session: tree_session,
                accept: None,
                stop_shells: Vec::new(),
            })
            .await;
        match asked {
            Reply::Refused(r) if r.why == Refused::SessionLive => {}
            asked => break asked,
        }
        assert!(tokio::time::Instant::now() < deadline, "never seen stopped");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let Reply::AtRisk(risk) = asked else {
        panic!("no risk: {asked:?}");
    };
    let tag = labels::shell_tag(&hc.get(tree_shell).await.unwrap().labels)
        .unwrap()
        .to_owned();
    let discard = |stop_shells| Request::Discard {
        session: tree_session,
        accept: Some(risk.token.clone()),
        stop_shells,
    };
    let refused = phone.ask(discard(Vec::new())).await;
    assert!(
        matches!(&refused, Reply::Refused(r)
            if r.why == (Refused::ShellsOpen { shells: vec![(tree_shell, tag.clone())] })),
        "{refused:?}"
    );
    assert!(matches!(
        phone.ask(discard(vec![tag])).await,
        Reply::Discarded { .. }
    ));
    assert_eq!(companions(hc, root, tree_session).await, []);
    assert!(hc.get(tree_shell).await.is_err(), "stopped and forgotten");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_session_gets_one_shell_in_its_folder_that_outlives_its_agent() {
    let core = Isolated::start("companions");
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon_with(&root, core.command.clone(), None).await;
    let listener = collied::local::bind(&root.join("run")).unwrap();
    tokio::spawn(collied::local::serve(listener, peers.clone()));
    let hc = HerdrRuntime::new(core.command.clone());
    let mut desk = Local::connect(&root).await;
    desk.greeting().await;

    // A folder named as people name them, and a worktree of a repository.
    let folder = dir.path().join("my app é");
    std::fs::create_dir(&folder).unwrap();
    let folder = dunce::canonicalize(&folder).unwrap();
    let repo = dunce::canonicalize(repo(dir.path())).unwrap();
    let places = [
        Place::Directory {
            path: folder.to_string_lossy().into_owned(),
        },
        Place::Worktree {
            repo: repo.to_string_lossy().into_owned(),
            base: None,
        },
    ];
    let mut made = Vec::new();
    for place in places {
        made.push(one_shell(&mut desk, &hc, &root, &place, &repo).await);
    }
    let [(folder_session, folder_shell), (tree_session, tree_shell)] = made[..] else {
        unreachable!();
    };

    deleted_keeps(&mut desk, &hc, &root, folder_session, folder_shell).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    discard_waits_for(&mut phone, &hc, &root, tree_session, tree_shell).await;

    // An unknown session has none to give.
    let unknown = desk
        .ask(Request::OpenShell {
            session: testkit::new_session(),
            size: None,
        })
        .await;
    assert!(
        matches!(&unknown, Reply::Refused(r) if r.why == Refused::NoSuchSession),
        "{unknown:?}"
    );
}
