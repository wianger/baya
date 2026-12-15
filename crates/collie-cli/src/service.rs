//! `collie service install|uninstall|start|stop|status|logs`: collied
//! started at login
//! for this user, without administrator rights, and started again when it
//! crashes. Linux: a systemd user unit. Windows: a per-user scheduled task
//! that runs it in a headless console (no window at login, none flashing
//! for the agents' tools), its lines going to `<root>/logs/collied.log`.
//!
//! Stopping or restarting the service touches collied alone: the workers
//! and their agents keep running and are found again (design §6).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The systemd unit and the scheduled task.
pub const NAME: &str = "collied";

/// What the service runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// The collied program, installed beside `collie`.
    pub collied: PathBuf,
    /// The data directory, absolute.
    pub root: PathBuf,
    /// `PATH` for collied, so it and its workers find the agents and hc.
    pub path: OsString,
}

impl Service {
    /// The service for `root`, running the installation's collied (its
    /// launcher, which runs the version installed) with the `PATH` this
    /// command runs with.
    ///
    /// # Errors
    /// collied is not installed, or `root` cannot be made absolute.
    pub fn here(root: &Path) -> Result<Self, String> {
        let collied = crate::programs_dir()?.join(collie_config::install::exe("collied"));
        if !collied.is_file() {
            return Err(format!(
                "{} is missing: run collie update first",
                collied.display()
            ));
        }
        let root = std::path::absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Ok(Self {
            collied,
            root,
            path: if cfg!(target_os = "linux") {
                lasting(&path, runtime.as_deref())
            } else {
                path
            },
        })
    }

    /// The log the Windows service writes.
    #[must_use]
    pub fn log(&self) -> PathBuf {
        self.root.join("logs").join("collied.log")
    }
}

/// Whether `a` and `b` name one directory (on Windows, whatever the
/// case).
#[must_use]
pub fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::path::absolute(a), std::path::absolute(b)) {
        (Ok(a), Ok(b)) if cfg!(windows) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The systemd user unit.
#[must_use]
pub fn unit(service: &Service) -> String {
    let exec = [
        service.collied.as_os_str(),
        "--root".as_ref(),
        service.root.as_os_str(),
    ]
    .map(|word| systemd_quote(&word.to_string_lossy()))
    .join(" ");
    let path = systemd_quote(&format!("PATH={}", service.path.to_string_lossy()));
    // Also how `collie` finds the data directory again, as on Windows.
    let dir = service.root.to_string_lossy().replace('%', "%%");
    format!(
        "[Unit]
Description=Collie host daemon
After=network-online.target
Wants=network-online.target

[Service]
ExecStart={exec}
WorkingDirectory={dir}
Environment={path}
Restart=on-failure
RestartSec=5
# Stores another build wrote: starting again changes nothing until
# `collie reset-store`, which starts it.
RestartPreventExitStatus={stale}
# Workers and their agents outlive collied: stopping or restarting it
# must not take the rest of its cgroup along.
KillMode=process

[Install]
WantedBy=default.target
",
        stale = collie_config::status::STALE_EXIT
    )
}

/// `path` for a service that outlives this login: an entry inside the
/// session's `runtime` directory (`/run/user/<uid>`) ends with the session,
/// so it is replaced by where its link out of that directory points. fnm,
/// for one, puts each shell's Node in such a link, to the user's default.
#[must_use]
pub fn lasting(path: &OsStr, runtime: Option<&Path>) -> OsString {
    let Some(runtime) = runtime.filter(|r| !r.as_os_str().is_empty()) else {
        return path.to_owned();
    };
    let entries = std::env::split_paths(path).map(|entry| {
        if !entry.starts_with(runtime) {
            return entry;
        }
        // The deepest link on the way that leads out, followed once.
        entry
            .ancestors()
            .filter(|dir| dir.starts_with(runtime) && *dir != runtime)
            .find_map(|dir| {
                let target = std::fs::read_link(dir).ok()?;
                let target = dir.parent()?.join(target);
                let rest = entry.strip_prefix(dir).ok()?;
                (!target.starts_with(runtime)).then(|| target.join(rest))
            })
            .unwrap_or(entry)
    });
    std::env::join_paths(entries).unwrap_or_else(|_| path.to_owned())
}

/// The `PATH` a unit written by [`unit`] gives collied.
#[must_use]
pub fn unit_env_path(unit: &str) -> Option<OsString> {
    let quoted = unit
        .lines()
        .find_map(|line| line.strip_prefix("Environment=\"PATH="))?;
    let mut value = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => value.push(chars.next()?),
            '%' => {
                chars.next();
                value.push('%');
            }
            '"' => return Some(value.into()),
            c => value.push(c),
        }
    }
    None
}

