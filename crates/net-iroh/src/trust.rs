//! Trust Ring verification (design §4): certificate chains and the CRL.
//!
//! Revocation semantics. An `AdminCert` is revoked only by an entry the
//! Root signed. A `DeviceCert` is revoked by an entry the Root signed or one
//! its own issuing Admin signed, and it also falls when its issuing Admin
//! falls. Entries are checked against these rules when a chain is verified,
//! not when they are merged, so an Admin that signs an entry for a
//! certificate it did not issue (another Admin, or another Admin's device)
//! revokes nothing: the entry is kept but never matches.

use std::collections::BTreeMap;

use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole};
use core_schema::frozen::crl::{Crl, Revocation};
use core_schema::frozen::hello::Chain;
use core_schema::ids::{CertId, DeviceId};
use ed25519_dalek::{Signature, VerifyingKey};

/// What a verified peer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeerRole {
    /// An Admin device, presenting only its `AdminCert`.
    Admin,
    Host,
    Client,
}

/// A peer whose chain verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub device: DeviceId,
    pub role: PeerRole,
    /// The Admin at the top of its chain (the peer itself for an Admin).
    pub admin: CertId,
    /// Its leaf certificate: the `DeviceCert`, or the `AdminCert` for an
    /// Admin.
    pub cert: CertId,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("the Root key is not a valid Ed25519 key")]
    BadRootKey,
    #[error("the AdminCert is not signed by the Root")]
    AdminSignature,
    #[error("the AdminCert is revoked")]
    AdminRevoked,
    #[error("the DeviceCert names {issuer:?} as issuer, the chain's Admin is {admin:?}")]
    WrongIssuer { issuer: CertId, admin: CertId },
    #[error("the DeviceCert is not signed by its Admin")]
    DeviceSignature,
    #[error("the DeviceCert is revoked")]
    DeviceRevoked,
    #[error("a {0:?} may not connect here")]
    RoleNotAllowed(PeerRole),
    #[error("the connection's key is not the certificate's device key")]
    KeyMismatch,
    #[error("CRL entry for {cert:?} by {issuer:?} does not verify")]
    EntrySignature { cert: CertId, issuer: CertId },
    #[error("CRL entry for {cert:?} names an issuer whose AdminCert is unknown: {issuer:?}")]
    UnknownIssuer { cert: CertId, issuer: CertId },
    #[error("the CRL is full")]
    CrlFull,
    #[error("the chain was revoked while the handshake ran")]
    RevokedMeanwhile,
}

fn verify(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|key| {
        key.verify_strict(message, &Signature::from_bytes(signature))
            .is_ok()
    })
}

/// The host's (or a client's) view of the Trust Ring: the Root key, the
/// Admins it has verified, and every revocation it has accepted.
#[derive(Clone, Debug)]
pub struct TrustRing {
    root: [u8; 32],
    /// Root-signed Admin certificates, needed to check the entries they
    /// sign.
    admins: BTreeMap<CertId, AdminCert>,
    crl: Crl,
}

impl TrustRing {
    /// # Errors
    /// `root` is not a valid Ed25519 public key.
    pub fn new(root: [u8; 32]) -> Result<Self, TrustError> {
        VerifyingKey::from_bytes(&root).map_err(|_| TrustError::BadRootKey)?;
        Ok(Self {
            root,
            admins: BTreeMap::new(),
            crl: Crl::default(),
        })
    }

    #[must_use]
    pub fn root(&self) -> [u8; 32] {
        self.root
    }

    #[must_use]
    pub fn crl(&self) -> &Crl {
        &self.crl
    }

    /// The Admins whose certificates this ring has verified, to be sent
    /// along with the CRL so a receiver can check every entry.
    pub fn admins(&self) -> impl Iterator<Item = &AdminCert> {
        self.admins.values()
    }

    fn admin_revoked(&self, admin: CertId) -> bool {
        self.revoked_by(admin, &[CertId::ROOT])
    }

    fn device_revoked(&self, device: &DeviceCert) -> bool {
        self.revoked_by(device.cert_id, &[CertId::ROOT, device.issuer])
    }

    fn revoked_by(&self, cert: CertId, issuers: &[CertId]) -> bool {
        self.crl
            .entries_for(cert)
            .iter()
            .any(|e| issuers.contains(&e.issuer))
    }

    /// Checks an `AdminCert`'s signature and revocation, and remembers it.
    ///
    /// # Errors
    /// [`TrustError::AdminSignature`] or [`TrustError::AdminRevoked`].
    pub fn verify_admin(&mut self, admin: &AdminCert) -> Result<(), TrustError> {
        if !verify(&self.root, &admin.signed_bytes(), &admin.signature) {
            return Err(TrustError::AdminSignature);
        }
        if self.admin_revoked(admin.cert_id) {
            return Err(TrustError::AdminRevoked);
        }
        self.admins.insert(admin.cert_id, admin.clone());
        Ok(())
    }

