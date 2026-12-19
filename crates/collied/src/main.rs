//! `collied --root <data dir> [--log <file>]`: the host daemon. It finds
//! the host's workers, reconnects to them after any restart of its own,
//! arbitrates their coordination and carries out the session primitives.
//! It prints what it sees, one line each: `host <id>` first, then
//! `live <session>`, `dead <session>`, `lost <session> <why>`,
//! `unresponsive <session> <resources held, comma-separated>`,
//! `warning <text>`, and `online <addresses, space-separated>` once it is
//! on the Tailnet. The first start waits for tailscaled, which names the
//! host; later ones start at once and join the Tailnet beside. On Windows
//! it also serves the remote desktop, once `collie screen setup` has run.
//!
//! With `--log` the lines, why it stopped, and `note <text>` for anything
//! else it could not do (on stderr otherwise) are appended to the file
//! instead (the Windows service has no console to print to); a log over
//! 8 MiB is moved to `<file>.old` when collied starts. `collied
//! --version` prints the version.
//!
//! When it stops before it can run, it leaves why in `run/stopped.json`
//! for whoever started it; stores another build wrote stop it with
//! [`status::STALE_EXIT`] before any is opened.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use collie_config::status::{self, Network, Status, Stopped, Why};
use collied::daemon::{self, Report, Settings};
use collied::front::Front;
use core_schema::hex::hex;
use ipc_local::LocalIpc;

const SCAN_EVERY: Duration = Duration::from_secs(2);
/// The first line of [`HELP`], and where the rest is.
fn usage() -> String {
    format!(
        "{}; --help says more",
        HELP.lines().next().unwrap_or_default()
    )
}

const HELP: &str = "usage: collied [--root <data dir>] [--log <file>]

Runs this host: its agents' sessions, and its links to the phone and the
other hosts. Usually started by `collie service install`.

  --root <dir>   the data directory (~/.collie; %LOCALAPPDATA%\\Collie on
                 Windows)
  --log <file>   write to <file> instead of the standard output
  --version      print the version
  -h, --help     print this";
/// A log this large is set aside when collied starts.
const LOG_KEEP: u64 = 8 << 20;

/// Where collied's lines go.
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

    /// Writes one line; an error means no one can hear collied any more.
    fn line(&mut self, text: &str) -> std::io::Result<()> {
        match self {
            Self::Stdout(out) => writeln!(out, "{text}").and_then(|()| out.flush()),
            Self::File(file) => append(file, text),
        }
    }

    /// Sends the daemon's notes to the file, beside these lines.
    fn take_notes(&self) -> std::io::Result<()> {
        if let Self::File(file) = self {
            let file = std::sync::Mutex::new(file.try_clone()?);
            daemon::log_to(move |message| {
                if let Ok(mut file) = file.lock() {
                    let _ = append(&mut file, &format!("note {message}"));
                }
            });
        }
        Ok(())
    }
}

/// Appends a dated line in one write: the file is opened to append, so a
/// line the daemon notes never lands inside another.
fn append(file: &mut std::fs::File, text: &str) -> std::io::Result<()> {
    file.write_all(format!("{} {text}\n", stamp()).as_bytes())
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
    eprintln!("collied: {message}");
    ExitCode::FAILURE
}

/// Says why collied stops, where its lines go.
fn stop(log: &mut Log, message: &str) -> ExitCode {
    match log {
        Log::Stdout(_) => fail(message),
        Log::File(_) => {
            let _ = log.line(&format!("stopped: {message}"));
            ExitCode::FAILURE
        }
    }
}

/// This start of collied on a data directory: if it stops before it runs,
/// why is left in `run/stopped.json`, beside the log.
struct Start {
    run: PathBuf,
    started_at: u64,
}

