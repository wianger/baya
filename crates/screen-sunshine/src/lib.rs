//! [`ScreenBackend`] over Sunshine (design §8).
//!
//! - Sunshine streams the host's main screen as it is; the phone's
//!   Moonlight core speaks to it directly over the Tailnet. Collie only
//!   drives its web API on this computer, over TLS pinned to Sunshine's
//!   own certificate, and never changes the host's screens.
//! - Starting says the main screen's size, so the phone streams it at its
//!   shape; stopping ends Sunshine's stream.
//! - `collie screen setup`, run once as administrator, moves Sunshine to
//!   [`SUNSHINE_PORT`], sets its web account and leaves the account and
//!   Sunshine's certificate in the host's data directory
//!   ([`Files`]). Nothing here changes Sunshine's configuration.

mod api;
mod display;
mod http;
pub mod setup;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use core_ports::{PortError, PortResult, Screen, ScreenBackend, ScreenPairing};
use core_schema::ids::DeviceId;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;

pub use api::Account;
pub use display::Display;
#[cfg(windows)]
pub use display::MainScreen;

/// Sunshine's base port (its `port` setting): HTTP here, HTTPS 5 below,
/// the web API 1 above, RTSP 21 above, video, control and audio over UDP
/// 9 to 11 above. Away from the ports Windows hands out on its own and
/// from the range WSL keeps for itself (44620–48715 on one machine),
/// where Sunshine's default 47989 lies.
pub const SUNSHINE_PORT: u16 = 27_340;

/// Sunshine's web API, on this computer only.
#[must_use]
pub const fn web_port(base: u16) -> u16 {
    base + 1
}

/// How long a phone's pairing request has to reach Sunshine.
const PAIRING_WAIT: Duration = Duration::from_secs(20);
const PAIRING_POLL: Duration = Duration::from_millis(250);
/// How long a pairing waits for the last one to finish changing Sunshine.
const CHANGING_WAIT: Duration = Duration::from_secs(45);
/// The most bytes in the name Sunshine keeps a client under.
const MAX_NAME: usize = 128;

/// What `collie screen setup` leaves in the host's data directory.
#[derive(Clone, Debug)]
pub struct Files {
    dir: PathBuf,
}

impl Files {
    /// The files under the host's data directory `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            dir: root.join("screen"),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Sunshine's certificate, PEM.
    #[must_use]
    pub fn cert(&self) -> PathBuf {
        self.dir.join("sunshine.pem")
    }

    /// Collie's web account on Sunshine.
    #[must_use]
    pub fn account(&self) -> PathBuf {
        self.dir.join("sunshine.toml")
    }

    /// # Errors
    /// Not set up, or the file is not an account.
    pub fn read_account(&self) -> PortResult<Account> {
        let text = std::fs::read_to_string(self.account()).map_err(|e| not_set_up(&e))?;
        toml::from_str(&text)
            .map_err(|e| PortError::Corrupt(format!("{}: {e}", self.account().display())))
    }

    /// Keeps `account`, readable by this user only where the system has
    /// such modes (on Windows the data directory's own access applies).
    ///
    /// # Errors
    /// The directory or the file cannot be written.
    pub fn write_account(&self, account: &Account) -> PortResult<()> {
        let text = toml::to_string(account).map_err(|e| PortError::Io(e.to_string()))?;
        std::fs::create_dir_all(&self.dir).map_err(|e| PortError::Io(e.to_string()))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(self.account())
            .map_err(|e| PortError::Io(format!("{}: {e}", self.account().display())))?;
        std::io::Write::write_all(&mut file, text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| PortError::Io(format!("{}: {e}", self.account().display())))
    }

    /// # Errors
    /// Not set up, or the file holds no certificate.
    pub fn read_cert(&self) -> PortResult<CertificateDer<'static>> {
        let pem = std::fs::read(self.cert()).map_err(|e| not_set_up(&e))?;
        CertificateDer::from_pem_slice(&pem)
            .map_err(|e| PortError::Corrupt(format!("{}: {e}", self.cert().display())))
    }
}

