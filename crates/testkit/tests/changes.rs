//! What a session changed, as a phone sees it (design §6, G-2): collied in
//! this process with its front, a worker it starts in a worktree of a real
//! repository, and the fake agent.
//!
//! - The worktree remembers its repository and the branch it came from.
//! - Ch0 lists the changes a page at a time, every page of one listing of
//!   the state its first page took, whatever changed meanwhile.
//! - Bulk sends one file's patch of that state, renames with where they
//!   came from; a state that is no id is refused.
//! - A viewer reads a file as it is now, or as it was in a state reviewed
//!   (a deleted one at the base); paths out of the session's folders, and
//!   relative ones given as absolute, are refused; binaries are described.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::path::Path;
use std::process::Command;

use core_ports::{Channel, EventStore as _};
use core_schema::bulk::{BulkBody, BulkDown, BulkUp, FileEnd, FileKind, FileSource};
use core_schema::collab::{ChangeKind, WorkspaceSource};
use core_schema::control::{
    CHANGES_PAGE, ChangesFrom, ChangesPage, NewSession, Place, Refused, Reply, Request,
};
use core_schema::ids::SessionId;
use support::phone::{Phone, Stream, configure_echo, ended, start_daemon, until};
use support::{Logs, text};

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

/// The files past a first page, so the listing takes two.
const MANY: u32 = CHANGES_PAGE + 40;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_lists_a_sessions_changes_and_reads_a_files_patch() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = repo(dir.path());
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let Reply::Created { session } = phone
        .ask(Request::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Worktree {
                repo: repo.to_str().unwrap().to_owned(),
                base: None,
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: None,
        }))
        .await
    else {
        panic!("the session did not start");
    };
    until(&mut phone, session, ended(1)).await;

    let store = store_sqlite::SqliteEventStore::open(
        &store_sqlite::StoreRoot::new(root.clone()),
        session,
        store_sqlite::Access::Reader,
    )
    .unwrap();
    let workspace = store.origin().workspace.clone();
    assert_eq!(
        workspace.source,
        Some(WorkspaceSource {
            repo: repo.to_str().unwrap().to_owned(),
            branch: Some("main".to_owned()),
        })
    );
    // The agent's work: an edit, a rename and many new files.
    let tree = Path::new(&workspace.path);
    std::fs::write(tree.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::rename(tree.join("old.txt"), tree.join("new.txt")).unwrap();
    for i in 0..MANY - 2 {
        std::fs::write(tree.join(format!("f{i:04}.txt")), "x\n").unwrap();
    }

    let first = changes(&mut phone, session, None).await;
    assert_eq!(first.total.files, MANY);
    assert_eq!(
        (first.total.added, first.total.removed),
        (u64::from(1 + MANY - 2), 0)
    );
    assert_eq!(first.files.len(), CHANGES_PAGE as usize);
    assert!(first.more);
    assert_eq!(first.files[0].path, "a.txt");
    assert_eq!(first.base, workspace.base.clone().unwrap());

    // Later work does not reach the listing begun.
    std::fs::write(tree.join("later.txt"), "later\n").unwrap();
    let more_of = ChangesFrom {
        at: first.at.clone(),
        after: CHANGES_PAGE,
    };
    let second = changes(&mut phone, session, Some(more_of)).await;
    assert_eq!(second.at, first.at);
    assert_eq!(second.files.len(), (MANY - CHANGES_PAGE) as usize);
    assert!(!second.more);
    let renamed = second.files.last().unwrap();
    assert_eq!(
        (renamed.path.as_str(), renamed.from.as_deref(), renamed.kind),
        ("new.txt", Some("old.txt"), ChangeKind::Renamed)
    );
    assert!(second.files.iter().all(|f| f.path != "later.txt"));
    // A new listing sees it.
    let again = changes(&mut phone, session, None).await;
    assert_eq!(again.total.files, MANY + 1);
    assert_ne!(again.at, first.at);

    let mut bulk = phone.channel(Channel::Bulk);
    let patch = patch_of(&mut bulk, session, &first.at, "a.txt", None).await;
    let patch = patch.unwrap();
    assert!(
        patch.contains("+two") && !patch.contains("f0000"),
        "{patch}"
    );
    let moved = patch_of(&mut bulk, session, &first.at, "new.txt", Some("old.txt")).await;
    assert!(moved.unwrap().contains("rename from old.txt"));
    let refused = patch_of(&mut bulk, session, "HEAD", "a.txt", None).await;
    assert!(refused.is_err(), "{refused:?}");

    refusals(&mut phone).await;
}

/// A repository with a commit on `main`.
fn repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join("old.txt"), "kept\nas it was\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);

    repo
}

/// A session that is not there, and one in no repository.
async fn refusals(phone: &mut Phone) {
    let reply = phone
        .ask(Request::Changes {
            session: SessionId([7; 16]),
            more_of: None,
        })
        .await;
    assert!(
        matches!(&reply, Reply::Refused(r) if r.why == Refused::NoSuchSession),
        "{reply:?}"
    );
    let plain = tempfile::tempdir().unwrap();
    let Reply::Created {
        session: plain_session,
    } = phone
        .ask(Request::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: plain.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: None,
        }))
        .await
    else {
        panic!("the session did not start");
    };
    let reply = phone
        .ask(Request::Changes {
            session: plain_session,
            more_of: None,
        })
        .await;
    assert!(
        matches!(&reply, Reply::Refused(r) if r.why == Refused::NotARepository),
        "{reply:?}"
    );
}

