//! What runs in a terminal's foreground: hc's word for it, or on Linux,
//! when hc has none for a live terminal (it gives up on a process whose
//! working directory it cannot read, as sandboxed agents make theirs),
//! the terminal's foreground process group read from `/proc`.

use core_ports::Foreground;

/// The foreground of a terminal whose program is `root` (while it runs),
/// as hc `told` it.
pub(crate) fn of(told: Option<Foreground>, root: Option<u32>) -> Option<Foreground> {
    told.or_else(|| root.and_then(from_proc))
}

#[cfg(target_os = "linux")]
fn from_proc(root: u32) -> Option<Foreground> {
    // After the name in parentheses: state, ppid, pgrp, session, tty, tpgid.
    let stat = |pid: u32| -> Option<Vec<i64>> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &text[text.rfind(')')? + 1..];
        rest.split_whitespace()
            .skip(1)
            .take(5)
            .map(|v| v.parse().ok())
            .collect()
    };
    let at_root = stat(root)?;
    let leader = u32::try_from(*at_root.get(4)?).ok().filter(|p| *p > 0)?;
    // The group must be of the same terminal session as the root.
    let at_leader = stat(leader)?;
    if at_leader.get(2) != at_root.get(2) {
        return None;
    }
    let name = std::fs::read_to_string(format!("/proc/{leader}/comm")).ok()?;
    let argv = std::fs::read(format!("/proc/{leader}/cmdline"))
        .ok()?
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let cwd = std::fs::read_link(format!("/proc/{leader}/cwd"))
        .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
    Some(Foreground {
        pid: leader,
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
