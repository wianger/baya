//! Worktrees, snapshots and diffs on real git and jj repositories. The jj
//! tests need `jj` 0.47.1 on `PATH`.

use std::path::Path;
use std::process::Command;

use core_schema::collab::{ChangeKind, Entry};
use vcs::Kind;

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

/// A repository with one commit, `a.txt` = "one\n".
fn git_repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    repo
}

/// Everything a snapshot must leave alone in the parent.
fn git_state(repo: &Path) -> (String, String, String, Vec<u8>) {
    (
        git(repo, &["status", "--porcelain=v2", "--untracked-files=all"]),
        git(repo, &["for-each-ref"]),
        git(repo, &["stash", "list"]),
        std::fs::read(repo.join(".git").join("index")).unwrap(),
    )
}

#[test]
fn a_git_worktree_starts_from_its_base() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let first = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(&repo, &["commit", "--quiet", "-am", "two"]);

    let path = dir.path().join("wt");
    let made = vcs::worktree(
        &repo,
        &path,
        "collie/one",
        &vcs::start_point(&repo, Some(&first)).unwrap(),
    )
    .unwrap();
    assert_eq!((made.kind, made.base.as_str()), (Kind::Git, first.as_str()));
    // From a commit: no branch to land on.
    assert_eq!(made.branch, None);
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(matches!(
        vcs::worktree(
            &repo,
            &path,
            "collie/two",
            &vcs::start_point(&repo, None).unwrap()
        ),
        Err(vcs::Error::Exists(_))
    ));
    // A base that does not resolve here fails at once: nothing is fetched.
    assert!(matches!(
        vcs::start_point(&repo, Some("no-such-rev")),
        Err(vcs::Error::Unresolved(_))
    ));

    // From the branch checked out, or one named: that branch.
    let from_head = vcs::worktree(
        &repo,
        &dir.path().join("wt3"),
        "collie/four",
        &vcs::start_point(&repo, None).unwrap(),
    )
    .unwrap();
    assert_eq!(from_head.branch.as_deref(), Some("main"));
    let named = vcs::worktree(
        &repo,
        &dir.path().join("wt4"),
        "collie/five",
        &vcs::start_point(&repo, Some("main")).unwrap(),
    )
    .unwrap();
    assert_eq!(named.branch.as_deref(), Some("main"));
    assert_eq!(vcs::head(&repo).unwrap(), named.base);
}

#[test]
fn a_git_snapshot_holds_the_parents_work_in_progress_and_leaves_it_alone() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let head = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    // Staged, unstaged, untracked and ignored work in the parent.
    std::fs::write(repo.join("a.txt"), "one\nstaged\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    std::fs::write(repo.join("a.txt"), "one\nstaged\nunstaged\n").unwrap();
    std::fs::create_dir(repo.join("new")).unwrap();
    std::fs::write(repo.join("new/b.txt"), "untracked\n").unwrap();
    std::fs::write(repo.join("ignored.txt"), "ignored\n").unwrap();
    let before = git_state(&repo);

    let path = dir.path().join("snap");
    let made = vcs::snapshot(&repo, &path, "snap").unwrap();
    assert_eq!(made.kind, Kind::Git);
    assert_eq!(git_state(&repo), before, "the parent was touched");

    // The child sees all of it, detached, on top of the parent's HEAD.
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "one\nstaged\nunstaged\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("new/b.txt")).unwrap(),
        "untracked\n"
    );
    assert!(!path.join("ignored.txt").exists());
    assert_eq!(git(&path, &["rev-parse", "HEAD"]).trim(), made.base);
    assert_eq!(git(&path, &["rev-parse", "HEAD~1"]).trim(), head);
    let wip = git(&path, &["diff", "--name-status", "HEAD~1"]);
    assert_eq!(wip, "M\ta.txt\nA\tnew/b.txt\n");
    assert_eq!(git(&path, &["status", "--porcelain"]), "");

    // What the child changes stays in the child.
    std::fs::write(path.join("a.txt"), "child\n").unwrap();
    std::fs::write(path.join("c.txt"), "child\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "one\nstaged\nunstaged\n"
    );
    assert!(!repo.join("c.txt").exists());
    assert_eq!(git_state(&repo), before);

    vcs::remove(&path).unwrap();
    assert!(!path.exists());
    assert_eq!(git_state(&repo), before);
}

