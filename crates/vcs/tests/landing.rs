//! Landing, retiring and discarding worktrees on real git and jj
//! repositories. The jj tests need `jj` 0.47.1 on `PATH`.

use std::path::{Path, PathBuf};
use std::process::Command;

use vcs::{Integration, Landed, Landing};

fn run(program: &str, dir: &Path, args: &[&str]) -> String {
    let out = Command::new(program)
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("JJ_USER", "t")
        .env("JJ_EMAIL", "t@example.com")
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e} (is it installed?)"));
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    run("git", dir, args)
}

fn jj(dir: &Path, args: &[&str]) -> String {
    run("jj", dir, args)
}

fn rev(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", rev]).trim().to_owned()
}

const OWN: &str = "collie/one";

/// A repository on `elsewhere`, so `main` is checked out nowhere, and a
/// worktree of it from `main` on [`OWN`].
fn git_landing(dir: &Path) -> (PathBuf, PathBuf) {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["config", "user.name", "t"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    git(&repo, &["switch", "--quiet", "-c", "elsewhere"]);
    let wt = dir.join("wt");
    let made = vcs::worktree(
        &repo,
        &wt,
        OWN,
        &vcs::start_point(&repo, Some("main")).unwrap(),
    )
    .unwrap();
    assert_eq!(made.branch.as_deref(), Some("main"));
    (repo, wt)
}

/// Lands what the workspace holds now.
fn land(ws: &Path, own: &str, into: Option<&str>, how: Landing) -> Landed {
    vcs::land(ws, own, &vcs::state(ws).unwrap(), "work", into, how).unwrap()
}

/// A commit on `main` of the repository, made where `main` is checked out
/// for a moment.
fn on_main(repo: &Path, file: &str, text: &str) {
    git(repo, &["switch", "--quiet", "main"]);
    std::fs::write(repo.join(file), text).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "--quiet", "-m", file]);
    git(repo, &["switch", "--quiet", "elsewhere"]);
}

#[test]
fn a_git_worktree_fast_forwards_once_and_never_lands_unreviewed_work() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    let landed = land(&wt, OWN, Some("main"), Landing::Integrate);
    assert_eq!(landed.integrated, Integration::FastForward);
    assert_eq!(landed.branch.as_deref(), Some(OWN));
    assert_eq!(rev(&repo, "main"), landed.commit);
    assert_eq!(git(&wt, &["log", "-1", "--format=%s"]).trim(), "work");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    let again = land(&wt, OWN, Some("main"), Landing::Integrate);
    assert_eq!(again.integrated, Integration::Already);

    let stale = vcs::state(&wt).unwrap();
    std::fs::write(wt.join("c.txt"), "c\n").unwrap();
    let before = rev(&wt, "HEAD");
    let refused = vcs::land(&wt, OWN, &stale, "x", Some("main"), Landing::Integrate);
    assert!(matches!(refused, Err(vcs::Error::Changed)), "{refused:?}");
    assert_eq!(rev(&wt, "HEAD"), before);

    // Only on its own branch: one the agent switched to may be anybody's.
    git(&wt, &["switch", "--quiet", "-c", "theirs"]);
    let at = vcs::state(&wt).unwrap();
    let refused = vcs::land(&wt, OWN, &at, "x", Some("main"), Landing::Integrate);
    assert!(
        matches!(refused, Err(vcs::Error::Unresolved(_))),
        "{refused:?}"
    );
    assert_eq!(rev(&wt, "HEAD"), before);
}

