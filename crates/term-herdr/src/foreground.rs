//! What runs in a terminal's foreground: hc's word for it, or on Linux,
//! when hc has none for a live terminal (it gives up on a process whose
//! working directory it cannot read, as sandboxed agents make theirs),
//! the terminal's foreground process group read from `/proc`: its leader,
//! or once the leader has gone, the newest member left.

use core_ports::Foreground;

/// The foreground of a terminal whose program is `root` (while it runs),
/// as hc `told` it.
pub(crate) fn of(told: Option<Foreground>, root: Option<u32>) -> Option<Foreground> {
    told.or_else(|| root.and_then(from_proc))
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
        std::fs::read_dir("/proc")
            .ok()?
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| Some((pid, stat(pid)?)))
            .filter(|(_, s)| member(s))
            .max_by_key(|(pid, s)| (s.started, *pid))?
            .0
    };
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let argv = std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()?
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
        .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
    Some(Foreground {
        pid,
        name: name.trim_end().to_owned(),
        argv,
        cwd,
    })
}

#[cfg(not(target_os = "linux"))]
fn from_proc(_: u32) -> Option<Foreground> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn hcs_word_wins_and_proc_reads_a_live_group() {
        let told = Foreground {
            pid: 1,
            name: "vim".to_owned(),
            argv: vec!["vim".to_owned()],
            cwd: "/".to_owned(),
        };
        assert_eq!(of(Some(told.clone()), Some(1)), Some(told));
        assert_eq!(of(None, None), None);
        // This test's own process: no controlling terminal under cargo
        // (tpgid -1), or a group of its session.
        let me = std::process::id();
        if let Some(found) = of(None, Some(me)) {
            assert_ne!(found.name, "");
        }
    }
}