#[test]
fn a_git_diff_covers_everything_since_the_base_without_touching_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(repo.join("committed.txt"), "c\n").unwrap();
    git(&repo, &["add", "committed.txt"]);
    git(&repo, &["commit", "--quiet", "-m", "c"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "u\n").unwrap();
    std::fs::write(repo.join("ignored.txt"), "i\n").unwrap();
    let index = std::fs::read(repo.join(".git/index")).unwrap();

    let diff = vcs::diff(&repo, &base, usize::MAX).unwrap();
    let files: Vec<_> = diff
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.kind, f.lines))
        .collect();
    assert_eq!(
        files,
        vec![
            ("a.txt", ChangeKind::Modified, Some((1, 0))),
            ("committed.txt", ChangeKind::Added, Some((1, 0))),
            ("untracked.txt", ChangeKind::Added, Some((1, 0))),
        ]
    );
    assert!(diff.patch.contains("+two"));
    assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
}

/// Past its budget the patch leaves out a file whole, keeps the ones after
/// it that fit, and lists every file.
#[test]
fn a_diff_over_its_budget_leaves_out_whole_files_and_names_them() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(repo.join("a.txt"), "small\n").unwrap();
    std::fs::write(repo.join("b.txt"), "line\n".repeat(400)).unwrap();
    std::fs::write(repo.join("c.txt"), "small too\n").unwrap();

    let whole = vcs::diff(&repo, &base, usize::MAX).unwrap();
    assert_eq!(whole.left_out, Vec::<String>::new());
    let cut = vcs::diff(&repo, &base, 1024).unwrap();
    assert_eq!(cut.files, whole.files);
    assert_eq!(cut.left_out, ["b.txt"]);
    assert!(cut.patch.len() <= 1024, "{}", cut.patch.len());
    assert!(cut.patch.contains("+small\n") && cut.patch.contains("+small too\n"));
    assert!(!cut.patch.contains("b.txt"));
}

/// Makes `file` executable, where file modes are kept: not on Windows.
fn executable(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut mode = std::fs::metadata(file).unwrap().permissions();
        mode.set_mode(0o755);
        std::fs::set_permissions(file, mode).unwrap();
    }
    let _ = file;
}

#[test]
fn a_git_state_lists_its_changes_and_gives_each_files_patch() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let long = (0..200).fold(String::new(), |mut long, i| {
        use std::fmt::Write as _;
        let _ = writeln!(long, "line {i}");
        long
    });
    std::fs::write(repo.join("long.txt"), &long).unwrap();
    git(&repo, &["add", "long.txt"]);
    git(&repo, &["commit", "--quiet", "-m", "long"]);
    let base_long = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    // Renamed with an edit, a binary file, a mode change, a spaced name.
    git(&repo, &["mv", "long.txt", "moved.txt"]);
    std::fs::write(repo.join("moved.txt"), format!("{long}one more\n")).unwrap();
    std::fs::write(repo.join("b.bin"), [0_u8, 1, 2, 0, 255]).unwrap();
    std::fs::write(repo.join("a [x].txt"), "spaced\n").unwrap();
    // A mode change, where file modes are kept.
    executable(&repo.join("a.txt"));
    let index = std::fs::read(repo.join(".git/index")).unwrap();

    let at = vcs::state(&repo).unwrap();
    assert!(vcs::is_id(&at));
    let files = vcs::changes(&repo, &base_long, &at).unwrap();
    let summary: Vec<_> = files
        .iter()
        .map(|f| {
            (
                f.path.as_str(),
                f.from.as_deref(),
                f.kind,
                f.entry,
                f.was,
                f.lines,
            )
        })
        .collect();
    let mut expected = vec![
        (
            "a [x].txt",
            None,
            ChangeKind::Added,
            Entry::File,
            None,
            Some((1, 0)),
        ),
        (
            "a.txt",
            None,
            ChangeKind::Modified,
            Entry::Executable,
            Some(Entry::File),
            Some((0, 0)),
        ),
        ("b.bin", None, ChangeKind::Added, Entry::File, None, None),
        (
            "moved.txt",
            Some("long.txt"),
            ChangeKind::Renamed,
            Entry::File,
            None,
            Some((1, 0)),
        ),
    ];
    if cfg!(not(unix)) {
        expected.remove(1);
    }
    assert_eq!(summary, expected);

    // One file's patch, a rename with where it came from; the pattern-like
    // name is taken as it is.
    let moved = vcs::patch(
        &repo,
        (&base_long, &at),
        ("moved.txt", Some("long.txt")),
        1 << 20,
    )
    .unwrap();
    let text = String::from_utf8(moved.text).unwrap();
    assert!(!moved.cut);
    assert!(
        text.contains("rename from long.txt") && text.contains("+one more"),
        "{text}"
    );
    let spaced = vcs::patch(&repo, (&base_long, &at), ("a [x].txt", None), 1 << 20).unwrap();
    let spaced = String::from_utf8(spaced.text).unwrap();
    assert!(
        spaced.contains("+spaced") && !spaced.contains("moved.txt"),
        "{spaced}"
    );
    // Cut at the limit, on a line's end.
    let whole = vcs::patch(&repo, (&base, &at), ("moved.txt", None), 1 << 20).unwrap();
    assert!(!whole.cut && whole.text.len() > 600);
    let cut = vcs::patch(&repo, (&base, &at), ("moved.txt", None), 600).unwrap();
    assert!(cut.cut && cut.text.len() <= 600 && cut.text.ends_with(b"\n"));
    assert!(whole.text.starts_with(&cut.text));

    // Later work makes a new state; the old one still reads as it was.
    std::fs::write(repo.join("b.bin"), "now text\n").unwrap();
    let later = vcs::state(&repo).unwrap();
    assert_ne!(later, at);
    assert_eq!(vcs::changes(&repo, &base_long, &at).unwrap(), files);
    assert!(vcs::changes(&repo, &base_long, "--output=x").is_err());
    assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
}

