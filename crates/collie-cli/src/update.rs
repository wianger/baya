//! `collie update`: installs the newest `collie-v<version>` release's
//! programs (collied, acp-worker, collie, collie-desktop and the launcher)
//! in a version directory of their own, then switches the host to them
//! (design §7; the layout is [`collie_config::install`]'s). A new host
//! downloads `collie` alone and runs `collie update` beside it.
//!
//! A release is trusted only through `SHA256SUMS.sig`, an Ed25519
//! signature over `SHA256SUMS` by the key built in here; every program must
//! then match its digest and report the release's version before its
//! directory is put in place. No other key is ever accepted.
//!
//! The new version is on trial until collied comes up on it: the service
//! is restarted on it while `collie` itself stays the old one, which
//! decides. If collied does not come up, the old version runs again; if
//! this command is stopped first, the next `collie update` decides. Old
//! versions are removed once no process runs them: running sessions keep
//! their worker, and its programs, until they end.

use collie_config::install::{self, Active, LAUNCHED, LAUNCHER, Pin};
use collie_config::status::Why;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use base64::Engine as _;

use crate::ready::Back;

/// The release listing: this repository's.
pub const RELEASES: &str = "https://api.github.com/repos/wianger/baya/releases";
/// Every download starts here; GitHub redirects it to its storage.
pub const DOWNLOADS: &str = "https://github.com/wianger/baya/releases/download/";
/// Releases of the host's programs (and the phone's app) are tagged so.
pub const TAG: &str = "collie-v";
/// The Ed25519 key that signs `SHA256SUMS`.
pub const KEY: [u8; 32] = [
    0x5d, 0x63, 0x40, 0xe1, 0x84, 0x73, 0x08, 0x9a, 0xe6, 0xf8, 0x5b, 0x07, 0x0f, 0x68, 0x1f, 0x44,
    0x74, 0x54, 0x1e, 0x9f, 0x16, 0x48, 0x7c, 0x36, 0x0d, 0xd2, 0xf1, 0x77, 0xc3, 0x4d, 0x5e, 0x09,
];
/// The programs a release carries for a host.
pub const PROGRAMS: [&str; 5] = install::PROGRAMS;
/// The most a listing page may be.
const LISTING_LIMIT: u64 = 8 << 20;
/// The most a program may be.
const PROGRAM_LIMIT: u64 = 256 << 20;
/// The most `SHA256SUMS` and its signature may be.
const SUMS_LIMIT: u64 = 64 << 10;
/// Pages of the listing looked through for a release.
const PAGES: u32 = 5;

/// A release version, `x.y.z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|p| {
            // No signs, no leading zeros, no empty parts.
            if p.is_empty()
                || (p.len() > 1 && p.starts_with('0'))
                || !p.bytes().all(|b| b.is_ascii_digit())
            {
                None
            } else {
                p.parse().ok()
            }
        });
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    /// This build's version.
    ///
    /// # Panics
    /// Never: the workspace version is checked by a test.
    #[must_use]
    pub fn ours() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the workspace version is x.y.z")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// A published release: its version and download URL per asset name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub assets: BTreeMap<String, String>,
}

/// The newest published `collie-v*` release in a page of GitHub's
/// listing; drafts and pre-releases are not offered.
#[must_use]
pub fn newest(listing: &serde_json::Value) -> Option<Release> {
    listing
        .as_array()?
        .iter()
        .filter(|r| r["draft"] == false && r["prerelease"] == false)
        .filter_map(|r| {
            let version = Version::parse(r["tag_name"].as_str()?.strip_prefix(TAG)?)?;
            let assets = r["assets"]
                .as_array()?
                .iter()
                .filter_map(|a| {
                    Some((
                        a["name"].as_str()?.to_owned(),
                        a["browser_download_url"].as_str()?.to_owned(),
                    ))
                })
                .collect();
            Some(Release { version, assets })
        })
        .max_by_key(|r| r.version)
}

/// The platform part of asset names, for the platform this was built for.
#[must_use]
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        _ => None,
    }
}

/// A program's asset name: `collied-linux-x86_64`, `collie-windows-x86_64.exe`.
#[must_use]
pub fn asset(program: &str, platform: &str) -> String {
    let exe = if platform.starts_with("windows") {
        ".exe"
    } else {
        ""
    };
    format!("{program}-{platform}{exe}")
}

/// `SHA256SUMS` read strictly: each line a lowercase hex digest, two
/// spaces (or a space and `*`), and a name; any other line is an error.
///
/// # Errors
/// A malformed line, or a name listed twice.
pub fn digests(sums: &str) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    for line in sums.lines().filter(|l| !l.is_empty()) {
        let (digest, name) = line
            .split_once("  ")
            .or_else(|| line.split_once(" *"))
            .ok_or_else(|| format!("SHA256SUMS has a malformed line: {line:?}"))?;
        let hex = digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex || name.is_empty() || name.contains(['/', '\\']) {
            return Err(format!("SHA256SUMS has a malformed line: {line:?}"));
        }
        if found.insert(name.to_owned(), digest.to_owned()).is_some() {
            return Err(format!("SHA256SUMS lists {name} twice"));
        }
    }
    Ok(found)
}