#[test]
fn a_git_worktree_merges_into_a_branch_that_moved_on() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    on_main(&repo, "d.txt", "d\n");
    let old = rev(&repo, "main");
    std::fs::write(wt.join("c.txt"), "c\n").unwrap();
    let landed = land(&wt, OWN, Some("main"), Landing::Integrate);
    let Integration::Merged { merge } = landed.integrated else {
        panic!("{landed:?}");
    };
    assert_eq!(rev(&repo, "main"), merge);
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%P", "main"]).trim(),
        format!("{old} {}", landed.commit)
    );
    let tree = git(&repo, &["ls-tree", "--name-only", "main"]);
    assert!(tree.contains("c.txt") && tree.contains("d.txt"), "{tree}");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn a_git_worktree_leaves_a_branch_it_cannot_or_was_not_to_move() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    // Both changed one line.
    on_main(&repo, "a.txt", "main's\n");
    let old = rev(&repo, "main");
    std::fs::write(wt.join("a.txt"), "the session's\n").unwrap();
    let landed = land(&wt, OWN, Some("main"), Landing::Integrate);
    let paths = vec!["a.txt".to_owned()];
    assert_eq!(landed.integrated, Integration::Conflicts { paths });
    assert_eq!(rev(&repo, "main"), old);
    assert_eq!(rev(&wt, "HEAD"), landed.commit);

    // Checked out: never moved; merged by hand, it is there.
    git(&repo, &["switch", "--quiet", "main"]);
    std::fs::write(wt.join("a.txt"), "one\n").unwrap();
    let landed = land(&wt, OWN, Some("main"), Landing::Integrate);
    let Integration::CheckedOut { worktree } = landed.integrated else {
        panic!("{landed:?}");
    };
    assert_eq!(
        std::fs::canonicalize(worktree).unwrap(),
        std::fs::canonicalize(&repo).unwrap()
    );
    assert_eq!(rev(&repo, "main"), old);
    git(&repo, &["merge", "--quiet", "--no-edit", OWN]);
    let again = land(&wt, OWN, Some("main"), Landing::Integrate);
    assert_eq!(again.integrated, Integration::Already);

    std::fs::write(wt.join("f.txt"), "f\n").unwrap();
    let landed = land(&wt, OWN, Some("main"), Landing::CommitOnly);
    assert_eq!(landed.integrated, Integration::NotAsked);
    let landed = land(&wt, OWN, None, Landing::Integrate);
    assert_eq!(landed.integrated, Integration::NoBranch);
}

#[test]
fn a_git_worktree_retires_only_when_empty_and_discards_after_naming_the_loss() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    let base = rev(&repo, "main");
    std::fs::create_dir(wt.join("target")).unwrap();
    std::fs::write(wt.join("target").join("out"), "built\n").unwrap();
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    let risk = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    assert_eq!(risk.changed, ["b.txt"]);
    assert_eq!(risk.unlanded, 0);
    assert_eq!(risk.ignored, ["target/"]);

    let landed = land(&wt, OWN, Some("main"), Landing::Integrate);
    assert_eq!(landed.integrated, Integration::FastForward);
    // Something written after: kept.
    std::fs::write(wt.join("late.txt"), "late\n").unwrap();
    assert!(matches!(
        vcs::retire(&wt, OWN, &landed.commit),
        Err(vcs::Error::Changed)
    ));
    std::fs::remove_file(wt.join("late.txt")).unwrap();
    // What it ignores is the user's to discard: kept too.
    assert!(matches!(
        vcs::retire(&wt, OWN, &landed.commit),
        Err(vcs::Error::Changed)
    ));
    std::fs::remove_dir_all(wt.join("target")).unwrap();
    vcs::retire(&wt, OWN, &landed.commit).unwrap();
    assert!(!wt.exists());
    assert_eq!(git(&repo, &["branch", "--list", OWN]), "");
    assert_eq!(rev(&repo, "main"), landed.commit);

    // Another, with work committed and not landed, discarded.
    let other = dir.path().join("other");
    vcs::worktree(
        &repo,
        &other,
        "collie/two",
        &vcs::start_point(&repo, Some("main")).unwrap(),
    )
    .unwrap();
    std::fs::write(other.join("c.txt"), "c\n").unwrap();
    land(&other, "collie/two", Some("main"), Landing::CommitOnly);
    std::fs::write(other.join("d.txt"), "d\n").unwrap();
    let risk = vcs::at_risk(&other, "collie/two", &base, Some("main")).unwrap();
    assert_eq!(
        (risk.changed.as_slice(), risk.unlanded),
        (&["d.txt".to_owned()][..], 1)
    );
    assert_eq!(vcs::kept(&other).unwrap(), None);
    vcs::discard_worktree(&other, "collie/two", risk.branch.as_deref(), || Ok(())).unwrap();
    assert!(!other.exists());
    assert_eq!(git(&repo, &["branch", "--list", "collie/two"]), "");
}

