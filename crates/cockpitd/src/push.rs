//! Pushes from this host (design §6): through the push relay of the
//! Tailnet, the device tagged as such, on its single push connection.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use core_ports::{Duplex as _, PortError, PortResult, PushOutcome, PushSink, SealedPush};
use core_schema::codec;
use core_schema::control::PeerRole;
use core_schema::push;
use net_tailscale::{DialError, PUSH_PORT, PushStream, Tailnet};
use push_client::{PushClient, Relay, RelayLink};

/// The relay, found in the roster of the host's Tailnet node.
#[derive(Debug)]
pub struct HostRelay {
    tailnet: Arc<OnceLock<Arc<Tailnet>>>,
}

/// One push connection; the relay answers one push at a time, in order.
#[derive(Clone, Debug)]
pub struct Link(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    stream: tokio::sync::Mutex<PushStream>,
    closed: AtomicBool,
}

impl HostRelay {
    /// Where the relay listens: the first relay of the roster, by ID.
    fn addr(tailnet: &Tailnet) -> PortResult<SocketAddr> {
        let roster = tailnet.roster().borrow().clone();
        let relay = roster
            .peers
            .values()
            .find(|p| p.role == PeerRole::Relay)
            .ok_or_else(|| PortError::Refused("no push relay in the Tailnet".to_owned()))?;
        let ip = relay
            .addrs
            .iter()
            .find(|ip| ip.is_ipv4())
            .or_else(|| relay.addrs.first())
            .ok_or_else(|| PortError::Refused("the push relay has no address".to_owned()))?;
        Ok(SocketAddr::new(*ip, PUSH_PORT))
    }
}

impl Relay for HostRelay {
    type Link = Link;

    async fn dial(&self) -> PortResult<Link> {
        let tailnet = self
            .tailnet
            .get()
            .ok_or_else(|| PortError::Refused("the host is not on the Tailnet yet".to_owned()))?;
        let addr = Self::addr(tailnet)?;
        let stream = tailnet.dial_push(addr).await.map_err(|e| match e {
            DialError::Timeout => PortError::Timeout,
            other => PortError::Refused(format!("the push relay: {other}")),
        })?;
        Ok(Link(Arc::new(Inner {
            stream: tokio::sync::Mutex::new(stream),
            closed: AtomicBool::new(false),
        })))
    }
}

impl Link {
    async fn exchange(&self, push: &push::SealedPush) -> PortResult<PushOutcome> {
        let mut stream = self.0.stream.lock().await;
        stream.send(codec::encode(push)).await?;
        let reply = stream.recv().await?.ok_or(PortError::Closed)?;
        codec::decode(&reply).map_err(|e| PortError::Corrupt(e.to_string()))
    }
}

impl RelayLink for Link {
    async fn call(&self, push: push::SealedPush) -> PortResult<PushOutcome> {
        let outcome = self.exchange(&push).await;
        if outcome.is_err() {
            // Whatever went wrong, the link is out of step: never reused.
            self.0.closed.store(true, Ordering::SeqCst);
        }
        outcome
    }

    fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }
}

/// Where the daemon's pushes go: the Tailnet's push relay, once the host
/// is on the Tailnet.
#[derive(Clone, Debug)]
pub struct Pusher {
    client: Arc<PushClient<HostRelay>>,
    tailnet: Arc<OnceLock<Arc<Tailnet>>>,
}

impl Default for Pusher {
    fn default() -> Self {
        Self::new()
    }
}

impl Pusher {
    #[must_use]
    pub fn new() -> Self {
        let tailnet = Arc::new(OnceLock::new());
        Self {
            client: Arc::new(PushClient::new(HostRelay {
                tailnet: tailnet.clone(),
            })),
            tailnet,
        }
    }

    /// The host is on the Tailnet: pushes can go out.
    pub fn joined(&self, tailnet: &Arc<Tailnet>) {
        let _ = self.tailnet.set(tailnet.clone());
    }
}

impl PushSink for Pusher {
    fn send(&self, push: SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send {
        let client = self.client.clone();
        async move { client.send(push).await }
    }
}
