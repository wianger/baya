//! What runs in a terminal's foreground: hc's word for it, or on Linux,
//! when hc has none for a live terminal (it gives up on a process whose
//! working directory it cannot read, as sandboxed agents make theirs),
//! the terminal's foreground process group read from `/proc`: its leader,
//! or once the leader has gone, the newest member left.
//!
//! `/proc` is read off the async threads, once for all the terminals a
//! list or an event brings; the walk of every process, needed only when
//! a leader has gone, is kept for [`SCAN_KEPT`].

use core_ports::{Foreground, TermInfo};

/// How long a walk of `/proc` stands for the processes there.
#[cfg(target_os = "linux")]
const SCAN_KEPT: std::time::Duration = std::time::Duration::from_millis(300);

/// A foreground not known, or caught mid-`exec`: its new name is in but
/// not yet its arguments.
fn unsettled(info: &TermInfo) -> bool {
    info.foreground.as_ref().is_none_or(|f| f.argv.is_empty())
}

/// Fills in the foreground of every live terminal of `infos` hc told
/// none for, or told caught mid-`exec`, from `/proc`.
pub(crate) async fn fill(infos: &mut [TermInfo]) {
    let roots: Vec<u32> = infos
        .iter()
        .filter(|t| unsettled(t))
        .filter_map(|t| t.pid)
        .collect();
    if roots.is_empty() {
        return;
    }
    let Ok(found) = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .map(|root| (root, from_proc(root)))
            .collect::<std::collections::BTreeMap<_, _>>()
    })
    .await
    else {
        return;
    };
    for info in infos.iter_mut().filter(|t| unsettled(t)) {
        if let Some(read) = info.pid.and_then(|pid| found.get(&pid).cloned().flatten()) {
            info.foreground = Some(read);
        }
    }
}

/// What `/proc/<pid>/stat` says of a process that matters here.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stat {
    group: i64,
    session: i64,
    tty: i64,
    /// The terminal's foreground group.
    foreground: i64,
    /// When it started, in clock ticks since boot.
    started: u64,
}

#[cfg(target_os = "linux")]
fn stat(pid: u32) -> Option<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the name in parentheses: state, ppid, pgrp, session, tty_nr,
    // tpgid, then 13 more, then starttime.
    let fields: Vec<&str> = text[text.rfind(')')? + 1..].split_whitespace().collect();
    let at = |i: usize| fields.get(i)?.parse::<i64>().ok();
    Some(Stat {
        group: at(2)?,
        session: at(3)?,
        tty: at(4)?,
        foreground: at(5)?,
        started: fields.get(19)?.parse().ok()?,
    })
}

#[cfg(target_os = "linux")]
fn from_proc(root: u32) -> Option<Foreground> {
    let at_root = stat(root)?;
    let group = at_root.foreground;
    // A process of the terminal's foreground group, in the root's session
    // and on its terminal.
    let member =
        |s: &Stat| s.group == group && s.session == at_root.session && s.tty == at_root.tty;
    let leader = u32::try_from(group).ok().filter(|p| *p > 0)?;
    let pid = if stat(leader).is_some_and(|s| member(&s)) {
        leader
    } else {
        // The leader has gone (`true | sleep 9`): the newest member left.
        scan()
            .iter()
            .filter(|(_, s)| member(s))
            .max_by_key(|(pid, s)| (s.started, *pid))?
            .0
    };
    // Mid-`exec` the new name is in before the arguments are: read both
    // again, a few times, while there are none.
    let mut tries = 0;
    let (name, argv) = loop {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let argv: Vec<String> = std::fs::read(format!("/proc/{pid}/cmdline"))
            .ok()?
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        tries += 1;
        if !argv.is_empty() || tries == 20 {
            break (name, argv);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
    Some(Foreground {
        pid,
        name: name.trim_end().to_owned(),
        argv,
        cwd,
    })
}

/// Every process of this machine, and its stat.
#[cfg(target_os = "linux")]
type Processes = std::sync::Arc<Vec<(u32, Stat)>>;

/// Every process and its stat, walked at most every [`SCAN_KEPT`].
#[cfg(target_os = "linux")]
fn scan() -> Processes {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Instant;
    static LAST: Mutex<Option<(Instant, Processes)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, all)) = &*last
        && at.elapsed() < SCAN_KEPT
    {
        return all.clone();
    }
    let all: Processes = Arc::new(
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| Some((pid, stat(pid)?)))
            .collect(),
    );
    *last = Some((Instant::now(), all.clone()));
    all
}

#[cfg(not(target_os = "linux"))]
fn from_proc(_: u32) -> Option<Foreground> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn info(pid: Option<u32>, foreground: Option<Foreground>) -> TermInfo {
        TermInfo {
            id: core_schema::ids::TermId(1),
            created_ms: 1_700_000_000_001,
            name: None,
            argv: Vec::new(),
            cwd: String::new(),
            title: String::new(),
            labels: std::collections::BTreeMap::new(),
            cols: 80,
            rows: 24,
            status: None,
            state: core_ports::TermState::Live,
            pid,
            foreground,
        }
    }

    #[tokio::test]
    async fn hcs_word_wins_and_proc_reads_a_live_group() {
        let told = Foreground {
            pid: 1,
            name: "vim".to_owned(),
            argv: vec!["vim".to_owned()],
            cwd: "/".to_owned(),
        };
        let mut infos = [info(Some(1), Some(told.clone())), info(None, None)];
        fill(&mut infos).await;
        assert_eq!(infos[0].foreground, Some(told));
        assert_eq!(infos[1].foreground, None);
        // This test's own process: no controlling terminal under cargo
        // (tpgid -1), or a group of its session.
        let mut mine = [info(Some(std::process::id()), None)];
        fill(&mut mine).await;
        if let Some(found) = &mine[0].foreground {
            assert_ne!(found.name, "");
        }
    }
}