/// The data directory a unit written by [`unit`] runs collied on.
#[must_use]
pub fn unit_root(unit: &str) -> Option<PathBuf> {
    unit.lines()
        .find_map(|line| line.strip_prefix("WorkingDirectory="))
        .map(|dir| PathBuf::from(dir.replace("%%", "%")))
}

/// The scheduled task, as Task Scheduler imports it (UTF-16 once written),
/// for `user` (`DOMAIN\name`): a task that starts at one user's logon is
/// that user's to create, where one for any logon needs an administrator.
/// Its working directory is the data directory, which is how `collie
/// service` finds it again.
#[must_use]
pub fn task_xml(service: &Service, system_root: &str, user: &str) -> String {
    let conhost = format!(
        r"{}\System32\conhost.exe",
        system_root.trim_end_matches('\\')
    );
    let args = [
        "--headless".into(),
        service.collied.display().to_string(),
        "--root".into(),
        service.root.display().to_string(),
        "--log".into(),
        service.log().display().to_string(),
    ]
    .iter()
    .map(|arg| windows_argument(arg))
    .collect::<Vec<_>>()
    .join(" ");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Collie host daemon</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{}</Command>
      <Arguments>{}</Arguments>
      <WorkingDirectory>{}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        xml(&conhost),
        xml(&args),
        xml(&service.root.display().to_string()),
        user = xml(user),
    )
}

/// One argument as Windows' command-line parsing reads it back.
#[must_use]
pub fn windows_argument(value: &str) -> String {
    if !value.is_empty() && !value.contains([' ', '\t', '\n', '"']) {
        return value.to_owned();
    }
    let mut quoted = String::from('"');
    let mut slashes = 0;
    for c in value.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        let doubled = if c == '"' { slashes * 2 + 1 } else { slashes };
        quoted.push_str(&"\\".repeat(doubled));
        quoted.push(c);
        slashes = 0;
    }
    quoted.push_str(&"\\".repeat(slashes * 2));
    quoted.push('"');
    quoted
}

/// A systemd double-quoted word; `%` starts a specifier, so it is doubled.
fn systemd_quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Runs a program to completion; its output when it fails.
fn run(program: &str, args: &[&OsStr]) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    })
    .trim()
    .to_owned();
    Err(format!("{program} failed: {said}"))
}

/// Whether a program succeeds, saying nothing.
fn succeeds(program: &str, args: &[&str]) -> bool {
    let mut command = std::process::Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.output().is_ok_and(|out| out.status.success())
}

#[cfg(target_os = "linux")]
fn unit_path() -> Result<PathBuf, String> {
    let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(config) => PathBuf::from(config),
        None => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?).join(".config"),
    };
    Ok(config
        .join("systemd")
        .join("user")
        .join(format!("{NAME}.service")))
}

