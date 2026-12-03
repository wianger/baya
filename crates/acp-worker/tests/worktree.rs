//! A session's worktree is the standard `git worktree add`.

use std::path::Path;
use std::process::Command;

use acp_worker::worktree::{self, Kind, Spec};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_worktree_gets_its_own_branch() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    let first = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(&repo, &["commit", "--quiet", "-am", "two"]);

    let path = dir.path().join("session");
    let spec = Spec {
        repo: repo.clone(),
        path: path.clone(),
        branch: "cockpit/session".to_owned(),
        base: Some(first.trim().to_owned()),
    };
    assert_eq!(worktree::create(&spec).unwrap(), Kind::Git);
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(
        git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "cockpit/session"
    );
    // The repository's own checkout is untouched.
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "two\n"
    );
    assert!(matches!(
        worktree::create(&spec),
        Err(worktree::Error::Exists(_))
    ));
}
