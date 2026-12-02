use std::sync::atomic::{AtomicU64, Ordering};

use core_ports::{HardwareSigner, PortResult, Rng};
use ed25519_dalek::{Signer as _, SigningKey};

/// Deterministic randomness (`SplitMix64`) for reproducible tests.
#[derive(Debug)]
pub struct SeqRng(AtomicU64);

impl SeqRng {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(AtomicU64::new(seed))
    }
}

impl Rng for SeqRng {
    fn fill(&self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let mut z = self
                .0
                .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
                .wrapping_add(0x9e37_79b9_7f4a_7c15);
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
    }
}

/// A software Ed25519 key standing in for the Keystore.
#[derive(Debug)]
pub struct SoftSigner(SigningKey);

impl SoftSigner {
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&seed))
    }
}

impl HardwareSigner for SoftSigner {
    fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    async fn sign(&self, message: &[u8]) -> PortResult<[u8; 64]> {
        Ok(self.0.sign(message).to_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, VerifyingKey};

    #[test]
    fn rng_is_seeded_and_signer_verifies() {
        let (mut a, mut b) = ([0; 13], [0; 13]);
        SeqRng::new(7).fill(&mut a);
        SeqRng::new(7).fill(&mut b);
        assert_eq!(a, b);
        assert_ne!(a, [0; 13]);

        let signer = SoftSigner::from_seed([1; 32]);
        let signature = futures::executor::block_on(signer.sign(b"msg")).unwrap();
        VerifyingKey::from_bytes(&signer.public_key())
            .unwrap()
            .verify_strict(b"msg", &Signature::from_bytes(&signature))
            .unwrap();
    }
}
