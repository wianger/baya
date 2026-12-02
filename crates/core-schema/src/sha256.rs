//! Streaming SHA-256 usable in `const` context (FIPS 180-4).
//!
//! [`Sha256::update`] takes and returns the state by value so the schema walker
//! can fold the whole type tree into one `const` without a fixed-size buffer.

const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// SHA-256 state. Build with [`Sha256::new`], feed with [`Sha256::update`].
#[derive(Clone, Copy, Debug)]
pub struct Sha256 {
    h: [u32; 8],
    block: [u8; 64],
    filled: usize,
    total_len: u64,
}

impl Sha256 {
    /// The initial state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            h: H0,
            block: [0; 64],
            filled: 0,
            total_len: 0,
        }
    }

    /// Absorbs `bytes`.
    #[must_use]
    pub const fn update(mut self, bytes: &[u8]) -> Self {
        let mut i = 0;
        while i < bytes.len() {
            self.block[self.filled] = bytes[i];
            self.filled += 1;
            if self.filled == 64 {
                self.h = compress(self.h, &self.block);
                self.filled = 0;
            }
            i += 1;
        }
        self.total_len = self.total_len.wrapping_add(bytes.len() as u64);
        self
    }

    /// Pads, finishes, and returns the digest.
    #[must_use]
    pub const fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.filled] = 0x80;
        self.filled += 1;
        if self.filled > 56 {
            while self.filled < 64 {
                self.block[self.filled] = 0;
                self.filled += 1;
            }
            self.h = compress(self.h, &self.block);
            self.filled = 0;
        }
        while self.filled < 56 {
            self.block[self.filled] = 0;
            self.filled += 1;
        }
        let len = bit_len.to_be_bytes();
        let mut i = 0;
        while i < 8 {
            self.block[56 + i] = len[i];
            i += 1;
        }
        self.h = compress(self.h, &self.block);

        let mut out = [0; 32];
        let mut word = 0;
        while word < 8 {
            let bytes = self.h[word].to_be_bytes();
            let mut b = 0;
            while b < 4 {
                out[word * 4 + b] = bytes[b];
                b += 1;
            }
            word += 1;
        }
        out
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

#[expect(clippy::many_single_char_names, reason = "FIPS 180-4 names")]
const fn compress(mut h: [u32; 8], block: &[u8; 64]) -> [u32; 8] {
    let mut w = [0u32; 64];
    let mut t = 0;
    while t < 16 {
        w[t] = u32::from_be_bytes([
            block[t * 4],
            block[t * 4 + 1],
            block[t * 4 + 2],
            block[t * 4 + 3],
        ]);
        t += 1;
    }
    while t < 64 {
        let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
        let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
        w[t] = w[t - 16]
            .wrapping_add(s0)
            .wrapping_add(w[t - 7])
            .wrapping_add(s1);
        t += 1;
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
    t = 0;
    while t < 64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[t])
            .wrapping_add(w[t]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
        t += 1;
    }

    let add = [a, b, c, d, e, f, g, hh];
    let mut i = 0;
    while i < 8 {
        h[i] = h[i].wrapping_add(add[i]);
        i += 1;
    }
    h
}

#[cfg(test)]
mod tests {
    use super::Sha256;
    use sha2::Digest as _;

    fn reference(data: &[u8]) -> [u8; 32] {
        sha2::Sha256::digest(data).into()
    }

    #[test]
    fn matches_fips_vectors() {
        const ABC: [u8; 32] = Sha256::new().update(b"abc").finalize();
        assert_eq!(ABC, reference(b"abc"));
        assert_eq!(Sha256::new().finalize(), reference(b""));
    }

    #[test]
    fn matches_reference_across_block_boundaries_and_split_updates() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 31 % 251) as u8).collect();
        for len in [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 128, 999, 1000] {
            let whole = Sha256::new().update(&data[..len]).finalize();
            assert_eq!(whole, reference(&data[..len]), "len {len}");
            for split in [0, 1.min(len), len / 2, len] {
                let parts = Sha256::new()
                    .update(&data[..split])
                    .update(&data[split..len])
                    .finalize();
                assert_eq!(parts, whole, "len {len} split {split}");
            }
        }
    }
}