/// Checks `SHA256SUMS.sig` (base64) over `sums` against [`KEY`].
///
/// # Errors
/// It is not a signature by that key over exactly these bytes.
pub fn verify(sums: &[u8], signature: &[u8], key: &[u8; 32]) -> Result<(), String> {
    let text = std::str::from_utf8(signature).map_err(|_| "SHA256SUMS.sig is not text")?;
    let signature = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|_| "SHA256SUMS.sig is not base64")?;
    aws_lc_rs::signature::UnparsedPublicKey::new(&aws_lc_rs::signature::ED25519, key)
        .verify(sums, &signature)
        .map_err(|_| "SHA256SUMS is not signed by the release key: nothing was changed".to_owned())
}

/// The SHA-256 of `bytes`, lowercase hex.
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    core_schema::hex::hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes).as_ref())
}

/// What an update reaches the outside through.
pub trait Outside {
    /// The body at `url`, at most `limit` bytes.
    ///
    /// # Errors
    /// It cannot be fetched, or is larger.
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String>;
    /// What the program at `path` says to `--version`.
    ///
    /// # Errors
    /// It does not run.
    fn version_of(&self, path: &Path) -> Result<String, String>;
    /// Restarts the collied service and waits for collied `version` to
    /// come back or say why it stopped; `None` without a service.
    ///
    /// # Errors
    /// The service manager refuses, or collied does not come back.
    fn restart(&self, version: &Version) -> Result<Option<Back>, String>;
}

/// The newest release, looking through the first pages of the listing.
///
/// # Errors
/// The listing cannot be fetched or read.
pub fn latest(outside: &impl Outside) -> Result<Option<Release>, String> {
    for page in 1..=PAGES {
        let body = outside.get(
            &format!("{RELEASES}?per_page=100&page={page}"),
            LISTING_LIMIT,
        )?;
        let listing: serde_json::Value =
            serde_json::from_slice(&body).map_err(|e| format!("the release listing: {e}"))?;
        if let Some(release) = newest(&listing) {
            return Ok(Some(release));
        }
        if listing.as_array().is_none_or(|all| all.len() < 100) {
            break;
        }
    }
    Ok(None)
}

/// Fetches an asset of `release`, which must be one of ours.
fn fetch(
    outside: &impl Outside,
    release: &Release,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let url = release
        .assets
        .get(name)
        .ok_or_else(|| format!("release {} has no {name}", release.version))?;
    if !url.starts_with(DOWNLOADS) {
        return Err(format!("{name} is offered from elsewhere ({url}): refused"));
    }
    outside.get(url, limit)
}

/// What an update did.
#[derive(Debug, PartialEq, Eq)]
pub enum Updated {
    /// Nothing newer than what is installed.
    Current(Version),
    /// Version `to` runs, after `from` (`None`: the first install), and
    /// what the restarted service came to, or `None` without one. It may
    /// have stopped for stores the old build wrote: the new version stays,
    /// and its `collie reset-store` deletes them.
    Installed {
        from: Option<Version>,
        to: Version,
        restarted: Option<Back>,
    },
}