/// The data directory of the installed service, if there is one.
///
/// # Errors
/// The unit cannot be read, or does not say.
#[cfg(target_os = "linux")]
pub fn installed_root() -> Result<Option<PathBuf>, String> {
    let path = unit_path()?;
    let unit = match std::fs::read_to_string(&path) {
        Ok(unit) => unit,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    unit_root(&unit).map(Some).ok_or_else(|| {
        format!(
            "{} does not say where its data is: collie service install again",
            path.display()
        )
    })
}

/// The `PATH` collied runs with as the installed service, if there is
/// one.
#[cfg(target_os = "linux")]
#[must_use]
pub fn installed_path() -> Option<OsString> {
    let unit = std::fs::read_to_string(unit_path().ok()?).ok()?;
    unit_env_path(&unit)
}

/// Starts the installed service, or stops it; what to tell the user.
///
/// # Errors
/// It is not installed, or the service manager refuses.
#[cfg(target_os = "linux")]
pub fn switch(on: bool) -> Result<String, String> {
    let name = format!("{NAME}.service");
    if !installed()? {
        return Err(format!("{name} is not installed: collie service install"));
    }
    let verb = if on { "start" } else { "stop" };
    run(
        "systemctl",
        &["--user".as_ref(), verb.as_ref(), name.as_ref()],
    )?;
    Ok(if on {
        format!("Started {name}.")
    } else {
        format!("Stopped {name}. Its workers and their agents keep running.")
    })
}

/// Follows the service's lines until interrupted.
///
/// # Errors
/// The journal cannot be read.
#[cfg(target_os = "linux")]
pub fn logs() -> Result<(), String> {
    let name = format!("{NAME}.service");
    let status = std::process::Command::new("journalctl")
        .args(["--user", "-u", &name, "-n", "100", "-f", "-o", "cat"])
        .status()
        .map_err(|e| format!("cannot run journalctl: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("journalctl failed: {status}"))
    }
}

/// Installs and starts the service; what to tell the user.
///
/// # Errors
/// The service manager refuses.
#[cfg(target_os = "linux")]
pub fn install(service: &Service) -> Result<String, String> {
    std::fs::create_dir_all(&service.root)
        .map_err(|e| format!("{}: {e}", service.root.display()))?;
    let path = unit_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, unit(service)).map_err(|e| format!("{}: {e}", path.display()))?;
    run("systemctl", &["--user".as_ref(), "daemon-reload".as_ref()])?;
    let name = format!("{NAME}.service");
    run(
        "systemctl",
        &["--user".as_ref(), "enable".as_ref(), name.as_ref()],
    )?;
    // Started afresh: an older collied may be running.
    run(
        "systemctl",
        &["--user".as_ref(), "restart".as_ref(), name.as_ref()],
    )?;
    Ok(format!(
        "Installed {name} (a systemd user unit), started now and at login. Its lines: journalctl --user -u {NAME}\n\
         To keep it running while you are logged out: loginctl enable-linger"
    ))
}

/// Stops and removes the service; what to tell the user.
///
/// # Errors
/// The service manager refuses.
#[cfg(target_os = "linux")]
pub fn uninstall() -> Result<String, String> {
    let path = unit_path()?;
    let name = format!("{NAME}.service");
    if !path.exists() {
        return Ok(format!("{name} is not installed."));
    }
    run(
        "systemctl",
        &[
            "--user".as_ref(),
            "disable".as_ref(),
            "--now".as_ref(),
            name.as_ref(),
        ],
    )?;
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    run("systemctl", &["--user".as_ref(), "daemon-reload".as_ref()])?;
    Ok(format!(
        "Removed {name}. The workers it started keep running."
    ))
}

/// Whether the service is installed.
///
/// # Errors
/// Where its unit would be cannot be looked at.
#[cfg(target_os = "linux")]
pub fn installed() -> Result<bool, String> {
    let path = unit_path()?;
    path.try_exists()
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Starts collied again, if it is a service; whether it was.
///
/// # Errors
/// The service manager refuses.
#[cfg(target_os = "linux")]
pub fn restart() -> Result<bool, String> {
    if !installed()? {
        return Ok(false);
    }
    let name = format!("{NAME}.service");
    run(
        "systemctl",
        &["--user".as_ref(), "restart".as_ref(), name.as_ref()],
    )?;
    Ok(true)
}

/// One line on the service.
#[cfg(target_os = "linux")]
#[must_use]
pub fn status() -> String {
    let name = format!("{NAME}.service");
    match installed() {
        Ok(true) => {}
        Ok(false) => return format!("{name} is not installed."),
        Err(e) => return format!("Whether {name} is installed is unknown: {e}"),
    }
    let state = if succeeds("systemctl", &["--user", "is-active", "--quiet", &name]) {
        "running"
    } else {
        "not running"
    };
    format!("{name} is installed and {state}.")
}

#[cfg(windows)]
fn system_root() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned())
}

