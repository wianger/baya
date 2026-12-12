//! `collie update`: replaces the host's programs (collied, acp-worker,
//! collie, collie-desktop, installed side by side) with those of the
//! newest `collie-v<version>` release, then restarts the collied service.
//! Where any of them is missing it installs them all, whatever the
//! version: a new host downloads `collie` and runs `collie update`.
//!
//! A release is trusted only through `SHA256SUMS.sig`, an Ed25519
//! signature over `SHA256SUMS` by the key built in here; every program must
//! then match its digest and report the release's version before anything
//! live is touched. No other key is ever accepted, and nothing is changed
//! on any failure before the swap; a failed swap or restart puts the old
//! programs back.
//!
//! Workers already running keep the acp-worker they started with until
//! their session ends; the old programs are left beside the new ones as
//! `<program>.<old version>.old` and removed by the next update once
//! nothing runs them.

use collie_config::status::Why;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
pub const PROGRAMS: [&str; 4] = ["collied", "acp-worker", "collie", "collie-desktop"];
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
    /// Nothing newer than this build.
    Current(Version),
    /// The programs were replaced; what the restarted service came to, or
    /// `None` without one. It may have stopped for stores the old build
    /// wrote: the new programs stay, and `collie reset-store` (the new
    /// one) deletes them.
    Installed {
        from: Version,
        to: Version,
        restarted: Option<Back>,
    },
}

/// The file a program is installed as in `dir`.
fn installed(dir: &Path, program: &str) -> PathBuf {
    dir.join(format!("{program}{}", std::env::consts::EXE_SUFFIX))
}

/// Updates the programs in `dir`, which run at version `ours`, to the
/// newest release for `platform` signed with `key` ([`KEY`]).
///
/// # Errors
/// Anything fails; what was done is undone.
pub fn update(
    outside: &impl Outside,
    dir: &Path,
    ours: Version,
    platform: &str,
    key: &[u8; 32],
) -> Result<Updated, String> {
    let Some(release) = latest(outside)? else {
        return Err(format!("no {TAG}* release is published"));
    };
    // A directory missing any of the programs is completed from the newest
    // release: that is how a new host gets them, from `collie` alone.
    let complete = PROGRAMS
        .iter()
        .all(|program| installed(dir, program).exists());
    if complete && release.version <= ours {
        return Ok(Updated::Current(ours));
    }
    let sums = fetch(outside, &release, "SHA256SUMS", SUMS_LIMIT)?;
    let signature = fetch(outside, &release, "SHA256SUMS.sig", SUMS_LIMIT)?;
    verify(&sums, &signature, key)?;
    let digests = digests(std::str::from_utf8(&sums).map_err(|_| "SHA256SUMS is not text")?)?;
    clean(dir);
    // Every program fetched, checked and staged before any is swapped.
    let mut staged = Vec::new();
    let result = (|| {
        for program in PROGRAMS {
            let name = asset(program, platform);
            let expected = digests
                .get(&name)
                .ok_or_else(|| format!("SHA256SUMS does not list {name}"))?;
            let bytes = fetch(outside, &release, &name, PROGRAM_LIMIT)?;
            if sha256(&bytes) != *expected {
                return Err(format!(
                    "{name} does not match its digest: nothing was changed"
                ));
            }
            let path = dir.join(format!("{program}.new{}", std::env::consts::EXE_SUFFIX));
            write_program(&path, &bytes)?;
            staged.push((program, path.clone()));
            let said = outside.version_of(&path)?;
            let wanted = format!("{program} {}", release.version);
            if said.trim() != wanted {
                return Err(format!(
                    "{name} says {:?}, not {wanted:?}: nothing was changed",
                    said.trim()
                ));
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        for (_, path) in &staged {
            let _ = std::fs::remove_file(path);
        }
        return Err(e);
    }
    let swapped = swap(dir, &staged, ours)?;
    let restarted = outside
        .restart(&release.version)
        .and_then(|back| match back {
            Some(Back::Stopped(Why::Failed { message })) => Err(message),
            back => Ok(back),
        });
    match restarted {
        Ok(restarted) => Ok(Updated::Installed {
            from: ours,
            to: release.version,
            restarted,
        }),
        Err(e) => {
            undo(&swapped);
            let back = outside.restart(&ours).map_or_else(
                |e| format!(", and restarting it failed too: {e}"),
                |_| String::new(),
            );
            Err(format!(
                "the new collied did not start ({e}); the old programs are back{back}"
            ))
        }
    }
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

/// One program swapped: the live file and where the old one went.
struct Swapped {
    live: PathBuf,
    old: Option<PathBuf>,
}

/// Moves each live program aside and the staged one in. A running program
/// can be moved on every platform, so this works while they run.
fn swap(dir: &Path, staged: &[(&str, PathBuf)], ours: Version) -> Result<Vec<Swapped>, String> {
    let mut done = Vec::new();
    for (program, path) in staged {
        let live = installed(dir, program);
        let old = live.exists().then(|| {
            let mut name = live.file_name().unwrap_or_default().to_owned();
            name.push(format!(".{ours}.old"));
            dir.join(name)
        });
        let moved = (|| {
            if let Some(old) = &old {
                std::fs::rename(&live, old).map_err(|e| format!("{}: {e}", live.display()))?;
            }
            std::fs::rename(path, &live).map_err(|e| {
                if let Some(old) = &old {
                    let _ = std::fs::rename(old, &live);
                }
                format!("{}: {e}", live.display())
            })
        })();
        if let Err(e) = moved {
            undo(&done);
            for (_, path) in staged {
                let _ = std::fs::remove_file(path);
            }
            return Err(format!("{e}; the old programs are back"));
        }
        done.push(Swapped { live, old });
    }
    Ok(done)
}

/// Puts the old programs back.
fn undo(swapped: &[Swapped]) {
    for one in swapped.iter().rev() {
        match &one.old {
            Some(old) => {
                let _ = std::fs::rename(old, &one.live);
            }
            None => {
                let _ = std::fs::remove_file(&one.live);
            }
        }
    }
}

/// Removes old programs earlier updates left, and stray staged ones; an
/// old program still running stays until it ends.
fn clean(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = PROGRAMS.iter().any(|program| {
            let exe = std::env::consts::EXE_SUFFIX;
            let old = name
                .strip_prefix(&format!("{program}{exe}."))
                .and_then(|rest| rest.strip_suffix(".old"))
                .and_then(Version::parse);
            old.is_some() || name == format!("{program}.new{exe}")
        });
        if ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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