/// The installation lock, held while it lasts.
#[derive(Debug)]
struct Lock(#[expect(dead_code, reason = "held for its lock")] File);

impl Lock {
    fn take(dir: &Path) -> Result<Self, String> {
        let path = dir.join(install::LOCK);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(std::fs::TryLockError::WouldBlock) => Err(format!(
                "another collie update is changing {}: try again once it is done",
                dir.display()
            )),
            Err(std::fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
        }
    }
}

fn manifest(dir: &Path) -> Result<Option<Active>, String> {
    Active::read(dir).map_err(|e| format!("{}: {e}", dir.join(install::MANIFEST).display()))
}

fn record(active: &Active, dir: &Path) -> Result<(), String> {
    active
        .write(dir)
        .map_err(|e| format!("{}: {e}", dir.join(install::MANIFEST).display()))
}

fn parsed(version: &str) -> Result<Version, String> {
    Version::parse(version)
        .ok_or_else(|| format!("{} names no version: {version:?}", install::MANIFEST))
}

/// Updates the installation in `dir` to the newest release for
/// `platform` signed with `key` ([`KEY`]); first finishes an update that
/// was stopped before it was decided.
///
/// # Errors
/// Anything fails; what runs is what ran before.
pub fn update(
    outside: &impl Outside,
    dir: &Path,
    platform: &str,
    key: &[u8; 32],
) -> Result<Updated, String> {
    let _lock = Lock::take(dir)?;
    let active = manifest(dir)?;
    if let Some(trial) = active.clone().filter(|a| !a.proven) {
        return activate(outside, dir, trial);
    }
    let Some(release) = latest(outside)? else {
        return Err(format!("no {TAG}* release is published"));
    };
    let running = active.as_ref().map(|a| parsed(&a.version)).transpose()?;
    if let Some(running) = running.filter(|v| release.version <= *v && complete(dir)) {
        return Ok(Updated::Current(running));
    }
    let sums = fetch(outside, &release, "SHA256SUMS", SUMS_LIMIT)?;
    let signature = fetch(outside, &release, "SHA256SUMS.sig", SUMS_LIMIT)?;
    verify(&sums, &signature, key)?;
    let digests = digests(std::str::from_utf8(&sums).map_err(|_| "SHA256SUMS is not text")?)?;
    let version = release.version.to_string();
    let target = install::version_dir(dir, &version);
    if !holds(&target, &digests, platform) {
        stage(outside, &release, &digests, platform, dir)?;
    }
    launchers(dir, &target, active.is_none())?;
    let previous = active.map(|a| a.version).filter(|v| *v != version);
    let trial = Active {
        version,
        previous,
        proven: false,
    };
    record(&trial, dir)?;
    activate(outside, dir, trial)
}

/// Whether the installation in `dir` has every program of the version it
/// runs, and its launchers.
fn complete(dir: &Path) -> bool {
    let Ok(Some(active)) = Active::read(dir) else {
        return false;
    };
    let version = install::version_dir(dir, &active.version);
    PROGRAMS
        .iter()
        .all(|program| version.join(install::exe(program)).is_file())
        && LAUNCHED
            .iter()
            .all(|program| dir.join(install::exe(program)).is_file())
}

/// Whether the version directory `target` holds this release's programs.
fn holds(target: &Path, digests: &BTreeMap<String, String>, platform: &str) -> bool {
    PROGRAMS.iter().all(|program| {
        let expected = digests.get(&asset(program, platform));
        std::fs::read(target.join(install::exe(program)))
            .is_ok_and(|bytes| expected == Some(&sha256(&bytes)))
    })
}

/// Fetches, checks and puts in place the version directory of `release`.
fn stage(
    outside: &impl Outside,
    release: &Release,
    digests: &BTreeMap<String, String>,
    platform: &str,
    dir: &Path,
) -> Result<(), String> {
    let version = release.version.to_string();
    let target = install::version_dir(dir, &version);
    if target.exists() {
        // Damaged (a version's programs never change): replaced, unless a
        // process still runs from it.
        let Ok(Some(free)) = Pin::unheld(&target) else {
            return Err(format!(
                "{} does not hold release {version}, and runs: stop what runs from it, then update again",
                target.display()
            ));
        };
        drop(free);
        std::fs::remove_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    }
    let partial = dir
        .join(install::VERSIONS)
        .join(format!(".{version}.partial"));
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
    }
    std::fs::create_dir_all(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
    let staged = (|| {
        for program in PROGRAMS {
            let name = asset(program, platform);
            let expected = digests
                .get(&name)
                .ok_or_else(|| format!("SHA256SUMS does not list {name}"))?;
            let bytes = fetch(outside, release, &name, PROGRAM_LIMIT)?;
            if sha256(&bytes) != *expected {
                return Err(format!(
                    "{name} does not match its digest: nothing was changed"
                ));
            }
            let path = partial.join(install::exe(program));
            write_program(&path, &bytes)?;
            let said = outside.version_of(&path)?;
            let wanted = format!("{program} {version}");
            if said.trim() != wanted {
                return Err(format!(
                    "{name} says {:?}, not {wanted:?}: nothing was changed",
                    said.trim()
                ));
            }
        }
        std::fs::rename(&partial, &target).map_err(|e| format!("{}: {e}", target.display()))
    })();
    if staged.is_err() {
        let _ = std::fs::remove_dir_all(&partial);
    }
    staged
}

/// Installs the launchers in `dir` from `target`: all of them the `first`
/// time (over the `collie` that runs this), afterwards only those missing.
/// Launchers are never replaced: there is no moment without them.
fn launchers(dir: &Path, target: &Path, first: bool) -> Result<(), String> {
    let launcher = target.join(install::exe(LAUNCHER));
    for program in LAUNCHED {
        let live = dir.join(install::exe(program));
        if !first && live.exists() {
            continue;
        }
        let staged = dir.join(format!("{}.new", install::exe(program)));
        std::fs::copy(&launcher, &staged).map_err(|e| format!("{}: {e}", staged.display()))?;
        // A running program can be moved, not replaced, on Windows.
        if live.exists() {
            let aside = dir.join(format!(
                "{}.{}.replaced",
                install::exe(program),
                std::process::id()
            ));
            std::fs::rename(&live, &aside).map_err(|e| format!("{}: {e}", live.display()))?;
        }
        std::fs::rename(&staged, &live).map_err(|e| format!("{}: {e}", live.display()))?;
    }
    Ok(())
}

/// Restarts the service on the version on `trial` and decides: kept if
/// collied comes up (or stops only for stores the old build wrote, or
/// there is no service), else the version before it runs again.
fn activate(outside: &impl Outside, dir: &Path, trial: Active) -> Result<Updated, String> {
    let to = parsed(&trial.version)?;
    let from = trial.previous.as_deref().map(parsed).transpose()?;
    let restarted = outside.restart(&to).and_then(|back| match back {
        Some(Back::Stopped(Why::Failed { message })) => Err(message),
        back => Ok(back),
    });
    let kept = Active {
        proven: true,
        ..trial
    };
    let outcome = match (restarted, from) {
        (Ok(restarted), _) => record(&kept, dir).map(|()| Updated::Installed {
            from,
            to,
            restarted,
        }),
        // Nothing to go back to: it stays, for the user to put right.
        (Err(e), None) => {
            record(&kept, dir)?;
            Err(format!("collied {to} did not start: {e}"))
        }
        (Err(e), Some(from)) => {
            let back = Active {
                version: from.to_string(),
                previous: None,
                proven: true,
            };
            record(&back, dir)?;
            let again = outside.restart(&from).map_or_else(
                |e| format!(", and restarting it failed too: {e}"),
                |_| String::new(),
            );
            Err(format!(
                "collied {to} did not start ({e}); {from} runs again{again}"
            ))
        }
    };
    clean(dir);
    outcome
}

/// Removes the versions no process runs any more, besides the one that
/// runs, and what the first launchers replaced.
fn clean(dir: &Path) {
    let Ok(Some(active)) = Active::read(dir) else {
        return;
    };
    if let Ok(entries) = std::fs::read_dir(dir.join(install::VERSIONS)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                let _ = std::fs::remove_dir_all(entry.path());
            } else if name != active.version {
                remove_version(&entry.path());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(".replaced") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Removes a version directory if no process holds its pin.
fn remove_version(path: &Path) {
    let Ok(Some(free)) = Pin::unheld(path) else {
        return;
    };
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if entry.file_name() != install::PIN {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    drop(free);
    let _ = std::fs::remove_file(path.join(install::PIN));
    let _ = std::fs::remove_dir(path);
}

/// A program written out executable.
fn write_program(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// The real outside: HTTPS through the system's trust store and proxy
/// settings, programs run directly, and the service manager.
#[derive(Debug)]
pub struct Internet {
    agent: ureq::Agent,
}

impl Internet {
    /// # Errors
    /// The system's trusted certificates cannot be read.
    pub fn new() -> Result<Self, String> {
        let found = rustls_native_certs::load_native_certs();
        if found.certs.is_empty() {
            let why = found
                .errors
                .first()
                .map_or_else(|| "none found".to_owned(), ToString::to_string);
            return Err(format!("no trusted certificates on this system: {why}"));
        }
        let roots: Vec<_> = found
            .certs
            .into_iter()
            .map(|der| ureq::tls::Certificate::from_der(der.as_ref()).to_owned())
            .collect();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::new_with_certs(&roots))
            .unversioned_rustls_crypto_provider(std::sync::Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(std::time::Duration::from_secs(300)))
            .user_agent("collie-update")
            .build()
            .into();
        Ok(Self { agent })
    }
}

impl Outside for Internet {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let mut response = self
            .agent
            .get(url)
            .header(
                "Accept",
                "application/vnd.github+json, application/octet-stream",
            )
            .call()
            .map_err(|e| format!("{url}: {e}"))?;
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| format!("{url}: {e}"))
    }

    fn version_of(&self, path: &Path) -> Result<String, String> {
        let out = std::process::Command::new(path)
            .arg("--version")
            .output()
            .map_err(|e| format!("{} does not run: {e}", path.display()))?;
        if !out.status.success() {
            return Err(format!("{} --version failed", path.display()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn restart(&self, version: &Version) -> Result<Option<Back>, String> {
        use crate::ready;
        let Some(root) = crate::service::installed_root()? else {
            return Ok(None);
        };
        let run = root.join("run");
        let before = ready::running(&run).as_ref().map(ready::which);
        let since = ready::now_millis();
        crate::service::restart()?;
        ready::wait(
            before,
            &version.to_string(),
            since,
            || ready::seen(&run),
            std::thread::sleep,
            std::time::Instant::now,
        )
        .map(Some)
    }
}
