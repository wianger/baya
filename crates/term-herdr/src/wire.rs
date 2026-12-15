//! hc's records, as far as Collie reads them.

use std::collections::BTreeMap;

use core_ports::{Foreground, PortError, PortResult, TermExit, TermInfo, TermState};
use core_schema::ids::TermId;
use serde::Deserialize;
use serde_json::Value;

/// The digits of hc's terminal numbers after the first: no vowels, so an
/// address never spells a word.
const SYMBOLS: &[u8; 30] = b"0123456789bcdfghjkmnpqrstvwxyz";

/// hc's address for a terminal on this machine, numbered from 1:
/// `t1`..`t9`, `t10`..`t9z`, `t100`..`t9zz`, ... There is no terminal 0;
/// its would-be address is a name hc allows, so it is refused here.
pub(crate) fn address(id: TermId) -> PortResult<String> {
    if id.0 == 0 {
        return Err(PortError::NotFound);
    }
    let (mut rest, mut size, mut len) = (u64::from(id.0) - 1, 9u64, 0);
    while rest >= size {
        rest -= size;
        size *= 30;
        len += 1;
    }
    let mut tail = vec![0u8; len];
    for b in tail.iter_mut().rev() {
        *b = SYMBOLS[usize::try_from(rest % 30).expect("below 30")];
        rest /= 30;
    }
    let tail = String::from_utf8(tail).expect("ASCII");
    Ok(format!("t{}{tail}", rest + 1))
}

/// Only this machine's terminals (`t7`, `t1b`) are Collie's; those on
/// machines hc added (`rohan/t7`) and names are not addresses here.
pub(crate) fn term_id(address: &str) -> Option<TermId> {
    let rest = address.strip_prefix('t')?;
    let mut digits = rest.bytes();
    let first = digits.next().filter(|b| (b'1'..=b'9').contains(b))?;
    let (mut rest, mut before, mut size) = (u64::from(first - b'1'), 0u64, 9u64);
    for b in digits {
        let v = SYMBOLS.iter().position(|s| *s == b)?;
        rest = rest.checked_mul(30)?.checked_add(v as u64)?;
        before = before.checked_add(size)?;
        size = size.checked_mul(30)?;
    }
    u32::try_from(before.checked_add(rest)?.checked_add(1)?)
        .ok()
        .map(TermId)
}

#[derive(Debug, Deserialize)]
pub(crate) struct Status {
    pub(crate) state: String,
}

/// How a program ended (`finished` events and stream closes).
#[derive(Debug, Deserialize)]
pub(crate) struct Ending {
    #[serde(default)]
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) exit_code: Option<i32>,
    #[serde(default)]
    pub(crate) signal: Option<i32>,
}

/// What hc closes an observer with: how the terminal ended, `finished_ms`
/// unset while hc keeps it to start again.
#[derive(Debug, Deserialize)]
pub(crate) struct Closed {
    #[serde(flatten)]
    ending: Ending,
    #[serde(default)]
    finished_ms: Option<u64>,
}

impl Closed {
    /// Exited for good, or lost: hc stopped (`server_stop`), or it keeps
    /// the terminal to start it again.
    pub(crate) fn end(self) -> core_ports::AttachEnd {
        let reason = self.ending.reason.as_deref().unwrap_or_default();
        if reason == "server_stop" {
            return core_ports::AttachEnd::Lost("hc stopped".to_owned());
        }
        if self.finished_ms.is_none() {
            return core_ports::AttachEnd::Lost(format!(
                "its process ended ({}); hc starts it again",
                self.ending.exit().describe()
            ));
        }
        core_ports::AttachEnd::Exited(self.ending.exit())
    }
}

impl Ending {
    pub(crate) fn exit(self) -> TermExit {
        TermExit {
            code: self.exit_code,
            signal: self.signal,
            reason: self.reason.unwrap_or_default(),
        }
    }
}

/// hc's `Terminal` record.
#[derive(Debug, Deserialize)]
pub(crate) struct Terminal {
    address: String,
    created_ms: u64,
    #[serde(default)]
    name: Option<String>,
    argv: Vec<String>,
    cwd: String,
    #[serde(default)]
    title: String,
    labels: BTreeMap<String, String>,
    cols: u16,
    rows: u16,
    #[serde(default)]
    status: Option<Status>,
    state: String,
    #[serde(flatten)]
    ending: Ending,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    foreground: Option<WireForeground>,
}

/// hc's `Foreground` record.
#[derive(Debug, Deserialize)]
pub(crate) struct WireForeground {
    pid: i32,
    name: String,
    argv: Vec<String>,
    cwd: String,
}

impl WireForeground {
    pub(crate) fn port(self) -> Option<Foreground> {
        Some(Foreground {
            pid: u32::try_from(self.pid).ok()?,
            name: self.name,
            argv: self.argv,
            cwd: self.cwd,
        })
    }
}

impl Terminal {
    /// `None` for a terminal on another machine.
    pub(crate) fn info(self) -> PortResult<Option<TermInfo>> {
        let Some(id) = term_id(&self.address) else {
            return Ok(None);
        };
        let state = match self.state.as_str() {
            "live" => TermState::Live,
            "finished" => TermState::Finished(self.ending.exit()),
            other => {
                return Err(PortError::Corrupt(format!(
                    "terminal {} in state {other}",
                    self.address
                )));
            }
        };
        let live = matches!(state, TermState::Live);
        let pid = self.pid.filter(|_| live);
        // What hc says; /proc fills in its silence, off the async threads.
        let foreground = self
            .foreground
            .and_then(WireForeground::port)
            .filter(|_| live);
        Ok(Some(TermInfo {
            id,
            created_ms: self.created_ms,
            name: self.name,
            argv: self.argv,
            cwd: self.cwd,
            title: self.title,
            labels: self.labels,
            cols: self.cols,
            rows: self.rows,
            status: self.status.map(|s| s.state),
            state,
            pid,
            foreground,
        }))
    }
}