/// A jj repository with a commit on bookmark `trunk`, and a workspace of
/// it from there.
fn jj_landing(dir: &Path) -> (PathBuf, PathBuf) {
    let repo = dir.join("jjrepo");
    std::fs::create_dir(&repo).unwrap();
    jj(&repo, &["git", "init", "--quiet"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    jj(&repo, &["commit", "--quiet", "-m", "one"]);
    jj(&repo, &["bookmark", "create", "trunk", "-r", "@-"]);
    let ws = dir.join("ws");
    let made = vcs::worktree(
        &repo,
        &ws,
        "lander",
        &vcs::start_point(&repo, None).unwrap(),
    )
    .unwrap();
    assert_eq!(made.branch.as_deref(), Some("trunk"));
    (repo, ws)
}

fn trunk(repo: &Path) -> String {
    jj(
        repo,
        &["log", "--no-graph", "-r", "trunk", "-T", "commit_id"],
    )
}

/// A change on `trunk` in the repository's own workspace.
fn on_trunk(repo: &Path, file: &str, text: &str) {
    jj(repo, &["new", "trunk"]);
    std::fs::write(repo.join(file), text).unwrap();
    jj(repo, &["commit", "-m", file]);
    jj(repo, &["bookmark", "set", "trunk", "-r", "@-"]);
}

#[test]
fn a_jj_workspace_fast_forwards_once_and_never_lands_unreviewed_work() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, ws) = jj_landing(dir.path());
    std::fs::write(ws.join("b.txt"), "b\n").unwrap();
    let landed = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    assert_eq!(landed.integrated, Integration::FastForward);
    assert_eq!(trunk(&repo), landed.commit);
    let said = jj(&ws, &["log", "--no-graph", "-r", "@-", "-T", "description"]);
    assert_eq!(said.trim(), "work");
    let again = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    assert_eq!(again.integrated, Integration::Already);

    let stale = vcs::state(&ws).unwrap();
    std::fs::write(ws.join("c.txt"), "c\n").unwrap();
    let refused = vcs::land(
        &ws,
        "lander",
        &stale,
        "x",
        Some("trunk"),
        Landing::Integrate,
    );
    assert!(matches!(refused, Err(vcs::Error::Changed)), "{refused:?}");
}

#[test]
fn a_jj_workspace_merges_into_a_bookmark_that_moved_on_unless_it_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, ws) = jj_landing(dir.path());
    on_trunk(&repo, "d.txt", "d\n");
    let old = trunk(&repo);
    std::fs::write(ws.join("c.txt"), "c\n").unwrap();
    let landed = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    let Integration::Merged { merge } = landed.integrated else {
        panic!("{landed:?}");
    };
    assert_eq!(trunk(&repo), merge);
    let parents = jj(
        &repo,
        &[
            "log",
            "--no-graph",
            "-r",
            "parents(trunk)",
            "-T",
            r#"commit_id ++ " ""#,
        ],
    );
    let mut parents: Vec<&str> = parents.split_whitespace().collect();
    parents.sort_unstable();
    let mut wanted = vec![old.as_str(), landed.commit.as_str()];
    wanted.sort_unstable();
    assert_eq!(parents, wanted);

    on_trunk(&repo, "a.txt", "trunk's\n");
    let old = trunk(&repo);
    std::fs::write(ws.join("a.txt"), "the session's\n").unwrap();
    let landed = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    let paths = vec!["a.txt".to_owned()];
    assert_eq!(landed.integrated, Integration::Conflicts { paths });
    assert_eq!(trunk(&repo), old);
    // Nothing of the merge is left, and the workspace is back on its work.
    let left = jj(
        &repo,
        &["log", "--no-graph", "-r", "conflicts()", "-T", "commit_id"],
    );
    assert_eq!(left, "");
    let on = jj(&ws, &["log", "--no-graph", "-r", "@-", "-T", "commit_id"]);
    assert_eq!(on, landed.commit);
}

