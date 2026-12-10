//! `cockpitd --root <data dir> [--log <file>]`: the host daemon. So far (P6) it finds the
//! host's workers, reconnects to them after any restart of its own,
//! arbitrates their coordination and carries out the session primitives.
//! It prints what it sees, one line each: `host <id>` first, then
//! `live <session>`, `dead <session>`, `lost <session> <why>`,
//! `unresponsive <session> <resources held, comma-separated>`,
//! `warning <text>`, and `online <addresses, space-separated>` once it is
//! on the Tailnet. The first start waits for tailscaled, which names the
//! host; later ones start at once and join the Tailnet beside. On Windows
//! it also serves the remote desktop, once `cockpit screen setup` has run.
//!
//! With `--log` the lines, and why it stopped, are appended to the file
//! instead (the Windows service has no console to print to); a log over
//! 8 MiB is moved to `<file>.old` when cockpitd starts. `cockpitd
//! --version` prints the version.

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
const USAGE: &str = "usage: cockpitd --root <data dir> [--log <file>]";
/// A log this large is set aside when cockpitd starts.
const LOG_KEEP: u64 = 8 << 20;

/// Where cockpitd's lines go.
enum Log {
    Stdout(std::io::Stdout),
    File(std::fs::File),
}

impl Log {
    fn open(file: Option<&std::path::Path>) -> std::io::Result<Self> {
        let Some(file) = file else {
            return Ok(Self::Stdout(std::io::stdout()));
        };
        if std::fs::metadata(file).is_ok_and(|m| m.len() > LOG_KEEP) {
            let mut old = file.as_os_str().to_owned();
            old.push(".old");
            std::fs::rename(file, old)?;
        }
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .map(Self::File)
    }

    /// Writes one line; an error means no one can hear cockpitd any more.
    fn line(&mut self, text: &str) -> std::io::Result<()> {
        match self {
            Self::Stdout(out) => writeln!(out, "{text}").and_then(|()| out.flush()),
            Self::File(file) => writeln!(file, "{} {text}", stamp()),
        }
    }
}

/// The time now in UTC, `2026-12-10T08:30:00Z`, for the log file: lines
/// there have no journal or terminal to date them.
fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc(secs)
}

/// Seconds since the epoch as a UTC date and time (Howard Hinnant's
/// days-to-civil algorithm).
fn utc(secs: u64) -> String {
    let days = secs / 86_400;
    let (hour, minute, second) = (secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    // Days from 0000-03-01, in 400-year eras of 146 097 days.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[expect(
    clippy::print_stderr,
    reason = "said before there is a log to say it in"
)]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpitd: {message}");
    ExitCode::FAILURE
}

/// Says why cockpitd stops, where its lines go.
fn stop(log: &mut Log, message: &str) -> ExitCode {
    match log {
        Log::Stdout(_) => fail(message),
        Log::File(_) => {
            let _ = log.line(&format!("stopped: {message}"));
            ExitCode::FAILURE
        }
    }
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

/// The data directory and the log file; `Err` once cockpitd has nothing
/// more to do (it printed its version, or the usage).
fn arguments() -> Result<(PathBuf, Option<PathBuf>), ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version"] => {
            let mut out = std::io::stdout();
            let _ = writeln!(out, "cockpitd {}", env!("CARGO_PKG_VERSION"));
            Err(ExitCode::SUCCESS)
        }
        ["--root", root] => Ok((PathBuf::from(root), None)),
        ["--root", root, "--log", log] => Ok((PathBuf::from(root), Some(PathBuf::from(log)))),
        _ => Err(fail(USAGE)),
    }
}

fn main() -> ExitCode {
    let (root, log) = match arguments() {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let mut log = match Log::open(log.as_deref()) {
        Ok(log) => log,
        Err(e) => return fail(&format!("cannot open the log: {e}")),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return stop(&mut log, &format!("cannot start the async runtime: {e}")),
    };
    // The acp-worker installed beside this program.
    let worker = match std::env::current_exe() {
        Ok(exe) => exe.with_file_name(format!("acp-worker{}", std::env::consts::EXE_SUFFIX)),
        Err(e) => return stop(&mut log, &format!("cannot find cockpitd itself: {e}")),
    };
    runtime.block_on(async move {
        let config = match cockpitd::config::Config::load(&root) {
            Ok(config) => config,
            Err(e) => return stop(&mut log, &e.to_string()),
        };
        let store = store_sqlite::StoreRoot::new(&root);
        let (host, tailnet) = match store.host() {
            Ok(Some(host)) => (host, None),
            Ok(None) => match cockpitd::network::join(config.tailnet.clone()).await {
                Ok(tailnet) => {
                    let host = tailnet.me().id;
                    if let Err(e) = store.keep_host(host) {
                        return stop(&mut log, &e.to_string());
                    }
                    (host, Some(tailnet))
                }
                Err(e) => return stop(&mut log, &e),
            },
            Err(e) => return stop(&mut log, &e.to_string()),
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
            Err(e) => return stop(&mut log, &e),
        };
        let daemon = with_remote_desktop(daemon);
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
        if log.line(&host_line).is_err() {
            return ExitCode::SUCCESS;
        }
        while let Some(report) = seen.recv().await {
            if log.line(&line(report)).is_err() {
                break;
            }
        }
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(super::utc(1_796_901_239), "2026-12-10T11:13:59Z");
        assert_eq!(super::utc(4_107_542_399), "2100-02-28T23:59:59Z");
    }
}
