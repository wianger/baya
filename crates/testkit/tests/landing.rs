//! Ending a worktree session, as a phone does it (design §6, G-2): collied
//! in this process with its front, workers it starts in worktrees of a real
//! repository, and the fake agent.
//!
//! - Landing is refused while the session runs, and once what was reviewed
//!   changed.
//! - Work that cannot be brought in (its branch checked out) is committed
//!   on the session's own branch and leaves it open; landing again once it
//!   can closes it: the branch moved on, the worktree and its branch gone,
//!   the log saying so, its changes read from the repository, resuming
//!   refused.
//! - Discarding is refused while it would lose work, unless forced; it
//!   closes the session too.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::path::Path;
use std::process::Command;

use core_ports::EventStore as _;
use core_schema::collab::Liveness;
use core_schema::control::{
    ChangesPage, Integration, NewSession, Place, Refused, Reply, Request, SessionCommand,
};
use core_schema::event::{Closed, Event, StateField};
use core_schema::hex::hex;
use core_schema::ids::SessionId;
use store_sqlite::{Access, SqliteEventStore, StoreRoot};
use support::phone::{Phone, configure_echo, ended, start_daemon, until};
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_lands_one_session_and_discards_another() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    // Who commits what lands: the host's own identity.
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;

    let session = worktree_session(&mut phone, &repo).await;
    let tree = workspace(&root, session);
    std::fs::write(tree.join("b.txt"), "two\n").unwrap();
    let at = changes(&mut phone, session).await.at;
    let refused = land(&mut phone, session, &at).await;
    assert!(refused_for(&refused, &Refused::SessionLive), "{refused:?}");
    stop(&mut phone, session).await;

    std::fs::write(tree.join("c.txt"), "three\n").unwrap();
    let refused = land(&mut phone, session, &at).await;
    assert!(
        refused_for(&refused, &Refused::WorkspaceChanged),
        "{refused:?}"
    );
    let at = changes(&mut phone, session).await.at;

    // `main` is checked out in the repository: committed, not brought in.
    let Reply::Landed(first) = land(&mut phone, session, &at).await else {
        panic!("not landed");
    };
    let own = format!("collie-{}", hex(&session.0));
    assert_eq!(first.branch.as_deref(), Some(own.as_str()));
    assert_eq!(first.into.as_deref(), Some("main"));
    assert!(
        matches!(&first.integration, Integration::CheckedOut { .. }),
        "{first:?}"
    );
    assert!(!first.closed);
    assert_eq!(git(&repo, &["rev-parse", &own]), first.commit);
    assert!(tree.is_dir());

    // Once it is not, landing again brings the same commit in.
    git(&repo, &["checkout", "--quiet", "--detach"]);
    let Reply::Landed(landed) = land(&mut phone, session, &at).await else {
        panic!("not landed");
    };
    assert_eq!(landed.integration, Integration::FastForward);
    assert!(landed.closed);
    assert_eq!(landed.commit, first.commit);
    assert_eq!(git(&repo, &["rev-parse", "main"]), landed.commit);
    assert_eq!(git(&repo, &["branch", "--list", &own]), "");
    assert!(!tree.exists());
    assert_eq!(
        closed(&root, session).await,
        Some(Closed::Landed {
            commit: landed.commit.clone(),
            into: "main".to_owned(),
        })
    );
    landed_after(&mut phone, session, &landed.commit).await;

    discarding(&mut phone, &root, &repo).await;
}

/// A landed session's changes come from its repository; it neither lands
/// nor runs again, and is deleted as any other.
async fn landed_after(phone: &mut Phone, session: SessionId, commit: &str) {
    let after = changes(phone, session).await;
    assert_eq!(after.at, commit);
    let paths: Vec<_> = after.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["b.txt", "c.txt"]);
    let again = land(phone, session, commit).await;
    assert!(refused_for(&again, &Refused::SessionClosed), "{again:?}");
    let resumed = phone.ask(Request::Resume { session }).await;
    assert!(
        refused_for(&resumed, &Refused::SessionClosed),
        "{resumed:?}"
    );
    assert_eq!(phone.ask(Request::Delete { session }).await, Reply::Done);
}

