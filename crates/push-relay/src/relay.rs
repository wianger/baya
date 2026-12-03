//! Serving hosts: every request is checked against the current CRL, a
//! push goes to the push service, a CRL is merged and kept.

use std::sync::Arc;

use core_ports::CloseReason;
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use core_schema::hex::hex;
use core_schema::push::{PushOutcome, PushReply, PushRequest, SealedPush};
use net_iroh::{PushCaller, PushIncoming, PushListener};

use crate::store::Store;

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
pub async fn serve<S: Service>(listener: Arc<PushListener>, service: Arc<S>, store: Arc<Store>) {
    while let Some(incoming) = listener.accept().await {
        match incoming {
            PushIncoming::Connected(caller) => {
                tokio::spawn(host(
                    listener.clone(),
                    service.clone(),
                    store.clone(),
                    caller,
                ));
            }
            PushIncoming::Rejected { remote, error } => {
                let who = remote.map_or_else(|| "a peer".to_owned(), |d| hex(&d.0));
                log(&format!("{who} was refused: {error}"));
            }
        }
    }
}

async fn host<S: Service>(
    listener: Arc<PushListener>,
    service: Arc<S>,
    store: Arc<Store>,
    caller: PushCaller,
) {
    loop {
        let (request, responder) = match caller.next().await {
            Ok(Some(next)) => next,
            Ok(None) => return,
            Err(e) => {
                log(&format!("{:?}: {e}", caller.peer().label));
                return;
            }
        };
        // Revoked since the handshake by a list that reached the relay
        // some other way than through this host.
        if !listener.still_trusted(caller.peer()) {
            caller.close(CloseReason::Revoked);
            return;
        }
        let (listener, service, store) = (listener.clone(), service.clone(), store.clone());
        let label = caller.peer().label.clone();
        tokio::spawn(async move {
            let reply = match request {
                PushRequest::Send(push) => match service.send(&push).await {
                    Ok(outcome) => PushReply::Sent(outcome),
                    Err(why) => {
                        log(&format!("a push from {label:?} failed: {why}"));
                        PushReply::Refused(why)
                    }
                },
                PushRequest::Crl { crl, issuers } => merge(&listener, &store, &crl, &issuers),
            };
            // A host that left does not need its answer.
            let _ = responder.reply(&reply).await;
        });
    }
}

fn merge(listener: &PushListener, store: &Store, crl: &[u8], issuers: &[Vec<u8>]) -> PushReply {
    let decoded = Crl::decode(crl).and_then(|crl| {
        let issuers = issuers
            .iter()
            .map(|bytes| AdminCert::decode(bytes))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((crl, issuers))
    });
    let (crl, issuers) = match decoded {
        Ok(decoded) => decoded,
        Err(e) => return PushReply::Refused(format!("the CRL: {e}")),
    };
    match listener.merge_crl(&crl, &issuers) {
        Ok(merged) => {
            for peer in &merged.revoked {
                log(&format!("{:?} was revoked", peer.label));
            }
            if merged.new > 0
                && let Err(e) = store.keep(|| listener.trust())
            {
                log(&format!("keeping the CRL: {e}"));
            }
            PushReply::Merged
        }
        Err(e) => PushReply::Refused(format!("the CRL: {e}")),
    }
}
