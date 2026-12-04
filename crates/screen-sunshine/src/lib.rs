//! [`ScreenBackend`] over Sunshine and a virtual screen (design §8).
//!
//! - Sunshine streams; the phone's Moonlight core speaks to it directly
//!   over the Tailnet. Cockpit only drives its web API on this computer,
//!   over TLS pinned to Sunshine's own certificate.
//! - The virtual screen (a [`VirtualScreen`], on Windows the Virtual
//!   Display Driver) is made at the phone's size and refresh rate when a
//!   stream is wanted, as the only screen shown, and taken away after:
//!   the host's own screens come back.
//! - `cockpit screen setup`, run once as administrator, moves Sunshine to
//!   [`SUNSHINE_PORT`], sets its web account and leaves the account and
//!   Sunshine's certificate in the host's data directory
//!   ([`Files`]). Nothing here changes Sunshine's configuration.

mod api;
mod http;
pub mod setup;

use std::path::{Path, PathBuf};
use std::time::Duration;

use core_ports::{PortError, PortResult, Screen, ScreenBackend, ScreenRequest};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;

pub use api::Account;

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

/// What `cockpit screen setup` leaves in the host's data directory.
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

    /// Cockpit's web account on Sunshine.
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
        PortError::Refused(
            "the remote desktop is not set up: run `cockpit screen setup`".to_owned(),
        )
    } else {
        PortError::Io(e.to_string())
    }
}

/// The screen a stream shows: made on demand, the only one shown while it
/// is up.
pub trait VirtualScreen: Send + Sync {
    /// Makes it at `request`'s size and rate, or remakes it.
    fn show(&self, request: ScreenRequest) -> impl Future<Output = PortResult<()>> + Send;
    /// Takes it away, if it is there.
    fn hide(&self) -> impl Future<Output = PortResult<()>> + Send;
}

/// Sunshine at `port`, showing `screen`.
#[derive(Debug)]
pub struct SunshineScreen<V> {
    files: Files,
    port: u16,
    screen: V,
    pairing_wait: Duration,
}

impl<V: VirtualScreen> SunshineScreen<V> {
    /// Sunshine set up from `files`, at base port `port`.
    #[must_use]
    pub fn new(files: Files, port: u16, screen: V) -> Self {
        Self {
            files,
            port,
            screen,
            pairing_wait: PAIRING_WAIT,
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

impl<V: VirtualScreen> ScreenBackend for SunshineScreen<V> {
    async fn start(&self, request: ScreenRequest) -> PortResult<Screen> {
        // Sunshine must be there and take Cockpit's account before any
        // screen is made for it.
        self.api()?.pending().await?;
        self.screen.show(request).await?;
        Ok(Screen { port: self.port })
    }

    async fn pair(&self, pin: &str, name: &str, addrs: &[String]) -> PortResult<()> {
        let api = self.api()?;
        let deadline = tokio::time::Instant::now() + self.pairing_wait;
        loop {
            let pending = api.pending().await?;
            if let Some(pairing) = pending
                .iter()
                .rev()
                .find(|p| api::same_address(&p.address, addrs))
            {
                return if api.pin(&pairing.id, pin, name).await? {
                    Ok(())
                } else {
                    Err(PortError::Refused(
                        "Sunshine did not take the PIN".to_owned(),
                    ))
                };
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(PortError::Refused(
                    "the device's pairing request did not reach Sunshine".to_owned(),
                ));
            }
            tokio::time::sleep(PAIRING_POLL).await;
        }
    }

    async fn stop(&self) -> PortResult<()> {
        self.screen.hide().await
    }
}
