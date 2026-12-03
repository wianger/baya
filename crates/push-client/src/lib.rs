//! `PushSink` that hands sealed pushes to the push relay (design §6).
//!
//! One link to the relay at a time, dialed when the first push needs it
//! and again after it breaks. The relay always holds the newest CRL this
//! host knows: a new link is told it before anything else, an open one as
//! soon as it changes, so a host the ring revoked is refused by the relay
//! as by everyone else.
//!
//! How the relay is reached is the caller's: the host's network node, or
//! an in-memory fake in tests.

use std::time::Duration;

use core_ports::{PortError, PortResult, PushOutcome, PushSink, SealedPush};
use core_schema::push::{self, PushReply, PushRequest};
use tokio::sync::Mutex;

/// A way to reach the relay.
pub trait Relay: Send + Sync + 'static {
    type Link: RelayLink;

    /// A new link, past the push handshake.
    fn dial(&self) -> impl Future<Output = PortResult<Self::Link>> + Send;
}

/// One link to the relay.
pub trait RelayLink: Clone + Send + Sync + 'static {
    /// One request and its reply.
    fn call(&self, request: PushRequest) -> impl Future<Output = PortResult<PushReply>> + Send;

    /// The link has ended.
    fn is_closed(&self) -> bool;
}

/// The newest CRL, frozen format, and the `AdminCert`s that check it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Crl {
    crl: Vec<u8>,
    issuers: Vec<Vec<u8>>,
}

impl Crl {
    fn request(&self) -> PushRequest {
        PushRequest::Crl {
            crl: self.crl.clone(),
            issuers: self.issuers.clone(),
        }
    }
}

#[derive(Debug)]
struct State<L> {
    /// The link, and which dial made it.
    link: Option<(L, u64)>,
    dials: u64,
    crl: Option<Crl>,
}

/// A link as [`PushClient::link`] hands it out.
struct Current<L> {
    link: L,
    dial: u64,
    fresh: bool,
}

#[derive(Debug)]
pub struct PushClient<R: Relay> {
    relay: R,
    /// Held across a dial, so concurrent pushes share one.
    state: Mutex<State<R::Link>>,
}

fn merged(reply: PortResult<PushReply>) -> PortResult<()> {
    match reply? {
        PushReply::Merged => Ok(()),
        PushReply::Refused(why) => Err(PortError::Refused(why)),
        other @ PushReply::Sent(_) => Err(PortError::Corrupt(format!(
            "the relay answered a CRL with {other:?}"
        ))),
    }
}

impl<R: Relay> PushClient<R> {
    #[must_use]
    pub fn new(relay: R) -> Self {
        Self {
            relay,
            state: Mutex::new(State {
                link: None,
                dials: 0,
                crl: None,
            }),
        }
    }

    /// The host's CRL changed (or is known for the first time). An open
    /// link passes it on now; a new one will first thing.
    ///
    /// # Errors
    /// The open link failed or the relay refused the list; the next link
    /// tries again.
    pub async fn crl_changed(&self, crl: Vec<u8>, issuers: Vec<Vec<u8>>) -> PortResult<()> {
        let crl = Crl { crl, issuers };
        let mut state = self.state.lock().await;
        state.crl = Some(crl.clone());
        let Some((link, _)) = state.link.clone().filter(|(l, _)| !l.is_closed()) else {
            return Ok(());
        };
        let told = merged(link.call(crl.request()).await);
        if told.is_err() {
            state.link = None;
        }
        told
    }

    /// The open link, or a new one that knows the CRL.
    async fn link(&self) -> PortResult<Current<R::Link>> {
        let mut state = self.state.lock().await;
        if let Some((link, dial)) = state.link.clone().filter(|(l, _)| !l.is_closed()) {
            return Ok(Current {
                link,
                dial,
                fresh: false,
            });
        }
        state.link = None;
        state.dials += 1;
        let dial = state.dials;
        let link = self.relay.dial().await?;
        if let Some(crl) = &state.crl {
            merged(link.call(crl.request()).await)?;
        }
        state.link = Some((link.clone(), dial));
        Ok(Current {
            link,
            dial,
            fresh: true,
        })
    }

    /// Drops the link `dial` made, unless another has replaced it.
    async fn forget(&self, dial: u64) {
        let mut state = self.state.lock().await;
        if state.link.as_ref().is_some_and(|(_, d)| *d == dial) {
            state.link = None;
        }
    }

    async fn deliver(&self, push: push::SealedPush) -> PortResult<PushOutcome> {
        let request = PushRequest::Send(push);
        let current = self.link().await?;
        let reply = match current.link.call(request.clone()).await {
            Ok(reply) => reply,
            // A link that sat idle may have died unnoticed: one new try.
            Err(PortError::Closed | PortError::Timeout) if !current.fresh => {
                self.forget(current.dial).await;
                let retry = self.link().await?;
                match retry.link.call(request).await {
                    Ok(reply) => reply,
                    Err(e) => {
                        self.forget(retry.dial).await;
                        return Err(e);
                    }
                }
            }
            Err(e) => {
                self.forget(current.dial).await;
                return Err(e);
            }
        };
        match reply {
            PushReply::Sent(outcome) => Ok(outcome),
            PushReply::Refused(why) => Err(PortError::Refused(why)),
            PushReply::Merged => Err(PortError::Corrupt(
                "the relay answered a push with Merged".to_owned(),
            )),
        }
    }
}

/// Whole seconds, at most `u32::MAX`.
fn ttl_secs(ttl: Duration) -> u32 {
    u32::try_from(ttl.as_secs()).unwrap_or(u32::MAX)
}

impl<R: Relay> PushSink for PushClient<R> {
    fn send(&self, push: SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send {
        self.deliver(push::SealedPush {
            token: push.token,
            priority: push.priority,
            ttl_secs: ttl_secs(push.ttl),
            kid: push.kid,
            ct: push.ct,
        })
    }
}
