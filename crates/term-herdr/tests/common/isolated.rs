//! A private hc core for one test: its own session and folders, stopped
//! when the test ends, pass or fail. Also used by testkit's end-to-end
//! tests (`#[path]`), so it depends only on term-herdr, tempfile and std.
//!
//! `COCKPIT_HC` names the hc to test against; otherwise `hc` on `PATH`.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use term_herdr::HcCommand;

pub(crate) struct Isolated {
    pub(crate) command: HcCommand,
    root: tempfile::TempDir,
}

impl Isolated {
    pub(crate) fn start(name: &str) -> Self {
        let program =
            std::env::var_os("COCKPIT_HC").map_or_else(|| PathBuf::from("hc"), PathBuf::from);
        let root = tempfile::Builder::new()
            .prefix("hc")
            .tempdir()
            .expect("temp dir");
        for dir in ["run", "state", "config"] {
            std::fs::create_dir(root.path().join(dir)).expect("core folder");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                root.path().join("run"),
                std::fs::Permissions::from_mode(0o700),
            )
            .expect("private runtime folder");
        }
        // Pipe names are machine-wide on Windows: the session tells
        // concurrent test processes apart.
        let session = format!("c{}{name}", std::process::id());
        let mut command = HcCommand::isolated(program, &session, root.path());
        // No pause before typing into a quiet program.
        command.env.push(("HC_SETTLE_MS".to_owned(), "0".into()));
        #[cfg(unix)]
        command.env.push(("SHELL".to_owned(), "/bin/sh".into()));
        let probe = Command::new(&command.program).arg("--version").output();
        assert!(
            probe.is_ok_and(|o| o.status.success()),
            "no hc at {}: install herdr-core 0.1.23 or set COCKPIT_HC",
            command.program.display()
        );
        Self { command, root }
    }

    pub(crate) fn root(&self) -> &std::path::Path {
        self.root.path()
    }
}

impl Drop for Isolated {
    fn drop(&mut self) {
        let mut stop = Command::new(&self.command.program);
        stop.args(["server", "stop"])
            .env(
                "HC_SESSION",
                self.command.session.as_deref().expect("a session"),
            )
            .envs(self.command.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = stop.spawn() else { return };
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
    }
}