pub(crate) fn parse<T: for<'de> Deserialize<'de>>(what: &str, value: Value) -> PortResult<T> {
    serde_json::from_value(value).map_err(|e| PortError::Corrupt(format!("hc {what}: {e}")))
}

/// A record that must be one of this machine's terminals.
pub(crate) fn local(value: Value) -> PortResult<TermInfo> {
    parse::<Terminal>("terminal", value)?
        .info()?
        .ok_or_else(|| PortError::Corrupt("hc answered with another machine's terminal".to_owned()))
}

/// This machine's terminals among `records`.
pub(crate) fn locals(records: Value) -> PortResult<Vec<TermInfo>> {
    parse::<Vec<Terminal>>("terminals", records)?
        .into_iter()
        .filter_map(|t| t.info().transpose())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_foreground_record_is_read_as_hc_sends_it() {
        let told = json!({"pid": 42, "name": "codex", "argv": ["codex"], "cwd": "/w"});
        let read = parse::<Option<WireForeground>>("foreground", told)
            .unwrap()
            .and_then(WireForeground::port)
            .unwrap();
        assert_eq!(
            (read.pid, read.name.as_str(), read.cwd.as_str()),
            (42, "codex", "/w")
        );
        assert!(
            parse::<Option<WireForeground>>("foreground", json!(null))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn addresses_are_hcs() {
        // hc's own table (terminals.rs).
        for (n, a) in [
            (1, "t1"),
            (9, "t9"),
            (10, "t10"),
            (19, "t19"),
            (20, "t1b"),
            (39, "t1z"),
            (40, "t20"),
            (279, "t9z"),
            (280, "t100"),
            (8379, "t9zz"),
            (8380, "t1000"),
            (148_377, "t65jk"),
        ] {
            assert_eq!(address(TermId(n)).unwrap(), a);
            assert_eq!(term_id(a), Some(TermId(n)), "{a}");
        }
        let last = address(TermId(u32::MAX)).unwrap();
        assert_eq!(term_id(&last), Some(TermId(u32::MAX)));
        for n in (1..u32::MAX).step_by(65_521) {
            assert_eq!(term_id(&address(TermId(n)).unwrap()), Some(TermId(n)));
        }
        assert_eq!(address(TermId(0)), Err(PortError::NotFound));
        for other in [
            "t",
            "t0",
            "t01",
            "tb",
            "t1l",
            "t1a",
            "T1",
            "t1B",
            "x1",
            "tmp",
            "t3po",
            "t+1",
            "rohan/t7",
            "t9zzzzzzzzzz",
        ] {
            assert_eq!(term_id(other), None, "{other}");
        }
    }

    #[test]
    fn records_become_infos() {
        let finished = json!({
            "address": "t3", "argv": ["sh"], "cwd": "/", "labels": {"k": "v"},
            "cols": 80, "rows": 24, "state": "finished", "reason": "killed",
            "exit_code": null, "signal": 1, "status": null, "title": "x",
            "created_ms": 1, "screen": "exact",
        });
        let info = local(finished).unwrap();
        assert_eq!(info.id, TermId(3));
        assert_eq!(
            info.state,
            TermState::Finished(TermExit {
                code: None,
                signal: Some(1),
                reason: "killed".to_owned()
            })
        );
        let remote = json!([{
            "address": "rohan/t1", "created_ms": 8, "argv": [], "cwd": "/", "labels": {},
            "cols": 1, "rows": 1, "state": "live",
        }]);
        assert_eq!(locals(remote).unwrap(), []);
        let odd = json!({
            "address": "t1", "created_ms": 9, "argv": [], "cwd": "/", "labels": {},
            "cols": 1, "rows": 1, "state": "zombie",
        });
        assert!(matches!(local(odd), Err(PortError::Corrupt(_))));
    }
}

#[cfg(test)]
mod close_tests {
    use super::Closed;
    use core_ports::{AttachEnd, TermExit};

    fn end(payload: &str) -> AttachEnd {
        serde_json::from_str::<Closed>(payload).unwrap().end()
    }

    /// As hc 0.1.23 closes its observers (measured): an exit or a kill is
    /// for good; hc stopping, or keeping the terminal to start it again
    /// (no `finished_ms`), is a loss.
    #[test]
    fn a_close_says_how_the_terminal_ended() {
        assert_eq!(
            end(r#"{"exit_code":13,"finished_ms":1797370287611,"reason":"exited","signal":null}"#),
            AttachEnd::Exited(TermExit {
                code: Some(13),
                signal: None,
                reason: "exited".to_owned()
            })
        );
        assert_eq!(
            end(r#"{"exit_code":null,"finished_ms":1797370288411,"reason":"killed","signal":1}"#),
            AttachEnd::Exited(TermExit {
                code: None,
                signal: Some(1),
                reason: "killed".to_owned()
            })
        );
        assert!(matches!(
            end(r#"{"exit_code":null,"finished_ms":null,"reason":"signaled","signal":15}"#),
            AttachEnd::Lost(why) if why.contains("starts it again")
        ));
        for stopped in [
            r#"{"exit_code":null,"finished_ms":1797370292214,"reason":"server_stop","signal":1}"#,
            r#"{"exit_code":null,"finished_ms":null,"reason":"server_stop","signal":1}"#,
        ] {
            assert_eq!(end(stopped), AttachEnd::Lost("hc stopped".to_owned()));
        }
    }
}
