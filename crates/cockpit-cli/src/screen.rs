//! `cockpit screen setup --root <data dir>`: readies Sunshine and the
//! Virtual Display Driver on this Windows computer for Cockpit's remote
//! desktop (design §8). Run once as administrator, again after Sunshine is
//! reinstalled.
//!
//! 1. Sunshine's settings: its ports at `SUNSHINE_PORT`, its web API for
//!    this computer only, the display layout left alone. Written first:
//!    without administrator rights it fails before anything else changes.
//! 2. Sunshine stops; its web account is set to a fresh one that cockpitd
//!    keeps, beside a copy of Sunshine's certificate, in the data
//!    directory.
//! 3. The virtual monitor goes on the desktop beside the host's screens;
//!    Sunshine starts and lists it with the id it knows it by; Sunshine
//!    stops and is set to capture it alone; the monitor goes off again.
//! 4. Sunshine's firewall rules let in the Tailnet only.
//! 5. Sunshine starts, and setup waits until it answers with the account.

use std::io::Write;
use std::path::Path;

/// Sunshine's install directory.
#[cfg(windows)]
const SUNSHINE: &str = r"C:\Program Files\Sunshine";

/// What setup does, step by step, on `out`.
///
/// # Errors
/// A step failed, and why; the steps before it stay done, except that the
/// virtual monitor is always taken off the desktop again.
#[cfg(windows)]
pub fn setup(root: &Path, out: &mut impl Write) -> Result<(), String> {
    use screen_sunshine::setup::{configured, settings};
    use screen_sunshine::{Files, SUNSHINE_PORT};

    let sunshine = Path::new(SUNSHINE);
    if !sunshine.join("sunshine.exe").exists() {
        return Err(format!(
            "Sunshine is not installed at {SUNSHINE} (winget install LizardByte.Sunshine)"
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let conf = sunshine.join("config").join("sunshine.conf");

    let old = match std::fs::read_to_string(&conf) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", conf.display())),
    };
    write_conf(&conf, &configured(&old, &settings()))?;
    step(
        out,
        &format!(
            "Sunshine's ports start at {SUNSHINE_PORT}; its web page is for this computer only; it leaves the display layout alone"
        ),
    );

    service(&["stop", "SunshineService"], true)?;
    step(out, "Sunshine stopped");

    let files = Files::new(root);
    web_account(sunshine, &files)?;
    step(
        out,
        &format!(
            "Sunshine's web account is Cockpit's, kept in {}",
            files.dir().display()
        ),
    );

    let id = capture_virtual_monitor(&runtime, sunshine, out)?;
    step(
        out,
        &format!(
            "Sunshine captures the virtual monitor ({id}) alone; it is off the desktop until a phone wants it"
        ),
    );

    tailnet_only()?;
    step(out, "Sunshine is let in from the Tailnet only");

    service(&["start", "SunshineService"], false)?;
    step(
        out,
        "Sunshine started; waiting for it to answer (it tries its encoders first, minutes at most)",
    );
    runtime
        .block_on(screen_sunshine::setup::ready(
            &files,
            SUNSHINE_PORT,
            std::time::Duration::from_secs(600),
        ))
        .map_err(|e| format!("Sunshine did not come up: {e}"))?;
    step(
        out,
        "Sunshine answers with Cockpit's account: the remote desktop is ready",
    );
    Ok(())
}

/// Sets Sunshine's web account to a fresh one and leaves it, with a copy
/// of Sunshine's certificate, in `files`. Sunshine is stopped.
#[cfg(windows)]
fn web_account(sunshine: &Path, files: &screen_sunshine::Files) -> Result<(), String> {
    let account = screen_sunshine::Account::generate().map_err(|e| e.to_string())?;
    run(
        &sunshine.join("sunshine.exe"),
        &["--creds", &account.username, &account.password],
        "setting Sunshine's web account",
    )?;
    std::fs::create_dir_all(files.dir()).map_err(|e| format!("{}: {e}", files.dir().display()))?;
    let cert = sunshine
        .join("config")
        .join("credentials")
        .join("cacert.pem");
    std::fs::copy(&cert, files.cert()).map_err(|e| format!("{}: {e}", cert.display()))?;
    files.write_account(&account).map_err(|e| e.to_string())
}

/// Puts the virtual monitor on the desktop, has Sunshine (stopped, and
/// stopped again after) list it, sets Sunshine to capture it alone, and
/// takes it off the desktop again whatever happened. Its id in Sunshine.
#[cfg(windows)]
fn capture_virtual_monitor(
    runtime: &tokio::runtime::Runtime,
    sunshine: &Path,
    out: &mut impl Write,
) -> Result<String, String> {
    use core_ports::{ScreenRequest, VirtualScreen as _};

    let vdd = screen_vdd::Vdd::new();
    let shown = runtime.block_on(vdd.show(ScreenRequest {
        width: 1920,
        height: 1080,
        fps: 60,
    }));
    shown.map_err(|e| {
        format!(
            "the Virtual Display Driver: {e} (install and enable it with VDD Control: winget install VirtualDrivers.Virtual-Display-Driver)"
        )
    })?;
    step(
        out,
        "the virtual monitor is on the desktop, beside this computer's screens",
    );
    let found = listed_and_captured(sunshine);
    let hidden = runtime.block_on(vdd.hide());
    let id = found?;
    hidden.map_err(|e| format!("taking the virtual monitor off the desktop: {e}"))?;
    Ok(id)
}

/// Starts Sunshine until it lists the virtual monitor, stops it, and sets
/// it to capture that monitor alone.
#[cfg(windows)]
fn listed_and_captured(sunshine: &Path) -> Result<String, String> {
    use screen_sunshine::setup::{capturing, configured, display_id, settings};

    let config = sunshine.join("config");
    let log = config.join("sunshine.log");
    match std::fs::remove_file(&log) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("{}: {e}", log.display()));
        }
        _ => {}
    }
    service(&["start", "SunshineService"], false)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let id = loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if let Some(id) = display_id(&text, "MTT") {
            break id;
        }
        if std::time::Instant::now() >= deadline {
            let _ = service(&["stop", "SunshineService"], true);
            return Err("Sunshine did not list the virtual monitor".to_owned());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    service(&["stop", "SunshineService"], true)?;
    let conf = config.join("sunshine.conf");
    let now = std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    let mut all = settings();
    all.push(capturing(&id));
    write_conf(&conf, &configured(&now, &all))?;
    Ok(id)
}

