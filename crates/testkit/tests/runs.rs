//! Parallel runs, as a phone asks for them (G-3): collied in this process
//! with its front, members' workers in worktrees of a real repository, and
//! the fake agent.
//!
//! - A run is answered once kept; every member starts from the same
//!   commit, on the same branch, and its session knows its run. Asking
//!   again answers the same; other parameters are refused, and so are runs
//!   of no member, too many, an unknown agent or a base that is not there.
//! - A client that connects later hears of every run.
//! - A cancelled run starts no member after the cancel.
//! - A run goes by itself once its members' sessions are deleted; one
//!   whose members all failed before their sessions began stays until it is
//!   forgotten.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::path::Path;
use std::process::Command;

use core_schema::collab::Liveness;
use core_schema::control::{Notice, Refused, Reply, Request, SessionCommand, ShellCleanup};
use core_schema::event::StopReason;
use core_schema::ids::RunId;
use core_schema::run::{Diff, Excerpt, MAX_MEMBERS, NewRun, Run, RunAgent, RunMember, Stage};
use support::phone::{Phone, configure_echo, start_daemon, until};
use support::{Logs, text};

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn new_run(n: u8, repo: &Path, count: u8) -> NewRun {
    NewRun {
        run: RunId([n; 16]),
        agents: vec![RunAgent {
            agent: "echo".to_owned(),
            count,
            mode: None,
        }],
        repo: repo.to_str().unwrap().to_owned(),
        base: None,
        prompt: text("hello"),
    }
}

async fn create(phone: &mut Phone, new: NewRun) -> Reply {
    phone.ask(Request::CreateRun(new)).await
}

/// The phone's next news of `run` that `wanted` accepts.
async fn run_until(phone: &mut Phone, run: RunId, wanted: impl Fn(&Run) -> bool) -> Run {
    phone
        .notice(|n| match n {
            Notice::Run(r) if r.run == run && wanted(r) => Some(r.clone()),
            _ => None,
        })
        .await
}

fn refused_for(reply: &Reply, why: &Refused) -> bool {
    matches!(reply, Reply::Refused(r) if r.why == *why)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_runs_one_prompt_in_several_worktrees() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;

    refusals(&mut phone, &repo).await;

    let new = new_run(1, &repo, 2);
    let Reply::Run(asked) = create(&mut phone, new.clone()).await else {
        panic!("no run");
    };
    assert_eq!(
        (asked.base.as_str(), asked.branch.as_deref()),
        (head.as_str(), Some("main"))
    );
    assert_eq!(asked.prompt, "hello");
    assert_eq!(asked.members.len(), 2);
    let Reply::Run(again) = create(&mut phone, new.clone()).await else {
        panic!("not the same run");
    };
    let sessions = |r: &Run| r.members.iter().map(|m| m.session).collect::<Vec<_>>();
    assert_eq!(sessions(&again), sessions(&asked));
    let mut other = new.clone();
    other.prompt = text("something else");
    let refused = create(&mut phone, other).await;
    assert!(refused_for(&refused, &Refused::RunDiffers), "{refused:?}");

    let done = run_until(&mut phone, asked.run, |r| {
        r.members.iter().all(|m| m.stage == Stage::Prompted)
    })
    .await;
    for member in &done.members {
        let row = until(&mut phone, member.session, |s| s.ended.is_some()).await;
        assert_eq!(
            row.run,
            Some(RunMember {
                run: asked.run,
                ordinal: member.ordinal
            })
        );
        assert_eq!(row.workspace.base.as_deref(), Some(head.as_str()));
        let source = row.workspace.source.as_ref().unwrap();
        assert_eq!(source.branch.as_deref(), Some("main"));
    }
    let refused = phone.ask(Request::ForgetRun { run: asked.run }).await;
    assert!(refused_for(&refused, &Refused::RunInUse), "{refused:?}");
    summarised(&mut phone, &root, &done).await;

    // A client that connects now hears of it.
    let mut later = Phone::connect(2, host, &peers).await;
    let runs = later
        .notice(|n| match n {
            Notice::Runs(runs) => Some(runs.clone()),
            _ => None,
        })
        .await;
    assert!(runs.iter().any(|r| r.run == asked.run), "{runs:?}");

    cancelling(&mut phone, &root, &repo).await;

    // Its members' sessions deleted, the run goes.
    for member in &done.members {
        let shutdown = Request::Command {
            session: member.session,
            command: SessionCommand::Shutdown,
        };
        assert_eq!(phone.ask(shutdown).await, Reply::Done);
        until(&mut phone, member.session, |s| s.liveness == Liveness::Dead).await;
        let deleted = phone
            .ask(Request::Delete {
                session: member.session,
                stop_shells: Vec::new(),
            })
            .await;
        // This host has no terminals: no shells to clean up.
        assert_eq!(deleted, Reply::Deleted(ShellCleanup::default()));
    }
    phone
        .notice(|n| matches!(n, Notice::RunGone(r) if *r == asked.run).then_some(()))
        .await;

    drop((phone, later));
    all_failing(&dir.path().join("broken"), &repo).await;
}

