//! Whether collied came back after a start or restart, and how it stands:
//! read from `<root>/run/status.json`, true only while the collied that
//! wrote it holds the data directory's lock, or from `run/stopped.json`,
//! which a collied that stopped before it could run leaves behind.

use std::path::Path;
use std::time::{Duration, Instant};

use collie_config::status::{Network, Status, Stopped, Why};

/// How long a started collied has to come back.
pub const WAIT: Duration = Duration::from_secs(30);
/// How long it then has to come onto the Tailnet before it is reported
/// as still joining.
pub const JOIN_WAIT: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_millis(200);

/// The status of the collied holding the data directory whose run
/// directory is `run`, if one holds it and has said.
#[must_use]
pub fn running(run: &Path) -> Option<Status> {
    let holder = ipc_local::presence::RootLock::holder(run).ok()??;
    let status = Status::read(run).ok()??;
    (holder.program == "collied" && status.pid == holder.pid).then_some(status)
}

/// Which collied a status is from: a new one has another pid or start.
#[must_use]
pub fn which(status: &Status) -> (u32, u64) {
    (status.pid, status.started_at)
}

/// What the run directory `run` says of collied now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Running(Status),
    /// The last one to start stopped before it could run.
    Stopped(Stopped),
    Nothing,
}

/// What the run directory `run` says of collied now.
#[must_use]
pub fn seen(run: &Path) -> Seen {
    if let Some(status) = running(run) {
        return Seen::Running(status);
    }
    match Stopped::read(run) {
        Ok(Some(stopped)) => Seen::Stopped(stopped),
        _ => Seen::Nothing,
    }
}

/// What a started collied came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Back {
    /// It runs, and stands so on the network.
    Running(Network),
    /// It stopped before it could run.
    Stopped(Why),
}

/// Does `start` (which starts or restarts collied on the data directory
/// `root`), then waits for this build's collied to come back there; what
/// `start` said, and what came of it.
///
/// # Errors
/// `start` failed, or no collied came back.
pub fn started(
    root: &Path,
    start: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let run = root.join("run");
    let before = running(&run).as_ref().map(which);
    let since = now_millis();
    let said = start()?;
    let back = wait(
        before,
        env!("CARGO_PKG_VERSION"),
        since,
        || seen(&run),
        std::thread::sleep,
        Instant::now,
    )?;
    let told = told(&back);
    match back {
        Back::Running(_) => Ok(format!("{said}\n{told}.")),
        Back::Stopped(_) => Err(format!("{said}\n{told}")),
    }
}

/// What to tell the user of a collied that came back so.
#[must_use]
pub fn told(back: &Back) -> String {
    match back {
        Back::Running(Network::Joined { name, .. }) => {
            format!("collied runs, on the Tailnet as {name}")
        }
        Back::Running(Network::Joining) => {
            "collied runs, still waiting for the Tailnet: collie doctor says why".to_owned()
        }
        Back::Running(Network::PortTaken { port }) => format!(
            "collied runs, but another program holds port {port}: collie doctor says what to do"
        ),
        Back::Running(Network::Offline { why }) => {
            format!("collied runs, but off the network: {why}")
        }
        Back::Stopped(why) => format!("collied stopped: {why}"),
    }
}