/// Narrows Sunshine's two firewall rules to the Tailnet's addresses.
#[cfg(windows)]
fn tailnet_only() -> Result<(), String> {
    let remote = format!("remoteip={}", screen_sunshine::setup::TAILNET_RANGES);
    run(
        Path::new("netsh"),
        &[
            "advfirewall",
            "firewall",
            "set",
            "rule",
            "name=Sunshine",
            "new",
            &remote,
        ],
        "narrowing Sunshine's firewall rules (reinstall Sunshine to bring them back)",
    )
}

#[cfg(windows)]
fn write_conf(conf: &Path, text: &str) -> Result<(), String> {
    std::fs::write(conf, text).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            "run this as administrator: Sunshine's settings are Windows' to guard".to_owned()
        } else {
            format!("{}: {e}", conf.display())
        }
    })
}

/// The remote desktop is Windows' alone.
///
/// # Errors
/// Always, on this system.
#[cfg(not(windows))]
pub fn setup(_root: &Path, _out: &mut impl Write) -> Result<(), String> {
    Err(
        "the remote desktop needs a Windows host (Sunshine and the Virtual Display Driver)"
            .to_owned(),
    )
}

#[cfg(windows)]
fn step(out: &mut impl Write, text: &str) {
    let _ = writeln!(out, "- {text}");
    let _ = out.flush();
}

#[cfg(windows)]
fn run(program: &Path, args: &[&str], what: &str) -> Result<(), String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{what}: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what}: {} {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// `net stop` / `net start`, which wait for the service. Stopping one
/// that is not running is no failure when `stopping`.
#[cfg(windows)]
fn service(args: &[&str], stopping: bool) -> Result<(), String> {
    let output = std::process::Command::new("net")
        .args(args)
        .output()
        .map_err(|e| format!("net {}: {e}", args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    // NET HELPMSG 3521: the service is not started.
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    if stopping && text.contains("3521") {
        return Ok(());
    }
    Err(format!("net {}: {}", args.join(" "), text.trim()))
}
