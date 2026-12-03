//! `PushSink` that hands sealed pushes to the push relay (design §6).
//!
//! One link to the relay at a time, dialed when the first push needs it
//! and again after it breaks. How the relay is reached is the caller's:
//! the host's Tailnet node, or an in-memory fake in tests.

use std::time::Duration;

use core_ports::{PortError, PortResult, PushOutcome, PushSink, SealedPush};
use core_schema::push;
use tokio::sync::Mutex;

/// A way to reach the relay.
pub trait Relay: Send + Sync + 'static {
    type Link: RelayLink;

    /// A new link, past the push handshake.
    fn dial(&self) -> impl Future<Output = PortResult<Self::Link>> + Send;
}

/// One link to the relay.
pub trait RelayLink: Clone + Send + Sync + 'static {
    /// Hands over one push and returns what became of it.
    fn call(&self, push: push::SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send;

    /// The link has ended.
    fn is_closed(&self) -> bool;
}

#[derive(Debug)]
struct State<L> {
    /// The link, and which dial made it.
    link: Option<(L, u64)>,
    dials: u64,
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

impl<R: Relay> PushClient<R> {
    #[must_use]
    pub fn new(relay: R) -> Self {
        Self {
            relay,
            state: Mutex::new(State {
                link: None,
                dials: 0,
            }),
        }
    }

    /// The open link, or a new one.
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

    async fn deliver(&self, request: push::SealedPush) -> PortResult<PushOutcome> {
        let current = self.link().await?;
        match current.link.call(request.clone()).await {
            Ok(outcome) => Ok(outcome),
            // A link that sat idle may have died unnoticed: one new try.
            Err(PortError::Closed | PortError::Timeout) if !current.fresh => {
                self.forget(current.dial).await;
                let retry = self.link().await?;
                let outcome = retry.link.call(request).await;
                if outcome.is_err() {
                    self.forget(retry.dial).await;
                }
                outcome
            }
            Err(e) => {
                self.forget(current.dial).await;
                Err(e)
            }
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
