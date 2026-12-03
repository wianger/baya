//! Issuing certificates and revocations (design §4).
//!
//! The Root key is software and lives only for the duration of one
//! ceremony; [`RootKey`] wipes it on drop. An Admin signs through a
//! [`HardwareSigner`], whose key never leaves the Keystore. Every signature
//! the hardware returns is verified before it is used.

use core_ports::{HardwareSigner, PortError, PortResult, Rng};
use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole, Label};
use core_schema::frozen::crl::Revocation;
use core_schema::ids::{CertId, UnixMillis};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};

/// A fresh, non-zero certificate ID (zero is the Root's).
#[must_use]
pub fn new_cert_id(rng: &impl Rng) -> CertId {
    loop {
        let mut id = [0; 16];
        rng.fill(&mut id);
        if id != CertId::ROOT.0 {
            return CertId(id);
        }
    }
}

/// The Root signing key. Wiped from memory on drop.
pub struct RootKey(SigningKey);

impl core::fmt::Debug for RootKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("RootKey").field(&self.public()).finish()
    }
}

impl RootKey {
    /// Generates a new Root seed.
    #[must_use]
    pub fn generate(rng: &impl Rng) -> Self {
        let mut seed = [0; 32];
        rng.fill(&mut seed);
        let key = Self(SigningKey::from_bytes(&seed));
        seed.fill(0);
        key
    }

    /// Restores the key from a decrypted backup seed.
    #[must_use]
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(SigningKey::from_bytes(seed))
    }

    #[must_use]
    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    #[must_use]
    pub fn issue_admin(
        &self,
        cert_id: CertId,
        issued_at: UnixMillis,
        node_key: [u8; 32],
        signing_key: [u8; 32],
        label: Label,
    ) -> AdminCert {
        let mut cert = AdminCert {
            cert_id,
            issued_at,
            node_key,
            signing_key,
            label,
            signature: [0; 64],
        };
        cert.signature = self.0.sign(&cert.signed_bytes()).to_bytes();
        cert
    }

    /// A Root revocation: the only kind that revokes an Admin.
    #[must_use]
    pub fn revoke(&self, cert_id: CertId, revoked_at: UnixMillis) -> Revocation {
        let mut entry = Revocation {
            cert_id,
            issuer: CertId::ROOT,
            revoked_at,
            signature: [0; 64],
        };
        entry.signature = self.0.sign(&entry.signed_bytes()).to_bytes();
        entry
    }
}

/// Signs `message` with the Admin's hardware key and checks the result.
async fn hardware_sign(
    signer: &impl HardwareSigner,
    admin: &AdminCert,
    message: &[u8],
) -> PortResult<[u8; 64]> {
    if signer.public_key() != admin.signing_key {
        return Err(PortError::Refused(
            "the signer's key is not this AdminCert's signing key".to_owned(),
        ));
    }
    let signature = signer.sign(message).await?;
    let key = VerifyingKey::from_bytes(&admin.signing_key)
        .map_err(|_| PortError::Corrupt("the signing key is not a valid key".to_owned()))?;
    key.verify_strict(message, &Signature::from_bytes(&signature))
        .map_err(|_| PortError::Corrupt("the hardware returned a bad signature".to_owned()))?;
    Ok(signature)
}

/// Issues a host or client certificate, signed by the Admin's hardware key.
///
/// # Errors
/// The signer does not hold the Admin's key, fails, or returns a signature
/// that does not verify.
pub async fn issue_device(
    signer: &impl HardwareSigner,
    admin: &AdminCert,
    cert_id: CertId,
    role: DeviceRole,
    issued_at: UnixMillis,
    device_key: [u8; 32],
    label: Label,
) -> PortResult<DeviceCert> {
    let mut cert = DeviceCert {
        cert_id,
        issuer: admin.cert_id,
        role,
        issued_at,
        device_key,
        label,
        signature: [0; 64],
    };
    cert.signature = hardware_sign(signer, admin, &cert.signed_bytes()).await?;
    Ok(cert)
}

/// Revokes a device this Admin issued.
///
/// # Errors
/// As for [`issue_device`].
pub async fn revoke_device(
    signer: &impl HardwareSigner,
    admin: &AdminCert,
    cert_id: CertId,
    revoked_at: UnixMillis,
) -> PortResult<Revocation> {
    let mut entry = Revocation {
        cert_id,
        issuer: admin.cert_id,
        revoked_at,
        signature: [0; 64],
    };
    entry.signature = hardware_sign(signer, admin, &entry.signed_bytes()).await?;
    Ok(entry)
}
