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
use cockpitd::push::Pusher;
use core_schema::hex::hex;
use ipc_local::LocalIpc;
use store_sqlite::StoreRoot;

const SCAN_EVERY: Duration = Duration::from_secs(2);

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
    // The acp-worker installed beside this program.
    let worker = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name(format!("acp-worker{}", std::env::consts::EXE_SUFFIX)),
        Err(e) => return fail(&format!("cannot find cockpitd itself: {e}")),
    };
    let settings = Settings {
        root: PathBuf::from(root),
        scan_every: SCAN_EVERY,
        worker,
    };
    runtime.block_on(async move {
        let (reports, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let pusher = match cockpitd::config::Config::load(&settings.root) {
            Ok(config) => Pusher::new(config.push.as_ref().and_then(cockpitd::config::Push::addr)),
            Err(e) => return fail(&e.to_string()),
        };
        let daemon = match daemon::open(LocalIpc, pusher.clone(), settings, reports.clone()).await {
            Ok(daemon) => daemon,
            Err(e) => return fail(&e),
        };
        let mut stdout = std::io::stdout();
        let host = format!("host {}", hex(&daemon.host().0));
        let network = daemon.config().network.clone();
        let label = daemon.config().label.clone();
        let peers = daemon.peers();
        let root = StoreRoot::new(daemon.root().to_owned());
        tokio::spawn(daemon.run());
        let warnings = reports.clone();
        tokio::spawn(async move {
            if let Err(e) =
                cockpitd::network::run(root, network, label, peers, pusher, reports).await
            {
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