async fn changes(
    phone: &mut Phone,
    session: SessionId,
    more_of: Option<ChangesFrom>,
) -> ChangesPage {
    match phone.ask(Request::Changes { session, more_of }).await {
        Reply::Changes(page) => page,
        other => panic!("no changes: {other:?}"),
    }
}

/// One file's patch, whole, or why not.
async fn patch_of(
    bulk: &mut Stream,
    session: SessionId,
    at: &str,
    path: &str,
    from: Option<&str>,
) -> Result<String, String> {
    bulk.send(&BulkUp::Patch {
        id: 5,
        session,
        at: at.to_owned(),
        path: path.to_owned(),
        from: from.map(str::to_owned),
    })
    .await;
    let mut text = Vec::new();
    loop {
        let down: BulkDown = bulk.recv().await;
        assert_eq!(down.id, 5);
        match down.body {
            BulkBody::Chunk(chunk) => text.extend_from_slice(&chunk),
            BulkBody::PatchEnd { cut } => {
                assert!(!cut);
                return Ok(String::from_utf8(text).unwrap());
            }
            BulkBody::Failed(why) => return Err(why),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_viewer_reads_files_as_they_are_and_as_reviewed() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let repo = repo(dir.path());
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let Reply::Created { session } = phone
        .ask(Request::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Worktree {
                repo: repo.to_str().unwrap().to_owned(),
                base: None,
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: core_schema::ids::PromptId([1; 16]),
            shell: None,
        }))
        .await
    else {
        panic!("the session did not start");
    };
    until(&mut phone, session, ended(1)).await;
    let tree = {
        let store = store_sqlite::SqliteEventStore::open(
            &store_sqlite::StoreRoot::new(root.clone()),
            session,
            store_sqlite::Access::Reader,
        )
        .unwrap();
        std::path::PathBuf::from(&store.origin().workspace.path)
    };
    std::fs::write(tree.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::remove_file(tree.join("old.txt")).unwrap();
    std::fs::write(tree.join("b.bin"), [0_u8, 1, 2]).unwrap();
    let reviewed = changes(&mut phone, session, None).await;
    // Changed since it was reviewed.
    std::fs::write(tree.join("a.txt"), "one\ntwo\nthree\n").unwrap();

    let mut bulk = phone.channel(Channel::Bulk);
    let workspace = |path: &str| FileSource::Workspace {
        session,
        root: 0,
        path: path.to_owned(),
    };
    let revision = |at: &str, path: &str| FileSource::Revision {
        session,
        at: at.to_owned(),
        path: path.to_owned(),
    };
    let text_end = |size| FileEnd {
        kind: FileKind::Text,
        size: Some(size),
        first_line: 1,
        cut: false,
        changed: false,
    };
    assert_eq!(
        file_of(&mut bulk, 1, workspace("a.txt")).await,
        Ok(("one\ntwo\nthree\n".to_owned(), text_end(14)))
    );
    assert_eq!(
        file_of(&mut bulk, 2, revision(&reviewed.at, "a.txt")).await,
        Ok(("one\ntwo\n".to_owned(), text_end(8)))
    );
    assert_eq!(
        file_of(&mut bulk, 3, revision(&reviewed.base, "old.txt")).await,
        Ok(("kept\nas it was\n".to_owned(), text_end(15)))
    );
    let absolute = FileSource::Absolute {
        path: tree.join("a.txt").to_str().unwrap().to_owned(),
    };
    assert!(file_of(&mut bulk, 4, absolute).await.is_ok());
    let (_, binary) = file_of(&mut bulk, 5, workspace("b.bin")).await.unwrap();
    assert_eq!(binary.kind, FileKind::Binary { mime: None });

    let refused = [
        workspace("../outside"),
        FileSource::Absolute {
            path: "relative.txt".to_owned(),
        },
        workspace("gone.txt"),
        revision(&reviewed.at, "gone.txt"),
        workspace("."),
    ];
    for (id, source) in (10..).zip(refused) {
        let got = file_of(&mut bulk, id, source.clone()).await;
        assert!(got.is_err(), "{source:?}: {got:?}");
    }

    // A read cancelled sends nothing past what had gone; the next is whole.
    bulk.send(&BulkUp::File {
        id: 20,
        source: workspace("a.txt"),
        around: None,
    })
    .await;
    bulk.send(&BulkUp::Cancel { id: 20 }).await;
    let read = file_of(&mut bulk, 21, workspace("a.txt")).await;
    assert!(read.is_ok(), "{read:?}");
}

/// A file read whole, as text, and how it ended; or why not. Frames of
/// other reads, cancelled, are passed over.
async fn file_of(
    bulk: &mut Stream,
    id: u32,
    source: FileSource,
) -> Result<(String, FileEnd), String> {
    bulk.send(&BulkUp::File {
        id,
        source,
        around: None,
    })
    .await;
    let mut text = Vec::new();
    loop {
        let down: BulkDown = bulk.recv().await;
        if down.id != id {
            assert!(
                matches!(down.body, BulkBody::Chunk(_) | BulkBody::FileEnd(_)),
                "{down:?}"
            );
            continue;
        }
        match down.body {
            BulkBody::Chunk(chunk) => text.extend_from_slice(&chunk),
            BulkBody::FileEnd(end) => return Ok((String::from_utf8(text).unwrap(), end)),
            BulkBody::Failed(why) => return Err(why),
            other => panic!("{other:?}"),
        }
    }
}