#[test]
fn a_jj_workspace_retires_when_empty_and_keeps_its_changes_when_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, ws) = jj_landing(dir.path());
    let base = trunk(&repo);
    std::fs::write(ws.join("b.txt"), "b\n").unwrap();
    let risk = vcs::at_risk(&ws, "lander", &base, Some("trunk")).unwrap();
    assert_eq!(
        (risk.changed.as_slice(), risk.unlanded),
        (&["b.txt".to_owned()][..], 0)
    );
    let landed = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    assert_eq!(landed.integrated, Integration::FastForward);
    vcs::retire(&ws, "lander", &landed.commit).unwrap();
    assert!(!ws.exists());

    let other = dir.path().join("other");
    vcs::worktree(
        &repo,
        &other,
        "other",
        &vcs::start_point(&repo, None).unwrap(),
    )
    .unwrap();
    std::fs::write(other.join("c.txt"), "c\n").unwrap();
    let risk = vcs::at_risk(&other, "other", &base, Some("trunk")).unwrap();
    assert_eq!(risk.changed, ["c.txt"]);
    let kept = vcs::kept(&other).unwrap().unwrap();
    vcs::discard_worktree(&other, "other", None, || Ok(())).unwrap();
    assert!(!other.exists());
    let still = jj(
        &repo,
        &["log", "--no-graph", "-r", &kept, "-T", "change_id"],
    );
    assert_eq!(still.trim(), kept);
}

/// Landing never commits a conflict: unmerged paths, or a merge left
/// under way, refuse it, naming the paths, and change nothing.
#[test]
fn a_git_worktree_with_a_conflict_does_not_land() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    std::fs::write(wt.join("a.txt"), "ours\n").unwrap();
    git(&wt, &["commit", "--quiet", "-am", "ours"]);
    on_main(&repo, "a.txt", "theirs\n");
    let merged = Command::new("git")
        .current_dir(&wt)
        .args(["merge", "--quiet", "main"])
        .output()
        .unwrap();
    assert!(!merged.status.success(), "the merge did not conflict");
    let main = rev(&repo, "main");
    let refused = vcs::land(
        &wt,
        OWN,
        &vcs::state(&wt).unwrap(),
        "w",
        Some("main"),
        Landing::Integrate,
    );
    assert!(
        matches!(&refused, Err(vcs::Error::Conflicted(paths)) if paths == &["a.txt"]),
        "{refused:?}"
    );
    // Resolved by hand, but the merge not finished: still refused.
    std::fs::write(wt.join("a.txt"), "both\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    let refused = vcs::land(
        &wt,
        OWN,
        &vcs::state(&wt).unwrap(),
        "w",
        Some("main"),
        Landing::Integrate,
    );
    assert!(
        matches!(&refused, Err(vcs::Error::Unresolved(why)) if why.contains("merge")),
        "{refused:?}"
    );
    assert_eq!(rev(&repo, "main"), main);
}

/// Staged content unlike both the commit and the file would be lost by
/// committing the file: landing refuses, naming it.
#[test]
fn staged_work_unlike_the_files_does_not_land() {
    let dir = tempfile::tempdir().unwrap();
    let (_repo, wt) = git_landing(dir.path());
    std::fs::write(wt.join("a.txt"), "staged\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    std::fs::write(wt.join("a.txt"), "one\n").unwrap();
    let refused = vcs::land(
        &wt,
        OWN,
        &vcs::state(&wt).unwrap(),
        "w",
        Some("main"),
        Landing::Integrate,
    );
    assert!(
        matches!(&refused, Err(vcs::Error::Staged(paths)) if paths == &["a.txt"]),
        "{refused:?}"
    );
}

/// Discarding is of the session's own branch only, as it was shown: a
/// worktree switched off it is refused, and a branch moved since is kept.
#[test]
fn discarding_takes_only_the_branch_as_it_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    let base = rev(&repo, "main");
    std::fs::write(wt.join("b.txt"), "b\n").unwrap();
    git(&wt, &["add", "b.txt"]);
    git(&wt, &["commit", "--quiet", "-m", "b"]);
    let own = rev(&repo, OWN);
    git(&wt, &["switch", "--quiet", "--detach", "main"]);
    assert!(matches!(
        vcs::at_risk(&wt, OWN, &base, Some("main")),
        Err(vcs::Error::Unresolved(_))
    ));
    git(&wt, &["switch", "--quiet", OWN]);
    let risk = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    assert_eq!(
        (risk.unlanded, risk.branch.as_deref()),
        (1, Some(own.as_str()))
    );
    // Moved on since it was shown: kept, nothing removed.
    std::fs::write(wt.join("c.txt"), "c\n").unwrap();
    git(&wt, &["add", "c.txt"]);
    git(&wt, &["commit", "--quiet", "-m", "c"]);
    assert!(matches!(
        vcs::discard_worktree(&wt, OWN, risk.branch.as_deref(), || Ok(())),
        Err(vcs::Error::Changed)
    ));
    assert!(wt.exists());
}