/// This user, `DOMAIN\name`.
#[cfg(windows)]
fn user() -> Result<String, String> {
    let name = std::env::var("USERNAME").map_err(|_| "USERNAME is not set")?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{name}"),
        _ => name,
    })
}

/// The data directory of the installed service, if there is one.
///
/// # Errors
/// The task does not say.
#[cfg(windows)]
pub fn installed_root() -> Result<Option<PathBuf>, String> {
    if !installed()? {
        return Ok(None);
    }
    task_root().map(Some)
}

/// The `PATH` collied runs with as the installed service, if there is
/// one: the user's, as at login.
#[cfg(windows)]
#[must_use]
pub fn installed_path() -> Option<OsString> {
    installed().ok()?.then(login_path)
}

/// The `PATH` a program started at login gets, as Windows keeps it: the
/// system's, then the user's, their variables expanded. Not this shell's,
/// which may have changed since.
#[cfg(windows)]
fn login_path() -> OsString {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let system = registry_string(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        "Path",
    );
    let user = registry_string(HKEY_CURRENT_USER, "Environment", "Path");
    let mut path = OsString::new();
    for part in [system, user].into_iter().flatten() {
        if !path.is_empty() {
            path.push(";");
        }
        path.push(part);
    }
    path
}

/// A string value from the registry, `%VARIABLES%` expanded.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "reading the registry has no safe wrapper in our dependencies"
)]
fn registry_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let (key, value) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    // Expanding can need more than a first answer says: asked again larger.
    let mut buffer = vec![0u16; 2048];
    loop {
        let mut bytes = u32::try_from(buffer.len() * 2).ok()?;
        // SAFETY: the names are NUL-terminated; `buffer` holds `bytes`
        // bytes, as the call is told.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &raw mut bytes,
            )
        };
        match status {
            0 => {
                buffer.truncate((bytes as usize) / 2);
                break;
            }
            ERROR_MORE_DATA if buffer.len() < 1 << 20 => {
                let wanted = (bytes as usize).div_ceil(2).max(buffer.len() * 2);
                buffer = vec![0u16; wanted];
            }
            _ => return None,
        }
    }
    while buffer.last() == Some(&0) {
        buffer.pop();
    }
    Some(OsString::from_wide(&buffer))
}

/// Starts the installed service, or stops it; what to tell the user.
///
/// # Errors
/// It is not installed, Task Scheduler refuses, or collied does not stop.
#[cfg(windows)]
pub fn switch(on: bool) -> Result<String, String> {
    if !installed()? {
        return Err(format!(
            "The {NAME} scheduled task is not installed: collie service install"
        ));
    }
    if on {
        run_quiet("schtasks.exe", &["/Run", "/TN", NAME])?;
        return Ok(format!("Started the {NAME} scheduled task."));
    }
    let root = task_root()?;
    let _ = succeeds("schtasks.exe", &["/End", "/TN", NAME]);
    stop(&root)?;
    Ok(
        "Stopped collied. Its workers and their agents keep running; it starts again at the next login."
            .to_owned(),
    )
}

