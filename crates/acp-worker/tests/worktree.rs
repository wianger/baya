//! Worktrees are made without running the repository's hooks or filters.

use std::path::Path;
use std::process::Command;

use acp_worker::worktree::{self, Kind, Spec};

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn hooks_and_filters_never_run() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    // Line endings are the user's choice (Windows runners convert them);
    // this test is about hooks and filters only.
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.bin filter=evil\n").unwrap();
    std::fs::create_dir(repo.join("sub")).unwrap();
    std::fs::write(repo.join("sub/.gitattributes"), "*.dat filter=nested\n").unwrap();
    std::fs::write(repo.join("x.bin"), "raw\n").unwrap();
    std::fs::write(repo.join("sub/y.dat"), "raw too\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    // A smudge that fails, a required driver nobody configured, and a hook
    // that leaves a mark.
    let marker = dir.path().join("HOOK_RAN");
    git(&repo, &["config", "filter.evil.smudge", "false"]);
    git(&repo, &["config", "filter.evil.required", "true"]);
    git(&repo, &["config", "filter.nested.required", "true"]);
    let hooks = repo.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let path = dir.path().join("session");
    let spec = Spec {
        repo: repo.clone(),
        path: path.clone(),
        branch: "cockpit/session".to_owned(),
        base: None,
    };
    let empty = dir.path().join("empty-hooks");
    assert_eq!(worktree::create(&spec, &empty).unwrap(), Kind::Git);
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("x.bin")).unwrap(),
        "raw\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("sub/y.dat")).unwrap(),
        "raw too\n"
    );
    assert!(!marker.exists(), "the post-checkout hook ran");
    assert!(matches!(
        worktree::create(&spec, &empty),
        Err(worktree::Error::Exists(_))
    ));
}
