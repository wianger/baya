//! `collie screen setup --root <data dir>`: readies Sunshine on this
//! Windows computer for Collie's remote desktop (design §8). Run once as
//! administrator, again after Sunshine is reinstalled.
//!
//! 1. Sunshine's settings: its ports at `SUNSHINE_PORT`, its web API for
//!    this computer only, the display layout left alone, the main screen
//!    captured as it is. Written first: without administrator rights it
//!    fails before anything else changes.
//! 2. Sunshine stops; its web account is set to a fresh one that collied
//!    keeps, beside a copy of Sunshine's certificate, in the data
//!    directory.
//! 3. Sunshine's firewall rules let in the Tailnet only.
//! 4. Sunshine starts, and setup waits until it answers with the account.
//!
//! A step that fails while Sunshine is stopped starts it again, if it ran
//! before: setup never leaves the streamer down.

use std::io::Write;
use std::path::Path;

/// Sunshine's install directory.
#[cfg(windows)]
const SUNSHINE: &str = r"C:\Program Files\Sunshine";

/// What setup does, step by step, on `out`.
///
/// # Errors
/// A step failed, and why; the steps before it stay done.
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
            "Sunshine's ports start at {SUNSHINE_PORT}; its web page is for this computer only; it streams the main screen and leaves the display layout alone"
        ),
    );

    let was_running = stop_service()?;
    step(out, "Sunshine stopped");

    let files = Files::new(root);
    if let Err(e) = while_stopped(sunshine, &files, out) {
        if !was_running {
            return Err(e);
        }
        return Err(match start_service() {
            Ok(()) => format!("{e}; Sunshine runs again as it did"),
            Err(again) => {
                format!("{e}; Sunshine stays stopped, as starting it again failed: {again}")
            }
        });
    }

    start_service()?;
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
        "Sunshine answers with Collie's account: the remote desktop is ready",
    );
    Ok(())
}

/// What setup changes while Sunshine is stopped: its web account, and its
/// firewall rules.
#[cfg(windows)]
fn while_stopped(
    sunshine: &Path,
    files: &screen_sunshine::Files,
    out: &mut impl Write,
) -> Result<(), String> {
    web_account(sunshine, files)?;
    step(
        out,
        &format!(
            "Sunshine's web account is Collie's, kept in {}",
            files.dir().display()
        ),
    );
    tailnet_only()?;
    step(out, "Sunshine is let in from the Tailnet only");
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

/// Stops Sunshine's service, waiting for it: whether it was running.
#[cfg(windows)]
fn stop_service() -> Result<bool, String> {
    match net("stop") {
        Ok(()) => Ok(true),
        // NET HELPMSG 3521: the service is not started.
        Err(text) if text.contains("3521") => Ok(false),
        Err(text) => Err(format!("net stop SunshineService: {text}")),
    }
}

/// Starts Sunshine's service, waiting for it.
#[cfg(windows)]
fn start_service() -> Result<(), String> {
    net("start").map_err(|text| format!("net start SunshineService: {text}"))
}

/// `net <verb> SunshineService`, which waits for the service: what it
/// said, if it failed.
#[cfg(windows)]
fn net(verb: &str) -> Result<(), String> {
    let output = std::process::Command::new("net")
        .args([verb, "SunshineService"])
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    Err(text.trim().to_owned())
}
