//! The Trust Ring on the daemon's side (design §4): CRL gossip.
//!
//! Any verified peer may pass on a CRL: every entry carries its issuer's
//! signature, so where a list comes from does not matter. A list that
//! brings new entries is persisted, passed on to every other peer, and
//! every peer it revokes is let go at once (the network node has already
//! closed their connections). A peer that connects is sent the list,
//! unless it is empty. Hosts it revokes leave the `PeerDirectory`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};

use core_ports::{PushSink, WorkerIpc};
use core_schema::control::{Control, Notice};
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use net_iroh::{PeerAddr, TrustError, TrustRing};

use super::{Daemon, Report, log};

/// Where trust decisions take effect.
pub trait Gate: Send + Sync {
    /// Merges a CRL, closing the connections it revokes. Returns how many
    /// entries were new.
    ///
    /// # Errors
    /// The list does not verify; nothing changed.
    fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<usize, TrustError>;

    /// The ring as it stands.
    fn trust(&self) -> TrustRing;

    /// Connects to the host at `addr` and hands the connection to the
    /// daemon; the daemon hears of it as of any peer.
    ///
    /// # Errors
    /// Why the host could not be reached.
    fn dial(&self, addr: PeerAddr) -> Dialing;
}

/// A dial under way.
pub type Dialing = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// A ring with no connections of its own under it: the daemon lets go of
/// revoked peers itself.
impl Gate for Mutex<TrustRing> {
    fn merge_crl(&self, crl: &Crl, issuers: &[AdminCert]) -> Result<usize, TrustError> {
        self.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .merge(crl, issuers)
    }

    fn trust(&self) -> TrustRing {
        self.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn dial(&self, _: PeerAddr) -> Dialing {
        Box::pin(std::future::ready(Err(
            "this host has no network to dial over".to_owned(),
        )))
    }
}

/// The notice that passes `ring`'s CRL on, with every Admin needed to
/// check it; `None` while the list is empty.
pub(super) fn crl_notice(ring: &TrustRing) -> Option<Control> {
    if ring.crl().entries().is_empty() {
        return None;
    }
    Some(Control::Notice(Notice::Crl {
        crl: ring.crl().encode(),
        issuers: ring.admins().map(AdminCert::encode).collect(),
    }))
}

impl<I, P> Daemon<I, P>
where
    I: WorkerIpc + Clone + Send + Sync + 'static,
    I::Stream: 'static,
    P: PushSink + Clone + 'static,
{
    /// A CRL from peer `from`.
    pub(super) fn crl_heard(&mut self, from: u64, crl: &[u8], issuers: &[Vec<u8>]) {
        let Some(gate) = self.gate.clone() else {
            return;
        };
        let label = self
            .peers
            .get(&from)
            .map_or_else(String::new, |c| c.peer.label.clone());
        let decoded = Crl::decode(crl).and_then(|crl| {
            let issuers = issuers
                .iter()
                .map(|bytes| AdminCert::decode(bytes))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((crl, issuers))
        });
        let merged = match decoded {
            Ok((crl, issuers)) => gate.merge_crl(&crl, &issuers).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match merged {
            Ok(0) => {}
            Ok(_) => self.crl_changed(&gate.trust(), from),
            Err(why) => self.report(Report::Warning(format!(
                "a CRL from {label:?} was refused: {why}"
            ))),
        }
    }

    /// The ring gained entries: keep them, pass them on, let go of whom
    /// they revoke.
    fn crl_changed(&mut self, ring: &TrustRing, from: u64) {
        let issuers: Vec<([u8; 16], Vec<u8>)> = ring
            .admins()
            .map(|admin| (admin.cert_id.0, admin.encode()))
            .collect();
        if let Err(e) = self.trust.set_crl(&ring.crl().encode(), &issuers) {
            log(&format!("keeping the CRL: {e}"));
        }
        self.directory_revoked(ring);
        self.peers.retain(|_, conn| {
            let trusted = ring.still_trusted(&conn.peer);
            if !trusted {
                log(&format!(
                    "{:?} {:?} was revoked",
                    conn.peer.role, conn.peer.label
                ));
            }
            trusted
        });
        if let Some(notice) = crl_notice(ring) {
            for (id, conn) in &self.peers {
                if *id != from {
                    conn.send(notice.clone());
                }
            }
        }
    }
}
