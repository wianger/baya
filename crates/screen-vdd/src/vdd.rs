//! The Virtual Display Driver as Cockpit's [`VirtualScreen`].

use std::path::PathBuf;
use std::time::Duration;

use core_ports::{PortError, PortResult, ScreenRequest, VirtualScreen};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::windows::named_pipe::ClientOptions;

use crate::display;
use crate::settings::{self, Mode};

/// The driver's command pipe; anyone may connect.
const PIPE: &str = r"\\.\pipe\MTTVirtualDisplayPipe";

/// Where the driver reads its settings.
const SETTINGS: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

/// How long the driver may take to restart after a reload.
const RELOAD_WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(250);

/// The driver's one virtual monitor, put beside the host's screens.
#[derive(Debug)]
pub struct Vdd {
    settings: PathBuf,
}

impl Default for Vdd {
    fn default() -> Self {
        Self::new()
    }
}

impl Vdd {
    #[must_use]
    pub fn new() -> Self {
        Self {
            settings: PathBuf::from(SETTINGS),
        }
    }

    /// Makes the driver offer `mode`, reloading it if it did not.
    async fn offer(&self, mode: Mode) -> PortResult<()> {
        let xml = match tokio::fs::read_to_string(&self.settings).await {
            Ok(xml) => xml,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_set_up()),
            Err(e) => return Err(PortError::Io(format!("{}: {e}", self.settings.display()))),
        };
        let Some(xml) = settings::offering(&xml, mode).map_err(PortError::Corrupt)? else {
            return Ok(());
        };
        let fresh = self.settings.with_extension("xml.cockpit");
        tokio::fs::write(&fresh, xml)
            .await
            .map_err(|e| PortError::Io(format!("{}: {e}", fresh.display())))?;
        tokio::fs::rename(&fresh, &self.settings)
            .await
            .map_err(|e| PortError::Io(format!("{}: {e}", self.settings.display())))?;
        reload().await
    }
}

fn not_set_up() -> PortError {
    PortError::Refused("the Virtual Display Driver is not installed or not running".to_owned())
}

/// Has the driver read its settings again: it restarts its own process
/// for that, and is back once its pipe and its monitor are.
async fn reload() -> PortResult<()> {
    let mut pipe = ClientOptions::new().open(PIPE).map_err(|_| not_set_up())?;
    let command: Vec<u8> = "RELOAD_DRIVER"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    pipe.write_all(&command)
        .await
        .map_err(|e| PortError::Io(format!("the driver's pipe: {e}")))?;
    // The pipe closes as the driver goes down.
    let mut sink = [0u8; 256];
    let gone = async { while matches!(pipe.read(&mut sink).await, Ok(n) if n > 0) {} };
    if tokio::time::timeout(RELOAD_WAIT, gone).await.is_err() {
        return Err(PortError::Io(
            "the driver did not restart to reload".to_owned(),
        ));
    }
    drop(pipe);
    let deadline = tokio::time::Instant::now() + RELOAD_WAIT;
    loop {
        tokio::time::sleep(POLL).await;
        let back = ClientOptions::new().open(PIPE).is_ok()
            && blocking(display::connected).await.unwrap_or(false);
        if back {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(PortError::Io(
                "the Virtual Display Driver did not come back after reloading".to_owned(),
            ));
        }
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> PortResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PortError::Io(e.to_string()))?
        .map_err(PortError::Io)
}

/// Fails when the host's screens are not as they were.
fn unchanged(before: &[display::HostScreen]) -> Result<(), String> {
    let now = display::host_screens()?;
    if now == before {
        Ok(())
    } else {
        Err(format!(
            "the host's own screens changed (from {before:?} to {now:?})"
        ))
    }
}

fn show(mode: Mode) -> Result<(), String> {
    let before = display::host_screens()?;
    let device = match display::shown()? {
        Some(device) => device,
        None => display::attach()?,
    };
    let done = unchanged(&before)
        .and_then(|()| {
            if display::offers(&device, mode) {
                display::set_mode(&device, mode)
            } else {
                Err(format!(
                    "the virtual monitor does not offer {}x{} at {} Hz",
                    mode.width, mode.height, mode.fps
                ))
            }
        })
        .and_then(|()| unchanged(&before));
    if let Err(why) = done {
        // Off again, so that no half-made screen stays on the desktop.
        return Err(match display::detach(&device) {
            Ok(()) => format!("{why}; the virtual monitor was taken off again"),
            Err(also) => format!("{why}; taking the virtual monitor off failed too: {also}"),
        });
    }
    Ok(())
}

fn hide() -> Result<(), String> {
    let Some(device) = display::shown()? else {
        return Ok(());
    };
    let before = display::host_screens()?;
    display::detach(&device)?;
    unchanged(&before)
}

impl VirtualScreen for Vdd {
    async fn show(&self, request: ScreenRequest) -> PortResult<()> {
        let mode = Mode {
            width: request.width,
            height: request.height,
            fps: request.fps,
        };
        self.offer(mode).await?;
        blocking(move || show(mode)).await
    }

    async fn hide(&self) -> PortResult<()> {
        blocking(hide).await
    }
}