/// Follows the service's lines until interrupted: the last hundred, then
/// each one as it is written.
///
/// # Errors
/// The log cannot be read.
#[cfg(windows)]
pub fn logs() -> Result<(), String> {
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    let root = task_root()?;
    let path = root.join("logs").join("collied.log");
    let mut out = std::io::stdout();
    let mut at = {
        let text = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let lines: Vec<&[u8]> = text.split_inclusive(|b| *b == b'\n').collect();
        for line in &lines[lines.len().saturating_sub(100)..] {
            let _ = out.write_all(line);
        }
        text.len() as u64
    };
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let Ok(mut file) = std::fs::File::open(&path) else {
            continue;
        };
        let len = file.metadata().map_or(0, |m| m.len());
        // Set aside when collied started again: read the new one whole.
        if len < at {
            at = 0;
        }
        if len == at || file.seek(SeekFrom::Start(at)).is_err() {
            continue;
        }
        let mut more = Vec::new();
        if file.read_to_end(&mut more).is_ok() {
            at += more.len() as u64;
            let _ = out.write_all(&more);
            let _ = out.flush();
        }
    }
}

/// The data directory of the installed task: its working directory.
#[cfg(windows)]
fn task_root() -> Result<PathBuf, String> {
    let mut command = std::process::Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!(
            "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
             (Get-ScheduledTask -TaskName {NAME}).Actions[0].WorkingDirectory"
        ),
    ]);
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command
        .output()
        .map_err(|e| format!("cannot run powershell.exe: {e}"))?;
    let root = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || root.is_empty() {
        return Err(format!(
            "the {NAME} scheduled task does not say where its data is"
        ));
    }
    Ok(PathBuf::from(root))
}

/// The image name of process `pid`, if it runs.
#[cfg(windows)]
fn image(pid: u32) -> Option<String> {
    let mut command = std::process::Command::new("tasklist.exe");
    command.args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]);
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let out = command.output().ok()?;
    // "collied.exe","1234",...
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next()?.split(',').next()?.trim_matches('"');
    first
        .to_ascii_lowercase()
        .ends_with(".exe")
        .then(|| first.to_owned())
}

/// Ends the collied holding `root`, and waits until it let go. The task's
/// own process is the console collied runs in, which ending the task
/// stops while collied runs on; so collied is ended itself, once it is
/// sure to be collied. Its workers run on.
#[cfg(windows)]
fn stop(root: &Path) -> Result<(), String> {
    let run = root.join("run");
    let Some(holder) = ipc_local::presence::RootLock::holder(&run).map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if holder.program != "collied" {
        return Err(format!(
            "{} holds {} (pid {}), not collied: try again once it is done",
            holder.program,
            root.display(),
            holder.pid
        ));
    }
    if image(holder.pid).is_some_and(|name| name.eq_ignore_ascii_case("collied.exe")) {
        run_quiet("taskkill.exe", &["/PID", &holder.pid.to_string(), "/F"])?;
    }
    for _ in 0..100 {
        if ipc_local::presence::RootLock::holder(&run)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(format!("collied (pid {}) did not stop", holder.pid))
}

#[cfg(windows)]
fn run_quiet(program: &str, args: &[&str]) -> Result<(), String> {
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    run(program, &args)
}

/// Installs and starts the service; what to tell the user.
///
/// # Errors
/// Task Scheduler refuses.
#[cfg(windows)]
pub fn install(service: &Service) -> Result<String, String> {
    // Where it runs and writes is made before anything running is stopped:
    // a directory that cannot be made leaves the installed task as it was.
    let logs = service.root.join("logs");
    std::fs::create_dir_all(&logs).map_err(|e| format!("{}: {e}", logs.display()))?;
    // Another data directory's collied stops first.
    if installed()? {
        stop(&task_root()?)?;
    }
    let xml = task_xml(service, &system_root(), &user()?);
    // Task Scheduler reads UTF-16 with a byte-order mark: any path works.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    let file = std::env::temp_dir().join(format!("collied-task-{}.xml", std::process::id()));
    std::fs::write(&file, bytes).map_err(|e| format!("{}: {e}", file.display()))?;
    let created = run(
        "schtasks.exe",
        &[
            "/Create".as_ref(),
            "/TN".as_ref(),
            NAME.as_ref(),
            "/XML".as_ref(),
            file.as_os_str(),
            "/F".as_ref(),
        ],
    );
    let _ = std::fs::remove_file(&file);
    created?;
    restart()?;
    Ok(format!(
        "Installed the {NAME} scheduled task: started now, at login and again \
         after a crash. Its lines: {}",
        service.log().display()
    ))
}

/// Stops and removes the service; what to tell the user.
///
/// # Errors
/// Task Scheduler refuses.
#[cfg(windows)]
pub fn uninstall() -> Result<String, String> {
    if !installed()? {
        return Ok(format!("The {NAME} scheduled task is not installed."));
    }
    let root = task_root()?;
    let _ = succeeds("schtasks.exe", &["/End", "/TN", NAME]);
    stop(&root)?;
    run_quiet("schtasks.exe", &["/Delete", "/TN", NAME, "/F"])?;
    Ok(format!(
        "Removed the {NAME} scheduled task. The workers it started keep running."
    ))
}

/// Whether the service is installed: Task Scheduler lists this user's
/// tasks, and the task is among them or not. A failure to ask is not "no":
/// a scheduler that does not answer says nothing of the task.
///
/// # Errors
/// Task Scheduler does not answer.
#[cfg(windows)]
pub fn installed() -> Result<bool, String> {
    let listed = output("schtasks.exe", &["/Query", "/FO", "CSV", "/NH"])?;
    Ok(listed_task(&listed, NAME))
}

/// Whether `schtasks /Query /FO CSV /NH` lists the task `name` at the root
/// of the task folders.
#[cfg(any(windows, test))]
fn listed_task(listed: &str, name: &str) -> bool {
    let wanted = format!("\\{name}");
    listed.lines().any(|line| {
        line.split(',')
            .next()
            .is_some_and(|field| field.trim().trim_matches('"').eq_ignore_ascii_case(&wanted))
    })
}

/// Runs a program to completion; what it wrote, or what it said failing.
#[cfg(windows)]
fn output(program: &str, args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    })
    .trim()
    .to_owned();
    Err(format!("{program} failed: {said}"))
}