/// The last look happens right before anything goes: a write it finds
/// keeps the worktree whole, its branch too.
#[test]
fn a_write_found_by_the_last_look_keeps_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    let base = rev(&repo, "main");
    let risk = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    let written = wt.join("saved.txt");
    let refused = vcs::discard_worktree(&wt, OWN, risk.branch.as_deref(), || {
        // Saved by an editor while the discard waited its turn.
        std::fs::write(&written, "mine\n").unwrap();
        let now = vcs::at_risk(&wt, OWN, &base, Some("main"))?;
        if now == risk {
            Ok(())
        } else {
            Err(vcs::Error::Changed)
        }
    });
    assert!(matches!(refused, Err(vcs::Error::Changed)), "{refused:?}");
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "mine\n");
    assert_eq!(rev(&repo, OWN), risk.branch.unwrap());
}

/// Staging alone, on a file already changed, changes what discarding
/// shows: the real index is in it.
#[test]
fn staging_alone_changes_what_discarding_shows() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    let base = rev(&repo, "main");
    std::fs::write(wt.join("a.txt"), "one\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    std::fs::write(wt.join("a.txt"), "two\n").unwrap();
    let before = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    // The same file, the same changed set: only what is staged moves.
    std::fs::write(wt.join("a.txt"), "three\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    std::fs::write(wt.join("a.txt"), "two\n").unwrap();
    let after = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    assert_eq!(before.changed, after.changed);
    assert_ne!(before.index, after.index);
}

/// Every file not in version control is in what discarding shows: an
/// ignored file changing inside an ignored directory changes it.
#[test]
fn what_discarding_shows_covers_ignored_files_inside_ignored_directories() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, wt) = git_landing(dir.path());
    let base = rev(&repo, "main");
    std::fs::create_dir(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/out"), "1\n").unwrap();
    let before = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    std::fs::write(wt.join("target/out"), "22\n").unwrap();
    let after = vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap();
    assert_eq!(before.ignored, after.ignored);
    assert_ne!(before.extra, after.extra);
    std::fs::write(wt.join("target/more"), "3\n").unwrap();
    assert_ne!(
        vcs::at_risk(&wt, OWN, &base, Some("main")).unwrap().extra,
        after.extra
    );
}

/// A jj file ignored beside tracked ones is named, and keeps the
/// workspace from being retired.
#[test]
fn a_jj_workspace_names_files_it_ignores_among_tracked_ones() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, ws) = jj_landing(dir.path());
    let base = trunk(&repo);
    std::fs::create_dir(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/lib"), "x\n").unwrap();
    std::fs::write(ws.join(".gitignore"), "*.draft\n").unwrap();
    let landed = land(&ws, "lander", Some("trunk"), Landing::Integrate);
    assert_eq!(landed.integrated, Integration::FastForward);
    std::fs::write(ws.join("src/note.draft"), "mine\n").unwrap();
    let risk = vcs::at_risk(&ws, "lander", &base, Some("trunk")).unwrap();
    assert_eq!(risk.ignored, ["src/note.draft"]);
    assert!(matches!(
        vcs::retire(&ws, "lander", &landed.commit),
        Err(vcs::Error::Changed)
    ));
    assert!(ws.join("src/note.draft").exists());
}

/// A jj change with a conflict does not land.
#[test]
fn a_jj_workspace_with_a_conflict_does_not_land() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, ws) = jj_landing(dir.path());
    std::fs::write(ws.join("a.txt"), "ours\n").unwrap();
    jj(&ws, &["commit", "-m", "ours"]);
    on_trunk(&repo, "a.txt", "theirs\n");
    // Onto the trunk that moved: a.txt conflicts.
    jj(&ws, &["rebase", "-s", "@-", "-d", "trunk"]);
    let old = trunk(&repo);
    let refused = vcs::land(
        &ws,
        "lander",
        &vcs::state(&ws).unwrap(),
        "w",
        Some("trunk"),
        Landing::Integrate,
    );
    assert!(
        matches!(&refused, Err(vcs::Error::Conflicted(paths)) if paths == &["a.txt"]),
        "{refused:?}"
    );
    assert_eq!(trunk(&repo), old);
}