    /// Verifies a chain presented over a connection whose transport key is
    /// `remote`, in the order of design §4: Admin signature and revocation,
    /// then the `DeviceCert`'s issuer, signature and revocation, then the
    /// role, then the transport key.
    ///
    /// # Errors
    /// The first check that fails.
    pub fn verify_chain(
        &mut self,
        chain: &Chain,
        remote: DeviceId,
        allowed: &[PeerRole],
    ) -> Result<Peer, TrustError> {
        let peer = match chain {
            Chain::Admin(admin) => {
                self.verify_admin(admin)?;
                Peer {
                    device: DeviceId(admin.node_key),
                    role: PeerRole::Admin,
                    admin: admin.cert_id,
                    cert: admin.cert_id,
                    label: admin.label.as_str().to_owned(),
                }
            }
            Chain::Device(admin, device) => {
                self.verify_admin(admin)?;
                if device.issuer != admin.cert_id {
                    return Err(TrustError::WrongIssuer {
                        issuer: device.issuer,
                        admin: admin.cert_id,
                    });
                }
                if !verify(
                    &admin.signing_key,
                    &device.signed_bytes(),
                    &device.signature,
                ) {
                    return Err(TrustError::DeviceSignature);
                }
                if self.device_revoked(device) {
                    return Err(TrustError::DeviceRevoked);
                }
                Peer {
                    device: DeviceId(device.device_key),
                    role: match device.role {
                        DeviceRole::Host => PeerRole::Host,
                        DeviceRole::Client => PeerRole::Client,
                    },
                    admin: admin.cert_id,
                    cert: device.cert_id,
                    label: device.label.as_str().to_owned(),
                }
            }
        };
        if !allowed.contains(&peer.role) {
            return Err(TrustError::RoleNotAllowed(peer.role));
        }
        if peer.device != remote {
            return Err(TrustError::KeyMismatch);
        }
        Ok(peer)
    }

    /// Whether a peer verified earlier is still trusted under the current
    /// CRL.
    #[must_use]
    pub fn still_trusted(&self, peer: &Peer) -> bool {
        if self.admin_revoked(peer.admin) {
            return false;
        }
        match peer.role {
            PeerRole::Admin => true,
            PeerRole::Host | PeerRole::Client => {
                !self.revoked_by(peer.cert, &[CertId::ROOT, peer.admin])
            }
        }
    }

    fn check_entry(
        &self,
        entry: &Revocation,
        issuers: &BTreeMap<CertId, AdminCert>,
    ) -> Result<(), TrustError> {
        let key = if entry.issuer == CertId::ROOT {
            self.root
        } else {
            issuers
                .get(&entry.issuer)
                .or_else(|| self.admins.get(&entry.issuer))
                .ok_or(TrustError::UnknownIssuer {
                    cert: entry.cert_id,
                    issuer: entry.issuer,
                })?
                .signing_key
        };
        if verify(&key, &entry.signed_bytes(), &entry.signature) {
            Ok(())
        } else {
            Err(TrustError::EntrySignature {
                cert: entry.cert_id,
                issuer: entry.issuer,
            })
        }
    }

    /// Merges a received CRL. `issuers` must hold the `AdminCert` of every
    /// non-Root signer this ring has not verified yet. All or nothing: one
    /// entry that does not verify rejects the whole list. Returns how many
    /// entries were new.
    ///
    /// Entries signed by an Admin that is itself revoked are accepted:
    /// a revocation only ever withdraws trust.
    ///
    /// # Errors
    /// An issuer certificate or an entry does not verify, or the list would
    /// exceed its capacity.
    pub fn merge(&mut self, crl: &Crl, issuers: &[AdminCert]) -> Result<usize, TrustError> {
        let mut known = BTreeMap::new();
        for admin in issuers {
            if !verify(&self.root, &admin.signed_bytes(), &admin.signature) {
                return Err(TrustError::AdminSignature);
            }
            known.insert(admin.cert_id, admin.clone());
        }
        let mut merged = self.crl.clone();
        let mut added = 0;
        for entry in crl.entries() {
            self.check_entry(entry, &known)?;
            if merged
                .insert(entry.clone())
                .map_err(|_| TrustError::CrlFull)?
            {
                added += 1;
            }
        }
        self.crl = merged;
        for (id, admin) in known {
            self.admins.entry(id).or_insert(admin);
        }
        Ok(added)
    }
}