/// Starts collied again, if it is a service; whether it was.
///
/// # Errors
/// Task Scheduler refuses, or collied does not stop.
#[cfg(windows)]
pub fn restart() -> Result<bool, String> {
    if !installed()? {
        return Ok(false);
    }
    let root = task_root()?;
    // Not running is fine: /End then has nothing to end.
    let _ = succeeds("schtasks.exe", &["/End", "/TN", NAME]);
    stop(&root)?;
    run_quiet("schtasks.exe", &["/Run", "/TN", NAME])?;
    Ok(true)
}

/// One line on the service.
#[cfg(windows)]
#[must_use]
pub fn status() -> String {
    match installed() {
        Ok(true) => {}
        Ok(false) => return format!("The {NAME} scheduled task is not installed."),
        Err(e) => return format!("Whether the {NAME} scheduled task is installed is unknown: {e}"),
    }
    let running = task_root()
        .ok()
        .and_then(|root| {
            ipc_local::presence::RootLock::holder(&root.join("run"))
                .ok()
                .flatten()
        })
        .filter(|holder| holder.program == "collied");
    match running {
        Some(holder) => format!(
            "The {NAME} scheduled task is installed; collied runs (pid {}).",
            holder.pid
        ),
        None => format!("The {NAME} scheduled task is installed; collied is not running."),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("collie runs on Linux and Windows hosts");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_listed_by_its_own_name_at_the_root() {
        let listed =
            "\"\\collied\",\"N/A\",\"Running\"\r\n\"\\Other\\collied\",\"N/A\",\"Ready\"\r\n";
        assert!(listed_task(listed, "collied"));
        assert!(listed_task("\"\\COLLIED\",\"N/A\",\"Ready\"", "collied"));
        assert!(!listed_task(
            "\"\\Other\\collied\",\"N/A\",\"Ready\"",
            "collied"
        ));
        assert!(!listed_task(
            "\"\\collied-old\",\"N/A\",\"Ready\"",
            "collied"
        ));
        assert!(!listed_task("", "collied"));
    }
}