/// Side by side: how each member's last turn stopped, what it said, and
/// what it changed.
async fn summarised(phone: &mut Phone, root: &Path, run: &Run) {
    let first = run.members[0].session;
    let tree = root
        .join("workspaces")
        .join("worktrees")
        .join(core_schema::hex::hex(&first.0));
    std::fs::write(tree.join("b.txt"), "two\nthree\n").unwrap();
    let Reply::RunSummary(summary) = phone.ask(Request::RunSummary { run: run.run }).await else {
        panic!("no summary");
    };
    assert_eq!(summary.run, run.run);
    let totals: Vec<_> = summary
        .members
        .iter()
        .map(|m| {
            let compared = m.compared.as_ref().expect("a session");
            assert_eq!(compared.stop, Some(StopReason::EndTurn));
            assert_eq!(
                compared.reply,
                Some(Excerpt {
                    text: "echo: hello".to_owned(),
                    cut: false
                })
            );
            assert_eq!(compared.closed, None);
            match &compared.changes {
                Diff::Totals(t) => (m.ordinal, t.files, t.added, t.removed),
                other => panic!("{other:?}"),
            }
        })
        .collect();
    assert_eq!(totals, [(0, 1, 2, 0), (1, 0, 0, 0)]);
    let unknown = phone
        .ask(Request::RunSummary {
            run: RunId([0xee; 16]),
        })
        .await;
    assert!(refused_for(&unknown, &Refused::NoSuchRun), "{unknown:?}");
}

async fn refusals(phone: &mut Phone, repo: &Path) {
    let none = create(phone, new_run(9, repo, 0)).await;
    assert!(refused_for(&none, &Refused::RunSize), "{none:?}");
    let max = u8::try_from(MAX_MEMBERS).unwrap();
    let many = create(phone, new_run(9, repo, max + 1)).await;
    assert!(refused_for(&many, &Refused::RunSize), "{many:?}");
    let mut stranger = new_run(9, repo, 1);
    "nobody".clone_into(&mut stranger.agents[0].agent);
    let refused = create(phone, stranger).await;
    assert!(
        refused_for(
            &refused,
            &Refused::NoSuchAgent {
                agent: "nobody".to_owned()
            }
        ),
        "{refused:?}"
    );
    let mut nowhere = new_run(9, repo, 1);
    nowhere.base = Some("no-such-branch".to_owned());
    let refused = create(phone, nowhere).await;
    assert!(
        refused_for(
            &refused,
            &Refused::NoSuchBase {
                base: "no-such-branch".to_owned()
            }
        ),
        "{refused:?}"
    );
}

/// Cancelled at once: whatever had not started never does, and leaves no
/// worktree behind.
async fn cancelling(phone: &mut Phone, root: &Path, repo: &Path) {
    let max = u8::try_from(MAX_MEMBERS).unwrap();
    let Reply::Run(asked) = create(phone, new_run(2, repo, max)).await else {
        panic!("no run");
    };
    // Not kept while another writer has runs.db: refused, and asked again.
    let blocker =
        rusqlite::Connection::open(store_sqlite::StoreRoot::new(root).runs_path()).unwrap();
    blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let Reply::Refused(why) = phone.ask(Request::CancelRun { run: asked.run }).await else {
        panic!("a cancel not kept was not refused");
    };
    assert!(why.detail.contains("could not keep that"), "{}", why.detail);
    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    let Reply::Run(cancelled) = phone.ask(Request::CancelRun { run: asked.run }).await else {
        panic!("not cancelled");
    };
    assert!(cancelled.cancelled);
    let settled = run_until(phone, asked.run, Run::is_settled).await;
    assert!(settled.cancelled);
    for member in &settled.members {
        let tree = root
            .join("workspaces")
            .join("worktrees")
            .join(core_schema::hex::hex(&member.session.0));
        match &member.stage {
            Stage::Prompted => assert!(tree.is_dir()),
            Stage::Cancelled => assert!(!tree.exists(), "{member:?}"),
            other => panic!("{other:?}"),
        }
    }
}

/// A host where no worktree can be made: every member fails before its
/// session begins, and the run stays until it is forgotten.
async fn all_failing(root: &Path, repo: &Path) {
    configure_echo(root);
    let _logs = Logs(root.to_owned());
    std::fs::create_dir_all(root.join("workspaces")).unwrap();
    std::fs::write(root.join("workspaces").join("worktrees"), "not a directory").unwrap();
    let (host, peers, _seen) = start_daemon(root).await;
    let phone = &mut Phone::connect(1, host, &peers).await;
    let Reply::Run(asked) = create(phone, new_run(3, repo, 2)).await else {
        panic!("no run");
    };
    let settled = run_until(phone, asked.run, Run::is_settled).await;
    for member in &settled.members {
        assert!(
            matches!(&member.stage, Stage::Failed { started: false, .. }),
            "{member:?}"
        );
    }
    let Reply::RunSummary(summary) = phone.ask(Request::RunSummary { run: asked.run }).await else {
        panic!("no summary");
    };
    assert!(
        summary.members.iter().all(|m| m.compared.is_none()),
        "{summary:?}"
    );
    assert_eq!(
        phone.ask(Request::ForgetRun { run: asked.run }).await,
        Reply::Done
    );
    phone
        .notice(|n| matches!(n, Notice::RunGone(r) if *r == asked.run).then_some(()))
        .await;
    let refused = phone.ask(Request::ForgetRun { run: asked.run }).await;
    assert!(refused_for(&refused, &Refused::NoSuchRun), "{refused:?}");
}