fn not_set_up(e: &std::io::Error) -> PortError {
    if e.kind() == std::io::ErrorKind::NotFound {
        PortError::Refused("the remote desktop is not set up: run `collie screen setup`".to_owned())
    } else {
        PortError::Io(e.to_string())
    }
}

/// Sunshine at `port`, streaming `screen`.
#[derive(Debug)]
pub struct SunshineScreen<D> {
    files: Files,
    port: u16,
    screen: D,
    pairing_wait: Duration,
    /// Held while a PIN is in and its clients are sorted out: one pairing
    /// changes Sunshine's clients at a time, also after its asker gave up.
    changing: Arc<tokio::sync::Mutex<()>>,
}

impl<D: Display> SunshineScreen<D> {
    /// Sunshine set up from `files`, at base port `port`.
    #[must_use]
    pub fn new(files: Files, port: u16, screen: D) -> Self {
        Self {
            files,
            port,
            screen,
            pairing_wait: PAIRING_WAIT,
            changing: Arc::default(),
        }
    }

    /// Waits as long as `wait` for a device's pairing request.
    #[must_use]
    pub fn pairing_wait(mut self, wait: Duration) -> Self {
        self.pairing_wait = wait;
        self
    }

    /// The API as set up now: setup may run while the daemon does.
    fn api(&self) -> PortResult<api::Api> {
        let client = http::Client::new(web_port(self.port), self.files.read_cert()?)?;
        Ok(api::Api::new(client, self.files.read_account()?))
    }
}

impl<D: Display> ScreenBackend for SunshineScreen<D> {
    async fn start(&self) -> PortResult<Screen> {
        // Sunshine must be there and take Collie's account.
        self.api()?.pending().await?;
        let (width, height) = self.screen.size()?;
        Ok(Screen {
            port: self.port,
            width,
            height,
        })
    }

    async fn pair(&self, pairing: &ScreenPairing) -> PortResult<()> {
        let api = self.api()?;
        let asked = pairing_name(pairing.attempt);
        let deadline = tokio::time::Instant::now() + self.pairing_wait;
        let pending = loop {
            let pending = api.pending().await?;
            if let Some(found) = pending
                .into_iter()
                .find(|p| p.name == asked && api::same_address(&p.address, &pairing.addrs))
            {
                break found;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(PortError::Refused(
                    "the device's pairing request did not reach Sunshine".to_owned(),
                ));
            }
            tokio::time::sleep(PAIRING_POLL).await;
        };
        // From the PIN on, Sunshine changes: that runs to its end even if
        // this asker goes, and the next pairing waits for it.
        let changing = tokio::time::timeout(CHANGING_WAIT, self.changing.clone().lock_owned())
            .await
            .map_err(|_| PortError::Refused("another pairing is still under way".to_owned()))?;
        let (pin, device, attempt) = (pairing.pin.clone(), pairing.device, pairing.attempt);
        let name = record_name(&pairing.label, device, attempt);
        tokio::spawn(async move {
            let _changing = changing;
            if !api.pin(&pending.id, &pin, &name).await? {
                return Err(PortError::Refused(
                    "Sunshine did not pair the device: a wrong PIN, or it gave up".to_owned(),
                ));
            }
            supersede(&api, device, attempt).await
        })
        .await
        .map_err(|e| PortError::Io(format!("pairing: {e}")))?
    }

    async fn stop(&self) -> PortResult<()> {
        self.api()?.close().await
    }
}

/// What the device calls the pairing it asks Sunshine for, by `attempt`.
fn pairing_name(attempt: u64) -> String {
    format!("collie-{attempt:016x}")
}

/// The tag Sunshine keeps `device`'s pairing `attempt` under.
fn tag(device: DeviceId, attempt: u64) -> String {
    format!("[collie:{device}:{attempt:016x}]")
}