/// Now, in Unix milliseconds, as collied dates its start.
#[must_use]
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Waits for a collied at `version` started at `since` (Unix ms) or
/// later, other than `before`: until it runs and a while more for it to
/// leave [`Network::Joining`], or until it says it stopped. The while
/// more counts while it is seen joining without a break; in all, the
/// wait lasts at most [`WAIT`] and [`JOIN_WAIT`].
///
/// # Errors
/// None came back within [`WAIT`], or none stayed.
pub fn wait(
    before: Option<(u32, u64)>,
    version: &str,
    since: u64,
    mut probe: impl FnMut() -> Seen,
    mut pause: impl FnMut(Duration),
    now: impl Fn() -> Instant,
) -> Result<Back, String> {
    let start = now();
    // Since when the new collied has been seen joining, unbroken.
    let mut joining: Option<((u32, u64), Instant)> = None;
    loop {
        match probe() {
            Seen::Running(status)
                if Some(which(&status)) != before && status.version == version =>
            {
                if status.network != Network::Joining {
                    return Ok(Back::Running(status.network));
                }
                let it = which(&status);
                let since = match joining {
                    Some((seen, at)) if seen == it => at,
                    _ => now(),
                };
                joining = Some((it, since));
                if now() - since >= JOIN_WAIT {
                    return Ok(Back::Running(Network::Joining));
                }
            }
            Seen::Stopped(stopped) if stopped.version == version && stopped.started_at >= since => {
                return Ok(Back::Stopped(stopped.why));
            }
            _ => joining = None,
        }
        let waited = now() - start;
        if waited >= WAIT + JOIN_WAIT || (joining.is_none() && waited >= WAIT) {
            return Err(format!(
                "collied {version} did not come back within {} s: collie service logs says why",
                waited.as_secs()
            ));
        }
        pause(PAUSE);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn stopped(version: &str, started_at: u64, why: Why) -> Seen {
        Seen::Stopped(Stopped {
            pid: 5,
            version: version.to_owned(),
            started_at,
            why,
        })
    }

    fn status(pid: u32, version: &str, network: Network) -> Status {
        Status {
            pid,
            version: version.to_owned(),
            started_at: u64::from(pid) * 10,
            agents: Vec::new(),
            network,
            warnings: Vec::new(),
        }
    }

    /// Runs [`wait`] (since 100) against `seen`, one answer a pause; how
    /// long it took.
    fn waited(before: Option<(u32, u64)>, seen: &[Seen]) -> (Result<Back, String>, Duration) {
        let start = Instant::now();
        let clock = Cell::new(start);
        let mut answers = seen.iter().cloned();
        let last = seen.last().cloned().unwrap_or(Seen::Nothing);
        let got = wait(
            before,
            "2.0.0",
            100,
            || answers.next().unwrap_or_else(|| last.clone()),
            |d| clock.set(clock.get() + d),
            || clock.get(),
        );
        (got, clock.get() - start)
    }

    #[test]
    fn the_new_collied_is_waited_for() {
        let old = status(
            1,
            "1.0.0",
            Network::Joined {
                name: "desk".into(),
                addrs: vec![],
            },
        );
        let joined = Network::Joined {
            name: "desk".into(),
            addrs: vec![],
        };
        let new = |network| Seen::Running(status(2, "2.0.0", network));
        // The old one still answers, then none, then the new one joins.
        let (got, _) = waited(
            Some(which(&old)),
            &[
                Seen::Running(old.clone()),
                Seen::Nothing,
                new(Network::Joining),
                new(joined.clone()),
            ],
        );
        assert_eq!(got, Ok(Back::Running(joined)));
        // Off the network is where it stands, not a failure to start.
        let off = Network::Offline {
            why: "no [tailnet]".into(),
        };
        assert_eq!(waited(None, &[new(off.clone())]).0, Ok(Back::Running(off)));
        // Joining for long: said so after a while.
        let (got, took) = waited(None, &[new(Network::Joining)]);
        assert_eq!(got, Ok(Back::Running(Network::Joining)));
        assert!(took >= JOIN_WAIT && took < WAIT, "{took:?}");
    }

    #[test]
    fn a_collied_that_does_not_come_back_is_a_failure() {
        // Only the old one, or one of another version: never back.
        let same = status(1, "2.0.0", Network::Joining);
        let stale = Why::StaleStores { stores: 1 };
        for seen in [
            vec![Seen::Running(same.clone())],
            vec![Seen::Running(status(3, "1.0.0", Network::Joining))],
            vec![Seen::Nothing],
            // Why an earlier start stopped, or another version's.
            vec![stopped("2.0.0", 99, stale.clone())],
            vec![stopped("1.0.0", 200, stale.clone())],
        ] {
            let (got, took) = waited(Some(which(&same)), &seen);
            assert!(got.unwrap_err().contains("did not come back"));
            assert!(took >= WAIT, "{took:?}");
        }
    }

    #[test]
    fn a_collied_seen_joining_then_gone_is_waited_for_no_longer_than_any() {
        let joining = Seen::Running(status(2, "2.0.0", Network::Joining));
        // Once joining, then gone for good.
        let (got, took) = waited(None, &[joining.clone(), Seen::Nothing]);
        assert!(got.unwrap_err().contains("did not come back"));
        assert!(took >= WAIT && took < WAIT + JOIN_WAIT, "{took:?}");
        // Joining on and off: the grace starts again, the whole wait does not.
        let flicker: Vec<Seen> = std::iter::repeat_n([joining, Seen::Nothing], 10_000)
            .flatten()
            .collect();
        let (got, took) = waited(None, &flicker);
        assert!(got.is_err());
        assert!(took <= WAIT + JOIN_WAIT + PAUSE, "{took:?}");
    }

    #[test]
    fn a_collied_that_stopped_says_why_at_once() {
        let stale = Why::StaleStores { stores: 2 };
        let (got, took) = waited(None, &[Seen::Nothing, stopped("2.0.0", 100, stale.clone())]);
        assert_eq!(got, Ok(Back::Stopped(stale)));
        assert!(took < WAIT, "{took:?}");
    }
}
