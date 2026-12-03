//! Serving hosts: each push a host sends goes to the push service, and
//! what became of it goes back, in order.

use std::sync::Arc;

use core_ports::{Duplex as _, PortError};
use core_schema::codec;
use core_schema::push::{PushOutcome, SealedPush};
use net_tailscale::{Peer, PushListener, PushStream};

/// Where pushes go: FCM, or a fake in tests.
pub trait Service: Send + Sync + 'static {
    /// # Errors
    /// The push service failed or refused; why, without the token.
    fn send(&self, push: &SealedPush) -> impl Future<Output = Result<PushOutcome, String>> + Send;
}

#[expect(clippy::print_stderr, reason = "the relay's log is its stderr")]
fn log(message: &str) {
    eprintln!("push-relay: {message}");
}

/// Serves every host that connects, until the listener closes.
pub async fn serve<S: Service>(mut listener: PushListener, service: Arc<S>) {
    while let Ok((peer, stream)) = listener.accept().await {
        tokio::spawn(host(Arc::clone(&service), peer, stream));
    }
}

async fn host<S: Service>(service: Arc<S>, peer: Peer, mut stream: PushStream) {
    loop {
        let frame = match stream.recv().await {
            Ok(Some(frame)) => frame,
            // Done, gone, or no longer a host of the Tailnet.
            Ok(None) | Err(PortError::Closed) => return,
            Err(e) => {
                log(&format!("{:?}: {e}", peer.label));
                return;
            }
        };
        let push: SealedPush = match codec::decode(&frame) {
            Ok(push) => push,
            Err(e) => {
                log(&format!("{:?} sent a malformed push: {e}", peer.label));
                return;
            }
        };
        let outcome = match service.send(&push).await {
            Ok(outcome) => outcome,
            Err(why) => {
                log(&format!("a push from {:?} failed: {why}", peer.label));
                PushOutcome::Failed(why)
            }
        };
        if stream.send(codec::encode(&outcome)).await.is_err() {
            return;
        }
    }
}
