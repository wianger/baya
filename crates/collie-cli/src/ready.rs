//! Whether collied is back after a restart, and how it stands: read from
//! `<root>/run/status.json`, which is true only while the collied that
//! wrote it holds the data directory's lock.

use std::path::Path;
use std::time::{Duration, Instant};

use collie_config::status::{Network, Status};

/// How long a restarted collied has to come back.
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

/// Waits for a collied other than `before` at `version` to come back,
/// then a while for it to leave [`Network::Joining`]; where it stands.
///
/// # Errors
/// None came back within [`WAIT`].
pub fn wait(
    before: Option<(u32, u64)>,
    version: &str,
    mut probe: impl FnMut() -> Option<Status>,
    mut pause: impl FnMut(Duration),
    now: impl Fn() -> Instant,
) -> Result<Network, String> {
    let start = now();
    let mut back: Option<Instant> = None;
    loop {
        let found = probe().filter(|s| Some(which(s)) != before && s.version == version);
        match (found, back) {
            (Some(status), _) if status.network != Network::Joining => return Ok(status.network),
            (Some(_), None) => back = Some(now()),
            (Some(status), Some(at)) if now() - at >= JOIN_WAIT => return Ok(status.network),
            (None, _) if now() - start >= WAIT => {
                return Err(format!(
                    "collied {version} did not come back within {} s: collie service logs says why",
                    WAIT.as_secs()
                ));
            }
            _ => {}
        }
        pause(PAUSE);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn status(pid: u32, version: &str, network: Network) -> Status {
        Status {
            pid,
            version: version.to_owned(),
            started_at: u64::from(pid) * 10,
            agents: Vec::new(),
            network,
        }
    }

    /// Runs [`wait`] against `seen`, one answer a pause; how long it took.
    fn waited(
        before: Option<(u32, u64)>,
        seen: &[Option<Status>],
    ) -> (Result<Network, String>, Duration) {
        let start = Instant::now();
        let clock = Cell::new(start);
        let mut answers = seen.iter().cloned();
        let last = seen.last().cloned().flatten();
        let got = wait(
            before,
            "2.0.0",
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
        let new = |network| Some(status(2, "2.0.0", network));
        // The old one still answers, then none, then the new one joins.
        let (got, _) = waited(
            Some(which(&old)),
            &[
                Some(old.clone()),
                None,
                new(Network::Joining),
                new(joined.clone()),
            ],
        );
        assert_eq!(got, Ok(joined));
        // Off the network is where it stands, not a failure to start.
        let off = Network::Offline {
            why: "no [tailnet]".into(),
        };
        assert_eq!(waited(None, &[new(off.clone())]).0, Ok(off));
        // Joining for long: said so after a while.
        let (got, took) = waited(None, &[new(Network::Joining)]);
        assert_eq!(got, Ok(Network::Joining));
        assert!(took >= JOIN_WAIT && took < WAIT, "{took:?}");
    }

    #[test]
    fn a_collied_that_does_not_come_back_is_a_failure() {
        // Only the old one, or one of another version: never back.
        let same = status(1, "2.0.0", Network::Joining);
        for seen in [
            vec![Some(same.clone())],
            vec![Some(status(3, "1.0.0", Network::Joining))],
            vec![None],
        ] {
            let (got, took) = waited(Some(which(&same)), &seen);
            assert!(got.unwrap_err().contains("did not come back"));
            assert!(took >= WAIT, "{took:?}");
        }
    }
}