impl Start {
    fn new(root: &std::path::Path) -> Self {
        Self {
            run: root.join("run"),
            started_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    /// Stops collied before it ran, for `why`.
    fn stop(&self, log: &mut Log, why: Why) -> ExitCode {
        let code = match why {
            Why::StaleStores { .. } => ExitCode::from(status::STALE_EXIT),
            Why::Failed { .. } => ExitCode::FAILURE,
        };
        let message = why.to_string();
        let stopped = Stopped {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            started_at: self.started_at,
            why,
        };
        if let Err(e) = stopped.write(&self.run) {
            let _ = log.line(&format!("warning cannot write {}: {e}", status::STOPPED));
        }
        let _ = stop(log, &message);
        code
    }

    /// Stops collied before it ran, as `message` says.
    fn fail(&self, log: &mut Log, message: impl Into<String>) -> ExitCode {
        self.stop(
            log,
            Why::Failed {
                message: message.into(),
            },
        )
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
        Report::Online { addrs, .. } => {
            let mut text = "online".to_owned();
            for addr in addrs {
                text.push(' ');
                text.push_str(&addr.to_string());
            }
            text
        }
        Report::PortTaken(port) => format!("port-taken {port}"),
        Report::Offline(why) => format!("offline {why}"),
    }
}

/// Says who the host is, then each report, keeping the status with them,
/// until the reports or the log end.
async fn follow(
    log: &mut Log,
    host_line: &str,
    standing: &mut Standing,
    seen: &mut tokio::sync::mpsc::UnboundedReceiver<Report>,
) {
    if log.line(host_line).is_err() {
        return;
    }
    if let Some(problem) = standing.write()
        && log.line(&problem).is_err()
    {
        return;
    }
    while let Some(report) = seen.recv().await {
        let problem = standing.heard(&report);
        if log.line(&line(report)).is_err() || problem.is_some_and(|p| log.line(&p).is_err()) {
            return;
        }
    }
}

/// `<root>/run/status.json`, kept up to date with the reports.
struct Standing {
    run: PathBuf,
    status: Status,
}

impl Standing {
    fn new(start: &Start, agents: Vec<String>) -> Self {
        let started_at = start.started_at;
        Self {
            run: start.run.clone(),
            status: Status {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                started_at,
                agents,
                network: Network::Joining,
                warnings: Vec::new(),
            },
        }
    }

    /// Writes the status; what went wrong, for the log.
    fn write(&self) -> Option<String> {
        self.status
            .write(&self.run)
            .err()
            .map(|e| format!("warning cannot write {}: {e}", status::FILE))
    }

    /// Takes in `report`; what went wrong writing the status, if it changed.
    fn heard(&mut self, report: &Report) -> Option<String> {
        if let Report::Warning(text) = report {
            let warnings = &mut self.status.warnings;
            warnings.push(text.clone());
            let over = warnings.len().saturating_sub(status::WARNINGS_KEPT);
            warnings.drain(..over);
            return self.write();
        }
        self.status.network = match report {
            Report::Online { name, addrs } => Network::Joined {
                name: name.clone(),
                addrs: addrs.iter().map(ToString::to_string).collect(),
            },
            Report::PortTaken(port) => Network::PortTaken { port: *port },
            Report::Offline(why) => Network::Offline { why: why.clone() },
            _ => return None,
        };
        self.write()
    }
}

/// The remote desktop: Sunshine streaming the main screen, on Windows
/// alone; elsewhere a client asking for it is told so.
#[cfg(windows)]
fn with_remote_desktop(daemon: daemon::Daemon<LocalIpc>) -> daemon::Daemon<LocalIpc> {
    let files = screen_sunshine::Files::new(daemon.root());
    daemon.with_screen(collied::screen::Screens::spawn(
        screen_sunshine::SunshineScreen::new(
            files,
            screen_sunshine::SUNSHINE_PORT,
            screen_sunshine::MainScreen,
        ),
    ))
}

#[cfg(not(windows))]
const fn with_remote_desktop(daemon: daemon::Daemon<LocalIpc>) -> daemon::Daemon<LocalIpc> {
    daemon
}

/// The data directory and the log file; `Err` once collied has nothing
/// more to do (it printed its version, or the usage).
fn arguments() -> Result<(PathBuf, Option<PathBuf>), ExitCode> {
    let said = |text: &str| {
        let _ = writeln!(std::io::stdout(), "{text}");
        Err(ExitCode::SUCCESS)
    };
    let (mut root, mut log) = (None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--version", None) => return said(&format!("collied {}", env!("CARGO_PKG_VERSION"))),
            ("-h" | "--help", None) => return said(HELP),
            ("--root", Some(dir)) if root.is_none() => root = Some(PathBuf::from(dir)),
            ("--log", Some(file)) if log.is_none() => log = Some(PathBuf::from(file)),
            _ => return Err(fail(&usage())),
        }
    }
    match collie_config::root(root) {
        Ok(root) => Ok((root, log)),
        Err(e) => Err(fail(&e)),
    }
}

/// Why a host's first start stops without `[tailnet]`.
const FIRST_START: &str = "collie.toml has no [tailnet]: a host's first start joins the \
    Tailnet once to learn who it is (collie init writes [tailnet]); after that it also runs \
    offline, serving this computer";

/// The configuration, the host's identity and, the first time, the
/// Tailnet that named it; or how collied stopped.
async fn prepare(
    start: &Start,
    log: &mut Log,
    root: &std::path::Path,
) -> Result<
    (
        collie_config::Config,
        core_schema::ids::DeviceId,
        Option<net_tailscale::Tailnet>,
    ),
    ExitCode,
> {
    let config = collie_config::Config::load(root).map_err(|e| start.fail(log, e.to_string()))?;
    let store = store_sqlite::StoreRoot::new(root);
    // Before any store is opened: one another build wrote is refused, and
    // nothing changes until `collie reset-store` deletes it.
    let stale = store
        .stale_stores()
        .map_err(|e| start.fail(log, e.to_string()))?;
    let runs = store
        .stale_records()
        .map_err(|e| start.fail(log, e.to_string()))?;
    let stores = stale.len() + usize::from(runs.is_some());
    if stores > 0 {
        return Err(start.stop(log, Why::StaleStores { stores }));
    }
    let known = store.host().map_err(|e| start.fail(log, e.to_string()))?;
    if let Some(host) = known {
        return Ok((config, host, None));
    }
    if config.tailnet.is_none() {
        return Err(start.fail(log, FIRST_START.to_owned()));
    }
    let tailnet = collied::network::join(config.tailnet.clone())
        .await
        .map_err(|e| start.fail(log, e))?;
    let host = tailnet.me().id;
    store
        .keep_host(host)
        .map_err(|e| start.fail(log, e.to_string()))?;
    Ok((config, host, Some(tailnet)))
}

/// A connection of its own to the host's terminals through `program`.
fn hc(program: &std::path::Path) -> term_herdr::HerdrRuntime {
    term_herdr::HerdrRuntime::new(term_herdr::HcCommand {
        program: program.to_owned(),
        ..term_herdr::HcCommand::default()
    })
}

fn main() -> ExitCode {
    // Its programs stay while it runs (design §7, `collie update`).
    let _pinned = collie_config::install::pin_self();
    let (root, log) = match arguments() {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let mut log = match Log::open(log.as_deref()) {
        Ok(log) => log,
        Err(e) => return fail(&format!("cannot open the log: {e}")),
    };
    if let Err(e) = log.take_notes() {
        return stop(&mut log, &format!("cannot share the log: {e}"));
    }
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
        Err(e) => return stop(&mut log, &format!("cannot find collied itself: {e}")),
    };
    let start = Start::new(&root);
    // Before any session: one no worker could listen for is never made.
    if let Err(e) = ipc_local::workers_can_listen(&root.join("run").join("workers")) {
        return start.fail(&mut log, e);
    }
    runtime.block_on(async move {
        let (config, host, tailnet) = match prepare(&start, &mut log, &root).await {
            Ok(prepared) => prepared,
            Err(code) => return code,
        };
        let settings = Settings {
            host,
            root,
            scan_every: SCAN_EVERY,
            worker,
            launch_timeout: daemon::LAUNCH_TIMEOUT,
        };
        let (reports, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let daemon = match daemon::open(LocalIpc, settings, reports.clone()).await {
            Ok(daemon) => daemon,
            Err(e) => return start.fail(&mut log, e),
        };
        // Bound before collied says it runs: a desktop that finds it
        // running can reach it.
        let local = match collied::local::bind(&start.run) {
            Ok(local) => local,
            Err(e) => return start.fail(&mut log, e),
        };
        // It runs: an earlier start's reason to stop is over.
        if let Err(e) = Stopped::clear(&start.run) {
            let _ = log.line(&format!("warning cannot remove {}: {e}", status::STOPPED));
        }
        let daemon = with_remote_desktop(daemon);
        // Companion shells on a connection of their own: the front's is
        // the only writer of the terminals clients see.
        let shells = collied::shells::RuntimeShells::new(
            hc(&daemon.config().terminal.hc),
            daemon.root().to_string_lossy().into_owned(),
        );
        let daemon = daemon.with_shells(Arc::new(shells));
        let mut standing = Standing::new(&start, daemon.config().agents.keys().cloned().collect());
        let host_line = format!("host {host}");
        let runtime = hc(&daemon.config().terminal.hc);
        let scrollback = daemon.config().terminal.scrollback_mib as usize * (1 << 20);
        let profile = core_ports::TerminalRuntime::profile(&runtime);
        let engines: collied::front::vt::Engines = Arc::new(move |term, cols, rows| {
            // Random: rows numbered by an engine before a restart never
            // pass for this one's.
            let generation = getrandom::u64().expect("the OS provides randomness");
            let config = term_vt::Config {
                profile,
                scrollback,
                generation,
                capture: true,
            };
            Box::new(term_vt::GhosttyEngine::new(term, cols, rows, config))
        });
        let front = Front::new(
            LocalIpc,
            store_sqlite::StoreRoot::new(daemon.root()),
            runtime,
            engines,
        );
        let peers = daemon.peers().with_front(front.serve());
        tokio::spawn(collied::local::serve(local, peers.clone()));
        tokio::spawn(daemon.run());
        let warnings = reports.clone();
        tokio::spawn(async move {
            let joined = match tailnet {
                Some(tailnet) => Ok(tailnet),
                None => collied::network::join(config.tailnet).await,
            };
            let ran = match joined {
                Ok(tailnet) => collied::network::run(tailnet, host, peers, reports).await,
                Err(e) => Err(e),
            };
            if let Err(e) = ran {
                let _ = warnings.send(Report::Offline(e));
            }
        });
        follow(&mut log, &host_line, &mut standing, &mut seen).await;
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    /// A first start without `[tailnet]` says what it needs and that it is
    /// needed once, as docs/development.md does.
    #[test]
    fn a_first_start_without_a_tailnet_says_it_is_needed_once() {
        assert!(super::FIRST_START.contains("[tailnet]"));
        assert!(super::FIRST_START.contains("collie init"));
        assert!(super::FIRST_START.contains("offline"));
        let doc = include_str!("../../../docs/development.md");
        assert!(
            doc.contains("joins the Tailnet once"),
            "the doc says so too"
        );
    }

    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(super::utc(1_796_901_239), "2026-12-10T11:13:59Z");
        assert_eq!(super::utc(4_107_542_399), "2100-02-28T23:59:59Z");
    }
}
