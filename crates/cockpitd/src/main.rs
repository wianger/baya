//! `cockpitd --root <data dir>`: the host daemon. So far (P6) it finds the
//! host's workers, reconnects to them after any restart of its own,
//! arbitrates their coordination and carries out the session primitives.
//! It prints what it sees, one line each: `host <id>` first, then
//! `live <session>`, `dead <session>`, `lost <session> <why>`,
//! `unresponsive <session> <resources held, comma-separated>`,
//! `warning <text>`, and `online <addresses, space-separated>` once it is
//! on the Tailnet. The first start waits for tailscaled, which names the
//! host; later ones start at once and join the Tailnet beside. On Windows
//! it also serves the remote desktop, once `cockpit screen setup` has run.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use cockpitd::daemon::{self, Report, Settings};
use cockpitd::front::Front;
use core_schema::hex::hex;
use ipc_local::LocalIpc;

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
        Report::Online(addrs) => {
            let mut text = "online".to_owned();
            for addr in addrs {
                text.push(' ');
                text.push_str(&addr.to_string());
            }
            text
        }
    }
}

/// The remote desktop: Sunshine and the Virtual Display Driver, on Windows
/// alone; elsewhere a client asking for it is told so.
#[cfg(windows)]
fn with_remote_desktop(daemon: daemon::Daemon<LocalIpc>) -> daemon::Daemon<LocalIpc> {
    let files = screen_sunshine::Files::new(daemon.root());
    daemon.with_screen(cockpitd::screen::Screens::spawn(
        screen_sunshine::SunshineScreen::new(
            files,
            screen_sunshine::SUNSHINE_PORT,
            screen_vdd::Vdd::new(),
        ),
    ))
}

#[cfg(not(windows))]
const fn with_remote_desktop(daemon: daemon::Daemon<LocalIpc>) -> daemon::Daemon<LocalIpc> {
    daemon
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
    let root = PathBuf::from(root);
    runtime.block_on(async move {
        let config = match cockpitd::config::Config::load(&root) {
            Ok(config) => config,
            Err(e) => return fail(&e.to_string()),
        };
        let store = store_sqlite::StoreRoot::new(&root);
        let (host, tailnet) = match store.host() {
            Ok(Some(host)) => (host, None),
            Ok(None) => match cockpitd::network::join(config.tailnet.clone()).await {
                Ok(tailnet) => {
                    let host = tailnet.me().id;
                    if let Err(e) = store.keep_host(host) {
                        return fail(&e.to_string());
                    }
                    (host, Some(tailnet))
                }
                Err(e) => return fail(&e),
            },
            Err(e) => return fail(&e.to_string()),
        };
        let settings = Settings {
            host,
            root,
            scan_every: SCAN_EVERY,
            worker,
        };
        let (reports, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let daemon = match daemon::open(LocalIpc, settings, reports.clone()).await {
            Ok(daemon) => daemon,
            Err(e) => return fail(&e),
        };
        let daemon = with_remote_desktop(daemon);
        let mut stdout = std::io::stdout();
        let host_line = format!("host {host}");
        let runtime = term_herdr::HerdrRuntime::new(term_herdr::HcCommand {
            program: daemon.config().terminal.hc.clone(),
            ..term_herdr::HcCommand::default()
        });
        let engines: cockpitd::front::terms::Engines =
            Arc::new(|term, cols, rows| Box::new(term_vt::GhosttyEngine::new(term, cols, rows)));
        let front = Front::new(
            LocalIpc,
            store_sqlite::StoreRoot::new(daemon.root()),
            runtime,
            engines,
        );
        let peers = daemon.peers().with_front(front.serve());
        tokio::spawn(daemon.run());
        let warnings = reports.clone();
        tokio::spawn(async move {
            let joined = match tailnet {
                Some(tailnet) => Ok(tailnet),
                None => cockpitd::network::join(config.tailnet).await,
            };
            let ran = match joined {
                Ok(tailnet) => cockpitd::network::run(tailnet, host, peers, reports).await,
                Err(e) => Err(e),
            };
            if let Err(e) = ran {
                let _ = warnings.send(Report::Warning(format!("off the network: {e}")));
            }
        });
        let mut print = |text: &str| writeln!(stdout, "{text}").and_then(|()| stdout.flush());
        if print(&host_line).is_err() {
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