async fn discarding(phone: &mut Phone, root: &Path, repo: &Path) {
    let session = worktree_session(phone, repo).await;
    let tree = workspace(root, session);
    stop(phone, session).await;
    std::fs::write(tree.join("draft.txt"), "draft\n").unwrap();
    let refused = phone
        .ask(Request::Discard {
            session,
            force: false,
        })
        .await;
    let Reply::Refused(refusal) = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!(
        refusal.why,
        Refused::WouldLose {
            changed: 1,
            paths: vec!["draft.txt".to_owned()],
            unlanded: 0,
            ignored: Vec::new(),
        }
    );
    assert!(tree.join("draft.txt").is_file());
    let discarded = phone
        .ask(Request::Discard {
            session,
            force: true,
        })
        .await;
    assert_eq!(discarded, Reply::Discarded { kept: None });
    assert!(!tree.exists());
    let own = format!("collie-{}", hex(&session.0));
    assert_eq!(git(repo, &["branch", "--list", &own]), "");
    assert_eq!(
        closed(root, session).await,
        Some(Closed::Discarded { kept: None })
    );
    let listed = phone
        .ask(Request::Changes {
            session,
            more_of: None,
        })
        .await;
    assert!(refused_for(&listed, &Refused::SessionClosed), "{listed:?}");
    // Discarding again finds nothing left, and says what it said.
    let again = phone
        .ask(Request::Discard {
            session,
            force: false,
        })
        .await;
    assert_eq!(again, Reply::Discarded { kept: None });
}

async fn worktree_session(phone: &mut Phone, repo: &Path) -> SessionId {
    let Reply::Created { session } = phone
        .ask(Request::Create(NewSession {
            agent: "echo".to_owned(),
            place: Place::Worktree {
                repo: repo.to_str().unwrap().to_owned(),
                base: None,
            },
            mode: None,
            prompt: text("hello"),
        }))
        .await
    else {
        panic!("the session did not start");
    };
    until(phone, session, ended(1)).await;
    session
}

fn workspace(root: &Path, session: SessionId) -> std::path::PathBuf {
    let store =
        SqliteEventStore::open(&StoreRoot::new(root.to_owned()), session, Access::Reader).unwrap();
    std::path::PathBuf::from(&store.origin().workspace.path)
}

async fn stop(phone: &mut Phone, session: SessionId) {
    let shutdown = Request::Command {
        session,
        command: SessionCommand::Shutdown,
    };
    assert_eq!(phone.ask(shutdown).await, Reply::Done);
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
}

async fn land(phone: &mut Phone, session: SessionId, at: &str) -> Reply {
    phone
        .ask(Request::Land {
            session,
            at: at.to_owned(),
            message: "Add b and c".to_owned(),
            integrate: true,
        })
        .await
}

async fn changes(phone: &mut Phone, session: SessionId) -> ChangesPage {
    match phone
        .ask(Request::Changes {
            session,
            more_of: None,
        })
        .await
    {
        Reply::Changes(page) => page,
        other => panic!("no changes: {other:?}"),
    }
}

fn refused_for(reply: &Reply, why: &Refused) -> bool {
    matches!(reply, Reply::Refused(r) if &r.why == why)
}

/// How `session` ended, as its log says.
async fn closed(root: &Path, session: SessionId) -> Option<Closed> {
    let store =
        SqliteEventStore::open(&StoreRoot::new(root.to_owned()), session, Access::Reader).unwrap();
    store_sqlite::read_all(&store)
        .await
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|p| match p.event {
            Event::StateUpdate(StateField::Closed(closed)) => Some(closed),
            _ => None,
        })
}