fn jj_repo(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("jjrepo");
    std::fs::create_dir(&repo).unwrap();
    jj(&repo, &["git", "init", "--quiet"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    jj(&repo, &["commit", "--quiet", "-m", "one"]);
    repo
}

#[test]
fn jj_workspaces_snapshots_and_diffs() {
    let dir = tempfile::tempdir().unwrap();
    let repo = jj_repo(dir.path());
    let committed = jj(&repo, &["log", "--no-graph", "-r", "@-", "-T", "commit_id"]);

    let ws = dir.path().join("ws");
    let made = vcs::worktree(&repo, &ws, "child", &vcs::start_point(&repo, None).unwrap()).unwrap();
    assert_eq!(
        (made.kind, made.base.as_str()),
        (Kind::Jj, committed.as_str())
    );
    // No bookmark on the working-copy parent: none to land on.
    assert_eq!(made.branch, None);
    assert_eq!(vcs::head(&repo).unwrap(), committed);
    jj(&repo, &["bookmark", "create", "trunk", "-r", "@-"]);
    let on_trunk = vcs::worktree(
        &repo,
        &dir.path().join("ws2"),
        "child2",
        &vcs::start_point(&repo, None).unwrap(),
    )
    .unwrap();
    assert_eq!(on_trunk.branch.as_deref(), Some("trunk"));
    let named = vcs::worktree(
        &repo,
        &dir.path().join("ws3"),
        "child3",
        &vcs::start_point(&repo, Some("trunk")).unwrap(),
    )
    .unwrap();
    assert_eq!(named.branch.as_deref(), Some("trunk"));
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "one\n");
    std::fs::write(ws.join("b.txt"), "b\n").unwrap();
    let diff = vcs::diff(&ws, &made.base, usize::MAX).unwrap();
    let files: Vec<_> = diff
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.kind))
        .collect();
    assert_eq!(files, vec![("b.txt", ChangeKind::Added)]);
    let at = vcs::state(&ws).unwrap();
    assert_eq!(vcs::changes(&ws, &made.base, &at).unwrap(), diff.files);
    let one = vcs::patch(&ws, (&made.base, &at), ("b.txt", None), 1 << 20).unwrap();
    assert!(String::from_utf8(one.text).unwrap().contains("+b"));

    // Work in progress in the parent, then a snapshot of it.
    std::fs::write(repo.join("a.txt"), "one\nwip\n").unwrap();
    let snap = dir.path().join("snap");
    let made = vcs::snapshot(&repo, &snap, "snap").unwrap();
    assert_eq!(
        std::fs::read_to_string(snap.join("a.txt")).unwrap(),
        "one\nwip\n"
    );
    // Not a descendant of the parent's working copy: later work in the
    // parent does not reach the snapshot.
    let under_parent = jj(
        &repo,
        &[
            "log",
            "--no-graph",
            "-r",
            &format!("{} & descendants(@)", made.base),
            "-T",
            "commit_id",
        ],
    );
    assert_eq!(under_parent, "");
    std::fs::write(repo.join("a.txt"), "one\nwip\nlater\n").unwrap();
    jj(&repo, &["status"]);
    jj(&snap, &["status"]);
    assert_eq!(
        std::fs::read_to_string(snap.join("a.txt")).unwrap(),
        "one\nwip\n"
    );
    vcs::remove(&snap).unwrap();
    assert!(!snap.exists());
}

