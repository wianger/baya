//! Pushes from this host (design §6): through the push relay of
//! `cockpit.toml`'s `[push]`, over the host's node, once it has one.

use std::sync::{Arc, OnceLock};

use core_ports::{PortError, PortResult, PushOutcome, PushSink, SealedPush};
use core_schema::frozen::cert::AdminCert;
use core_schema::push::{PushReply, PushRequest};
use net_iroh::{HandshakeError, Node, PeerAddr, PushLink, TrustRing};
use push_client::{PushClient, Relay, RelayLink};

use crate::daemon::log;

/// The relay, reached through the host's node.
#[derive(Debug)]
pub struct HostRelay {
    node: Arc<OnceLock<Arc<Node>>>,
    addr: PeerAddr,
}

#[derive(Clone, Debug)]
pub struct Link(PushLink);

impl Relay for HostRelay {
    type Link = Link;

    async fn dial(&self) -> PortResult<Link> {
        let node = self
            .node
            .get()
            .ok_or_else(|| PortError::Refused("the host is not enrolled yet".to_owned()))?;
        node.connect_push(&self.addr)
            .await
            .map(Link)
            .map_err(|e| match e {
                HandshakeError::Timeout => PortError::Timeout,
                other => PortError::Refused(format!("the push relay: {other}")),
            })
    }
}

impl RelayLink for Link {
    async fn call(&self, request: PushRequest) -> PortResult<PushReply> {
        self.0.call(&request).await
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// Where the daemon's pushes go.
#[derive(Clone, Debug)]
pub enum Pusher {
    /// No relay is configured: every push is refused, and logged.
    Off,
    Relay {
        client: Arc<PushClient<HostRelay>>,
        node: Arc<OnceLock<Arc<Node>>>,
    },
}

impl Pusher {
    /// Through the relay at `addr`, if one is configured.
    #[must_use]
    pub fn new(addr: Option<PeerAddr>) -> Self {
        let Some(addr) = addr else {
            return Self::Off;
        };
        let node = Arc::new(OnceLock::new());
        Self::Relay {
            client: Arc::new(PushClient::new(HostRelay {
                node: node.clone(),
                addr,
            })),
            node,
        }
    }

    /// The host's node is up: pushes can go out, and the relay will know
    /// the host's CRL.
    pub async fn joined(&self, node: &Arc<Node>) {
        if let Self::Relay { node: cell, .. } = self {
            let _ = cell.set(node.clone());
            self.crl_changed(&node.trust()).await;
        }
    }

    /// The host's CRL changed: the relay hears of it.
    pub async fn crl_changed(&self, ring: &TrustRing) {
        let Self::Relay { client, .. } = self else {
            return;
        };
        let issuers = ring.admins().map(AdminCert::encode).collect();
        if let Err(e) = client.crl_changed(ring.crl().encode(), issuers).await {
            log(&format!("telling the push relay the CRL: {e}"));
        }
    }
}

impl PushSink for Pusher {
    fn send(&self, push: SealedPush) -> impl Future<Output = PortResult<PushOutcome>> + Send {
        let this = self.clone();
        async move {
            match this {
                Self::Off => Err(PortError::Refused("no push relay is configured".to_owned())),
                Self::Relay { client, .. } => client.send(push).await,
            }
        }
    }
}
