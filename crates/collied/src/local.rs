//! collied's endpoint for clients on its own computer (the desktop), as
//! its user only (design §10): `<root>/run/collied/collied.sock`, or a pipe on
//! Windows. Each connection first exchanges the network's frozen Hello,
//! within [`HELLO_WAIT`] of its own, so a silent client never holds up
//! the next; then it is the daemon's, for the lifecycle of sessions.

use std::path::Path;
use std::time::Duration;

use core_ports::WorkerListener as _;
use ipc_local::LocalListener;

use crate::daemon::{Handle, log};

/// How long a client has to say its Hello.
pub const HELLO_WAIT: Duration = Duration::from_secs(5);

/// Listens for this computer's clients, the data's run directory being
/// `run`.
///
/// # Errors
/// The endpoint is too long, or another collied serves the data.
pub fn bind(run: &Path) -> Result<LocalListener, String> {
    ipc_local::collied_can_listen(run)?;
    let endpoint = ipc_local::collied_endpoint(run);
    ipc_local::listen(&endpoint).map_err(|e| format!("cannot listen at {endpoint}: {e}"))
}

/// Takes this computer's clients for as long as collied runs.
pub async fn serve(mut listener: LocalListener, peers: Handle) {
    let mut pause = Duration::from_millis(100);
    loop {
        match listener.accept().await {
            Ok(mut stream) => {
                pause = Duration::from_millis(100);
                let peers = peers.clone();
                tokio::spawn(async move {
                    let said = tokio::time::timeout(
                        HELLO_WAIT,
                        ipc_local::control_hello(&mut stream, env!("CARGO_PKG_VERSION")),
                    )
                    .await;
                    match said {
                        Ok(Ok(())) => peers.serve_local(stream),
                        Ok(Err(e)) => log(&format!("a local client was turned away: {e}")),
                        Err(_) => log("a local client said no Hello in time"),
                    }
                });
            }
            // A client that went before it was taken: the next one is. A
            // failing endpoint is tried again less and less often.
            Err(e) => {
                log(&format!("taking a local client: {e}"));
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(5));
            }
        }
    }
}
