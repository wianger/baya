//! A Collie host in WSL beside one on Windows. Under WSL's mirrored
//! networking the two share one table of ports, so whichever starts second
//! finds the host's port taken, though each listens on its own Tailscale
//! address. WSL's own answer is a port it leaves to Linux alone:
//! `ignoredPorts` under `[experimental]` in Windows' `%UserProfile%\.wslconfig`.
//! Collie never edits that file nor shuts WSL down: it says what to write.

use std::path::{Path, PathBuf};

/// What `collie doctor` says about `port` being taken here.
#[must_use]
pub(crate) fn port_taken(port: u16) -> String {
    let taken = format!("another program holds port {port}");
    match here() {
        Here::Plain => format!("{taken}: stop it, and collied takes the port by itself"),
        Here::Shared { config } => {
            let text = config
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok());
            let place = config.as_deref().map_or_else(
                || "%UserProfile%\\.wslconfig on Windows".to_owned(),
                |p| p.display().to_string(),
            );
            advice(&taken, port, text.as_deref(), &place)
        }
    }
}

/// What to say once the ports are known to be shared with WSL: `text` is
/// the `.wslconfig` at `place`, if it could be read.
fn advice(taken: &str, port: u16, text: Option<&str>, place: &str) -> String {
    let ignored = text.map_or_else(Vec::new, ignored_ports);
    if ignored.contains(&port) {
        return format!(
            "{taken}; WSL already leaves it to Linux ({place}), so something else holds it: stop it"
        );
    }
    let line = ignored
        .iter()
        .chain(std::iter::once(&port))
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let kept = if ignored.is_empty() || text.is_none() {
        String::new()
    } else {
        " (the ports there already are kept)".to_owned()
    };
    let unread = if text.is_none() {
        "; keep any ignoredPorts it lists already"
    } else {
        ""
    };
    format!(
        "{taken}: WSL's mirrored networking shares ports with Windows, so a Collie host on the \
         other side may hold it. Write ignoredPorts={line} under [experimental] in {place}{kept}{unread}, \
         then run wsl --shutdown, which ends every WSL distribution, and start both hosts again"
    )
}

/// Where this host stands towards WSL.
enum Here {
    /// Its ports are its own.
    Plain,
    /// It shares them with WSL in mirrored mode, or is that WSL;
    /// `.wslconfig` is where, if known.
    Shared { config: Option<PathBuf> },
}

#[cfg(windows)]
fn here() -> Here {
    let Some(profile) = std::env::var_os("USERPROFILE") else {
        return Here::Plain;
    };
    let config = Path::new(&profile).join(".wslconfig");
    match std::fs::read_to_string(&config) {
        Ok(text) if mirrored(&text) => Here::Shared {
            config: Some(config),
        },
        _ => Here::Plain,
    }
}

#[cfg(not(windows))]
fn here() -> Here {
    let wsl = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .is_ok_and(|r| r.to_ascii_lowercase().contains("microsoft"));
    if !wsl {
        return Here::Plain;
    }
    let mode = std::process::Command::new("wslinfo")
        .arg("--networking-mode")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .to_ascii_lowercase()
        });
    if mode.as_deref() != Some("mirrored") {
        return Here::Plain;
    }
    // Windows hands its profile over only when WSLENV says so.
    let config = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".wslconfig"))
        .filter(|p| Path::exists(p));
    Here::Shared { config }
}

/// The value of `key` in `section` of an INI text, as WSL reads one: names
/// in any case, `#` and `;` starting comments.
fn value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    let mut found = None;
    for line in text.lines() {
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name.trim().eq_ignore_ascii_case(section);
        } else if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            found = Some(v.trim());
        }
    }
    found
}

/// Whether a `.wslconfig` puts WSL in mirrored networking.
#[cfg_attr(not(windows), allow(dead_code, reason = "Windows reads the file"))]
fn mirrored(text: &str) -> bool {
    value(text, "wsl2", "networkingMode").is_some_and(|m| m.eq_ignore_ascii_case("mirrored"))
}

/// The ports a `.wslconfig` leaves to Linux.
fn ignored_ports(text: &str) -> Vec<u16> {
    value(text, "experimental", "ignoredPorts").map_or_else(Vec::new, |v| {
        v.split(',').filter_map(|p| p.trim().parse().ok()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAKEN: &str = "another program holds port 27310";

    #[test]
    fn a_wslconfig_is_read_as_wsl_reads_it() {
        let text = "# mine\n[WSL2]\nNetworkingMode = Mirrored ; comment\nmemory=8GB\n\
                    [experimental]\nignoredPorts=3000, 8080\n";
        assert!(mirrored(text));
        assert_eq!(ignored_ports(text), [3000, 8080]);
        assert!(!mirrored("[wsl2]\nnetworkingMode=nat\n"));
        assert!(!mirrored("[experimental]\nnetworkingMode=mirrored\n"));
        assert_eq!(ignored_ports("[wsl2]\nignoredPorts=1\n"), Vec::<u16>::new());
    }

    #[test]
    fn the_advice_keeps_the_ports_already_ignored() {
        let text = "[wsl2]\nnetworkingMode=mirrored\n[experimental]\nignoredPorts=3000\n";
        let said = advice(TAKEN, 27310, Some(text), "C:\\Users\\u\\.wslconfig");
        assert!(
            said.contains(
                "ignoredPorts=3000,27310 under [experimental] in C:\\Users\\u\\.wslconfig"
            ),
            "{said}"
        );
        assert!(
            said.contains("are kept") && said.contains("wsl --shutdown"),
            "{said}"
        );

        let said = advice(TAKEN, 27310, Some("[wsl2]\nnetworkingMode=mirrored\n"), "x");
        assert!(
            said.contains("ignoredPorts=27310 under") && !said.contains("kept"),
            "{said}"
        );
    }

    #[test]
    fn an_unread_wslconfig_is_named_and_its_ports_kept_by_hand() {
        let said = advice(TAKEN, 27310, None, "%UserProfile%\\.wslconfig on Windows");
        assert!(said.contains("ignoredPorts=27310"), "{said}");
        assert!(
            said.contains("keep any ignoredPorts it lists already"),
            "{said}"
        );
    }

    #[test]
    fn a_port_already_ignored_points_elsewhere() {
        let text = "[experimental]\nignoredPorts=27310\n";
        let said = advice(TAKEN, 27310, Some(text), "x");
        assert!(said.contains("something else holds it"), "{said}");
        assert!(!said.contains("wsl --shutdown"), "{said}");
    }
}