/// A file is read as it is in a state of the workspace; a path not in it
/// fails as it is read, a state not kept fails at once.
#[test]
fn a_file_is_read_as_it_was_in_a_state() {
    use std::io::Read as _;
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
    let at = vcs::state(&repo).unwrap();
    let read = |at: &str, path: &str| {
        let mut text = String::new();
        vcs::file_at(&repo, at, path)
            .map_err(|e| e.to_string())?
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(text)
    };
    assert_eq!(read(&at, "a.txt").unwrap(), "changed\n");
    assert_ne!(read(&base, "a.txt").unwrap(), "changed\n");
    assert!(read(&at, "gone.txt").is_err());
    let unkept = "0".repeat(40);
    assert!(
        read(&unkept, "a.txt")
            .unwrap_err()
            .contains("no longer kept")
    );
    // Dropped half read: nothing is left running.
    let mut half = vcs::file_at(&repo, &at, "a.txt").unwrap();
    let mut one = [0; 1];
    half.read_exact(&mut one).unwrap();
    drop(half);
}

#[test]
fn a_jj_file_is_read_as_it_was_in_a_commit() {
    use std::io::Read as _;
    let dir = tempfile::tempdir().unwrap();
    let repo = jj_repo(dir.path());
    let committed = jj(&repo, &["log", "--no-graph", "-r", "@-", "-T", "commit_id"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    let mut text = String::new();
    vcs::file_at(&repo, &committed, "a.txt")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "one\n");
}

/// A workspace below the repository's root (a session started in a
/// subdirectory) lists paths from the root, and each one's patch is read
/// by that same path; a type change is one entry, whatever the
/// repository's diff settings say.
#[test]
fn a_subdirectory_reads_its_patches_by_the_paths_it_lists() {
    let dir = tempfile::tempdir().unwrap();
    let repo = git_repo(dir.path());
    git(&repo, &["config", "diff.noprefix", "true"]);
    git(&repo, &["config", "diff.relative", "true"]);
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib"), "one\n").unwrap();
    std::fs::write(repo.join("src/old"), "x\n").unwrap();
    git(&repo, &["add", "src"]);
    git(&repo, &["commit", "--quiet", "-m", "src"]);
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    std::fs::write(repo.join("src/lib"), "two\n").unwrap();
    #[cfg(unix)]
    {
        std::fs::remove_file(repo.join("src/old")).unwrap();
        std::os::unix::fs::symlink("lib", repo.join("src/old")).unwrap();
    }
    let sub = repo.join("src");
    let at = vcs::state(&sub).unwrap();
    let files = vcs::changes(&sub, &base, &at).unwrap();
    let lib = files
        .iter()
        .find(|f| f.path == "src/lib")
        .expect("src/lib listed");
    assert_eq!(lib.lines, Some((1, 1)));
    let patch = vcs::patch(&sub, (&base, &at), ("src/lib", None), 1 << 20).unwrap();
    let text = String::from_utf8(patch.text).unwrap();
    assert!(text.contains("+two"), "{text}");
    #[cfg(unix)]
    {
        let old: Vec<_> = files.iter().filter(|f| f.path == "src/old").collect();
        assert_eq!(old.len(), 1, "{files:?}");
        assert_eq!(old[0].entry, Entry::Symlink);
    }
}
