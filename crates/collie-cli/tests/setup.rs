//! What `collie init` writes and how agents are found.

use std::path::Path;

use collie_cli::setup::{Found, draft, find, found};

/// A program in `dir`: executable, as an installed one is.
fn touch(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(name), "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let file = dir.join(name);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn the_first_configuration_reads_back() {
    let agents = [
        Found {
            name: "claude".to_owned(),
            command: vec!["claude-agent-acp.cmd".to_owned()],
            read_only_mode: Some("plan".to_owned()),
        },
        Found {
            name: "dsh".to_owned(),
            command: vec!["dsh".to_owned(), "acp".to_owned()],
            read_only_mode: None,
        },
    ];
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("collie.toml"),
        draft(&[(7, "me@example.com".to_owned())], &agents),
    )
    .unwrap();
    let config = collie_config::Config::load(tmp.path()).unwrap();
    assert_eq!(config.tailnet.unwrap().users, [7]);
    assert_eq!(config.agents["claude"].command, ["claude-agent-acp.cmd"]);
    assert_eq!(
        config.agents["claude"].read_only_mode.as_deref(),
        Some("plan")
    );
    assert_eq!(config.agents["dsh"].command, ["dsh", "acp"]);

    // No agent found: still a configuration, with an example to follow.
    std::fs::write(
        tmp.path().join("collie.toml"),
        draft(&[(7, String::new())], &[]),
    )
    .unwrap();
    let config = collie_config::Config::load(tmp.path()).unwrap();
    assert!(config.agents.is_empty());
}

#[test]
fn agents_are_found_as_the_worker_starts_them() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    touch(&a, "codex-acp");
    touch(&b, "codex-acp.exe");
    touch(&b, "claude-agent-acp.cmd");
    touch(&b, "dsh.exe");
    let path = std::env::join_paths([&a, &b]).unwrap();

    // Unix: the bare name, first on PATH.
    assert_eq!(find("codex-acp", &path, false), Some(a.join("codex-acp")));
    assert_eq!(find("claude-agent-acp", &path, false), None);
    // Windows: a bare name is its .exe; a shim by its own name.
    assert_eq!(
        find("codex-acp", &path, true),
        Some(b.join("codex-acp.exe"))
    );
    assert_eq!(find("claude-agent-acp", &path, true), None);
    assert_eq!(
        find("claude-agent-acp.cmd", &path, true),
        Some(b.join("claude-agent-acp.cmd"))
    );
    // A path is taken as it is.
    let full = b.join("dsh.exe");
    assert_eq!(find(full.to_str().unwrap(), &path, false), Some(full));

    let names = |windows| {
        found(&path, windows)
            .into_iter()
            .map(|f| f.command.join(" "))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(false), ["codex-acp"]);
    assert_eq!(
        names(true),
        ["claude-agent-acp.cmd", "codex-acp", "dsh acp"]
    );
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_run_is_no_agent() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    touch(&a, "codex-acp");
    touch(&b, "codex-acp");
    std::fs::set_permissions(a.join("codex-acp"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = std::env::join_paths([&a, &b]).unwrap();
    // Passed over, as the OS passes it over: the next on PATH runs.
    assert_eq!(find("codex-acp", &path, false), Some(b.join("codex-acp")));
    let named = a.join("codex-acp");
    assert_eq!(find(named.to_str().unwrap(), &path, false), None);
}
