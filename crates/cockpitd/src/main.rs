//! `cockpitd --root <data dir>`: the host daemon. So far (P6) it finds the
//! host's workers, reconnects to them after any restart of its own,
//! arbitrates their coordination and carries out the session primitives.
//! It prints what it sees, one line each: `host <id>` first, then
//! `live <session>`, `dead <session>`, `lost <session> <why>`,
//! `unresponsive <session> <resources held, comma-separated>`,
//! `warning <text>`, `enroll <ticket>` while it waits to be enrolled, and
//! `online <relay URLs and direct addresses, space-separated>` once its
//! node is up.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use cockpitd::daemon::{self, Report, Settings};
use core_ports::{PortError, PortResult, PushOutcome, PushSink, SealedPush};
use core_schema::hex::hex;
use ipc_local::LocalIpc;
use store_sqlite::StoreRoot;

const SCAN_EVERY: Duration = Duration::from_secs(2);

/// Pushes go nowhere until a push relay is configured: each is refused,
/// and the daemon logs it.
#[derive(Clone, Copy, Debug)]
struct NoRelay;

impl PushSink for NoRelay {
    fn send(&self, _push: SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send {
        std::future::ready(Err(PortError::Refused(
            "no push relay is configured".to_owned(),
        )))
    }
}

#[expect(clippy::print_stderr, reason = "the daemon's log is its stderr")]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpitd: {message}");
    ExitCode::FAILURE
}

fn line(report: Report) -> String {
    match report {
        Report::Live(session) => format!("live {}", hex(&session.0)),
        Report::Dead(session) => format!("dead {}", hex(&session.0)),
        Report::Lost { session, why } => format!("lost {} {why}", hex(&session.0)),
        Report::Unresponsive { session, holding } => {
            format!("unresponsive {} {}", hex(&session.0), holding.join(","))
        }
        Report::Warning(text) => format!("warning {text}"),
        Report::Enroll(ticket) => format!("enroll {ticket}"),
        Report::Online { relays, direct } => {
            let mut text = "online".to_owned();
            for addr in relays
                .into_iter()
                .chain(direct.iter().map(ToString::to_string))
            {
                text.push(' ');
                text.push_str(&addr);
            }
            text
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, root] = args.as_slice() else {
        return fail("usage: cockpitd --root <data dir>");
    };
    if flag != "--root" {
        return fail("usage: cockpitd --root <data dir>");
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&format!("cannot start the async runtime: {e}")),
    };
    let settings = Settings {
        root: PathBuf::from(root),
        scan_every: SCAN_EVERY,
    };
    runtime.block_on(async move {
        let (reports, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let daemon = match daemon::open(LocalIpc, NoRelay, settings, reports.clone()).await {
            Ok(daemon) => daemon,
            Err(e) => return fail(&e),
        };
        let mut stdout = std::io::stdout();
        let host = format!("host {}", hex(&daemon.host().0));
        let network = daemon.network().clone();
        let peers = daemon.peers();
        let root = StoreRoot::new(daemon.root().to_owned());
        tokio::spawn(daemon.run());
        let warnings = reports.clone();
        tokio::spawn(async move {
            if let Err(e) = cockpitd::network::run(root, network, peers, reports).await {
                let _ = warnings.send(Report::Warning(format!("off the network: {e}")));
            }
        });
        let mut print = |text: &str| writeln!(stdout, "{text}").and_then(|()| stdout.flush());
        if print(&host).is_err() {
            return ExitCode::SUCCESS;
        }
        while let Some(report) = seen.recv().await {
            if print(&line(report)).is_err() {
                break;
            }
        }
        ExitCode::SUCCESS
    })
}
