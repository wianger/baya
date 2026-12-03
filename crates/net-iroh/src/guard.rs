//! What a listening endpoint trusts, and the connections it let in: a
//! merged CRL closes every connection it revokes, at once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use core_ports::CloseReason;
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use iroh::endpoint::{Connection, WeakConnectionHandle};

use crate::stream::code;
use crate::trust::{Peer, TrustError, TrustRing};

/// What merging a CRL changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// Entries this endpoint did not have.
    pub new: usize,
    /// Connected peers it revoked, now disconnected.
    pub revoked: Vec<Peer>,
}

/// Live connections by QUIC connection ID, kept weakly so the registry
/// never keeps a connection open.
type Registry = HashMap<usize, (Peer, WeakConnectionHandle)>;

#[derive(Debug)]
pub(crate) struct Guard {
    pub(crate) ring: Mutex<TrustRing>,
    /// Lock order: `live`, then `ring`.
    live: Mutex<Registry>,
}

impl Guard {
    pub(crate) fn new(ring: TrustRing) -> Arc<Self> {
        Arc::new(Self {
            ring: Mutex::new(ring),
            live: Mutex::new(HashMap::new()),
        })
    }

    /// Registers a connection unless its peer was revoked while the
    /// handshake ran, and forgets it once it closes.
    pub(crate) fn register(self: &Arc<Self>, conn: &Connection, peer: &Peer) -> bool {
        let mut live = self.live.lock().expect("registry lock");
        if !self.ring.lock().expect("ring lock").still_trusted(peer) {
            conn.close(code(CloseReason::Revoked), b"");
            return false;
        }
        let id = conn.stable_id();
        let weak = conn.weak_handle();
        live.insert(id, (peer.clone(), weak.clone()));
        let guard = Arc::downgrade(self);
        tokio::spawn(async move {
            weak.closed().await;
            if let Some(guard) = guard.upgrade() {
                guard.live.lock().expect("registry lock").remove(&id);
            }
        });
        true
    }

    pub(crate) fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<Merged, TrustError> {
        let mut live = self.live.lock().expect("registry lock");
        let mut ring = self.ring.lock().expect("ring lock");
        let new = ring.merge(crl, issuers)?;
        let mut revoked = Vec::new();
        live.retain(|_, (peer, weak)| {
            if ring.still_trusted(peer) {
                return true;
            }
            if let Some(conn) = weak.upgrade() {
                conn.close(code(CloseReason::Revoked), b"");
            }
            revoked.push(peer.clone());
            false
        });
        Ok(Merged { new, revoked })
    }

    pub(crate) fn trust(&self) -> TrustRing {
        self.ring.lock().expect("ring lock").clone()
    }

    pub(crate) fn still_trusted(&self, peer: &Peer) -> bool {
        self.ring.lock().expect("ring lock").still_trusted(peer)
    }
}