/// The name Sunshine keeps the pairing under: `label`, cut to fit, then
/// the tag; the tag alone without a label.
fn record_name(label: &str, device: DeviceId, attempt: u64) -> String {
    let tag = tag(device, attempt);
    let label = label.trim();
    let mut end = label.len().min(MAX_NAME.saturating_sub(tag.len() + 1));
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    let label = label[..end].trim_end();
    if label.is_empty() {
        tag
    } else {
        format!("{label} {tag}")
    }
}

/// The attempt by which `device` paired, if Sunshine keeps a client under
/// `name` that Collie named for `device`.
fn attempt_of(name: &str, device: DeviceId) -> Option<u64> {
    let head = format!("[collie:{device}:");
    let at = name.len().checked_sub(head.len() + 17)?;
    if at > 0 && name.as_bytes()[at - 1] != b' ' {
        return None;
    }
    let hex = name.get(at..)?.strip_prefix(&head)?.strip_suffix(']')?;
    if !hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// Leaves Sunshine keeping `device`'s pairing `attempt` and no other of
/// its: Sunshine refuses a certificate more than one client holds, and a
/// device keeps one certificate.
async fn supersede(api: &api::Api, device: DeviceId, attempt: u64) -> PortResult<()> {
    let (this, older): (Vec<_>, Vec<_>) = api
        .kept()
        .await?
        .into_iter()
        .filter_map(|k| attempt_of(&k.name, device).map(|a| (a, k)))
        .partition(|(a, _)| *a == attempt);
    if this.len() != 1 {
        return Err(PortError::Refused(format!(
            "Sunshine keeps {} clients for this pairing, not one",
            this.len()
        )));
    }
    for (_, client) in older {
        // False: it went meanwhile, which is what was wanted.
        api.forget(&client.uuid).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DeviceId, MAX_NAME, attempt_of, pairing_name, record_name};

    fn device() -> DeviceId {
        DeviceId::new("nExampleNode11CNTRL").unwrap()
    }

    #[test]
    fn a_record_carries_its_device_and_attempt() {
        let name = record_name("  pixel-flclash ", device(), 0xab);
        assert_eq!(
            name,
            "pixel-flclash [collie:nExampleNode11CNTRL:00000000000000ab]"
        );
        assert_eq!(attempt_of(&name, device()), Some(0xab));
        assert_eq!(pairing_name(0xab), "collie-00000000000000ab");
    }

    #[test]
    fn no_label_leaves_the_tag() {
        let name = record_name(" ", device(), 7);
        assert_eq!(name, "[collie:nExampleNode11CNTRL:0000000000000007]");
        assert_eq!(attempt_of(&name, device()), Some(7));
    }

    #[test]
    fn a_long_label_is_cut_on_a_character() {
        let longest = DeviceId::new(&"d".repeat(64)).unwrap();
        let name = record_name(&"界".repeat(60), longest, u64::MAX);
        assert!(name.len() <= MAX_NAME, "{}", name.len());
        assert!(name.starts_with('界'));
        assert_eq!(attempt_of(&name, longest), Some(u64::MAX));
    }

    #[test]
    fn only_this_devices_tags_match() {
        let other = DeviceId::new("nExampleNode11CNTR").unwrap();
        let name = record_name("phone", device(), 1);
        assert_eq!(attempt_of(&name, other), None);
        assert_eq!(attempt_of("pixel-flclash", device()), None);
        assert_eq!(
            attempt_of("x[collie:nExampleNode11CNTRL:0000000000000001]", device()),
            None
        );
        assert_eq!(
            attempt_of("[collie:nExampleNode11CNTRL:000000000000000G]", device()),
            None
        );
        assert_eq!(
            attempt_of("[collie:nExampleNode11CNTRL:00000000000000AB]", device()),
            None
        );
    }
}
