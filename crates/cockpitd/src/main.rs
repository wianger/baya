//! `cockpitd --root <data dir>`: the host daemon. So far (P5) it finds the
//! host's workers, reconnects to them after any restart of its own, and
//! arbitrates their coordination. It prints what it sees, one line each:
//! `live <session>`, `dead <session>`, `lost <session> <why>`.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cockpitd::workers::{self, Report};
use core_schema::hex::hex;
use ipc_local::LocalIpc;

const SCAN_EVERY: Duration = Duration::from_secs(2);

#[expect(clippy::print_stderr, reason = "the daemon's log is its stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpitd: {message}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, root] = args.as_slice() else {
        return fail("usage: cockpitd --root <data dir>");
    };
    if flag != "--root" {
        return fail("usage: cockpitd --root <data dir>");
    }
    let dir = PathBuf::from(root).join("run").join("workers");
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&format!("cannot start the async runtime: {e}")),
    };
    runtime.block_on(async move {
        let (reports, mut seen) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(workers::supervise(LocalIpc, dir, reports, SCAN_EVERY));
        let mut stdout = std::io::stdout();
        while let Some(report) = seen.recv().await {
            let line = match report {
                Report::Live(session) => format!("live {}", hex(&session.0)),
                Report::Dead(session) => format!("dead {}", hex(&session.0)),
                Report::Lost { session, why } => format!("lost {} {why}", hex(&session.0)),
            };
            if writeln!(stdout, "{line}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    });
    ExitCode::SUCCESS
}
