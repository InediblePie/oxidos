//! The kernel's random generator as pure logic (ADR 0022).
//!
//! * [`chacha20_block`]: the ChaCha20 block function (RFC 8439), the only primitive.
//! * [`Csprng`]: a 256-bit key. `fill` expands it with ChaCha20 and replaces the key with the
//!   first 32 bytes of the stream *before* returning anything, so a later compromise of the state
//!   reveals nothing that was handed out earlier ("fast key erasure"). `reseed` folds new
//!   material into the key with SHA-256, so the generator can only get stronger from inputs, never
//!   weaker (an attacker who knows the key and all the inputs but one still has to guess that one).
//! * [`Pool`]: a cheap, lock-free-friendly accumulator for event timings that interrupt handlers
//!   may feed; the kernel drains it into `Csprng::reseed`.
//!
//! The crate does no I/O and knows nothing about where entropy comes from: the kernel's
//! `entropy.rs` gathers it (RDSEED, RDRAND, timing, the RTC, the saved seed).
#![cfg_attr(not(test), no_std)]

use accounts::Sha256;

/// ChaCha20 block function: 64 bytes of key stream for `key`, a 32-bit block `counter` and a
/// 96-bit `nonce` (RFC 8439 section 2.3).
pub fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    const SIGMA: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];
    let mut s = [0u32; 16];
    s[..4].copy_from_slice(&SIGMA);
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    s[12] = counter;
    for i in 0..3 {
        s[13 + i] = u32::from_le_bytes([nonce[4 * i], nonce[4 * i + 1], nonce[4 * i + 2], nonce[4 * i + 3]]);
    }
    let mut x = s;
    fn quarter(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(16);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(12);
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(8);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(7);
    }
    for _ in 0..10 {
        quarter(&mut x, 0, 4, 8, 12);
        quarter(&mut x, 1, 5, 9, 13);
        quarter(&mut x, 2, 6, 10, 14);
        quarter(&mut x, 3, 7, 11, 15);
        quarter(&mut x, 0, 5, 10, 15);
        quarter(&mut x, 1, 6, 11, 12);
        quarter(&mut x, 2, 7, 8, 13);
        quarter(&mut x, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&x[i].wrapping_add(s[i]).to_le_bytes());
    }
    out
}

/// The generator. Starts unseeded: [`Csprng::fill`] works but the output is a fixed function of
/// nothing; callers that care check [`Csprng::seeded`] (the kernel seeds before user mode).
pub struct Csprng {
    key: [u8; 32],
    /// Number of `reseed` calls so far.
    reseeds: u64,
    /// Bytes of material folded in so far (a rough measure for `/sys/random`, not an entropy
    /// estimate: nothing here pretends to know how much of it was unpredictable).
    material: u64,
    served: u64,
}

impl Default for Csprng {
    fn default() -> Self {
        Self::new()
    }
}

impl Csprng {
    pub const fn new() -> Csprng {
        Csprng { key: [0; 32], reseeds: 0, material: 0, served: 0 }
    }

    /// Mix `material` into the key: `key = SHA-256(label, key, reseeds, material)`.
    pub fn reseed(&mut self, material: &[u8]) {
        let mut h = Sha256::new();
        h.update(b"rustos csprng reseed v1");
        h.update(&self.key);
        h.update(&self.reseeds.to_le_bytes());
        h.update(&(material.len() as u64).to_le_bytes());
        h.update(material);
        self.key = h.finish();
        self.reseeds += 1;
        self.material += material.len() as u64;
    }

    /// True once at least one `reseed` has happened.
    pub fn seeded(&self) -> bool {
        self.reseeds > 0
    }

    pub fn reseeds(&self) -> u64 {
        self.reseeds
    }

    pub fn material(&self) -> u64 {
        self.material
    }

    pub fn served(&self) -> u64 {
        self.served
    }

    /// Fill `out` with random bytes and erase the key that produced them.
    pub fn fill(&mut self, out: &mut [u8]) {
        let nonce = [0u8; 12];
        // Block 0 gives the next key (and 32 spare bytes that are handed out as well).
        let first = chacha20_block(&self.key, 0, &nonce);
        let mut next_key = [0u8; 32];
        next_key.copy_from_slice(&first[..32]);
        let mut counter = 1u32;
        let mut spare = [0u8; 32];
        spare.copy_from_slice(&first[32..]);
        let mut spare_left = &spare[..];
        let mut done = 0;
        while done < out.len() {
            let n;
            if !spare_left.is_empty() {
                n = spare_left.len().min(out.len() - done);
                out[done..done + n].copy_from_slice(&spare_left[..n]);
                spare_left = &spare_left[n..];
            } else {
                let block = chacha20_block(&self.key, counter, &nonce);
                counter = counter.wrapping_add(1);
                n = block.len().min(out.len() - done);
                out[done..done + n].copy_from_slice(&block[..n]);
                // One key must not be asked for more than 2^32 blocks; refresh it if a huge
                // request ever gets that far.
                if counter == u32::MAX {
                    self.key = next_key;
                    next_key = chacha20_block(&self.key, 0, &nonce)[..32].try_into().unwrap();
                    counter = 1;
                }
            }
            done += n;
        }
        self.key = next_key;
        self.served += out.len() as u64;
        // Best effort: do not leave the old key's stream lying in locals.
        spare.fill(0);
    }

    pub fn u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill(&mut b);
        u64::from_le_bytes(b)
    }
}

/// An accumulator for small, frequent inputs (interrupt timings). `mix` is a handful of integer
/// operations on one word of state, so it is cheap enough for an interrupt handler; the quality
/// comes later, when the kernel hashes the whole state into the generator with `Csprng::reseed`.
/// Not a cryptographic object by itself.
#[derive(Clone, Copy, Default)]
pub struct Pool {
    pub words: [u64; 4],
    pub count: u64,
}

impl Pool {
    pub const fn new() -> Pool {
        Pool { words: [0; 4], count: 0 }
    }

    pub fn mix(&mut self, value: u64) {
        let i = (self.count & 3) as usize;
        let w = self.words[i] ^ value;
        // xorshift-multiply scramble, then diffuse into the next word.
        let w = (w ^ (w >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let w = w ^ (w >> 32);
        self.words[i] = w.rotate_left(17);
        self.words[(i + 1) & 3] ^= w;
        self.count += 1;
    }

    /// The state as bytes, for `reseed`.
    pub fn bytes(&self) -> [u8; 40] {
        let mut b = [0u8; 40];
        for (i, w) in self.words.iter().enumerate() {
            b[8 * i..8 * i + 8].copy_from_slice(&w.to_le_bytes());
        }
        b[32..].copy_from_slice(&self.count.to_le_bytes());
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> alloc_free::Hex<'_> {
        alloc_free::Hex(b)
    }
    mod alloc_free {
        pub struct Hex<'a>(pub &'a [u8]);
        impl core::fmt::Display for Hex<'_> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                for b in self.0 {
                    write!(f, "{b:02x}")?;
                }
                Ok(())
            }
        }
    }

    /// RFC 8439 section 2.3.2.
    #[test]
    fn chacha20_block_matches_rfc_8439() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let nonce = [0, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        let out = chacha20_block(&key, 1, &nonce);
        assert_eq!(
            std::format!("{}", hex(&out)),
            "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4ed2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
        );
    }

    /// RFC 8439 appendix A.1 test vector 1: all-zero key, nonce and counter.
    #[test]
    fn chacha20_block_zero_key() {
        let out = chacha20_block(&[0; 32], 0, &[0; 12]);
        assert_eq!(
            std::format!("{}", hex(&out)),
            "76b8e0ada0f13d90405d6ae55386bd28bdd219b8a08ded1aa836efcc8b770dc7da41597c5157488d7724e03fb8d84a376a43b8f41518a11cc387b669b2ee6586"
        );
    }

    #[test]
    fn same_seed_same_stream_different_seed_different() {
        let (mut a, mut b, mut c) = (Csprng::new(), Csprng::new(), Csprng::new());
        a.reseed(b"one");
        b.reseed(b"one");
        c.reseed(b"two");
        let (mut x, mut y, mut z) = ([0u8; 100], [0u8; 100], [0u8; 100]);
        a.fill(&mut x);
        b.fill(&mut y);
        c.fill(&mut z);
        assert_eq!(x, y);
        assert_ne!(x, z);
    }

    #[test]
    fn successive_requests_differ_and_the_key_is_erased() {
        let mut g = Csprng::new();
        g.reseed(b"seed");
        let before = g.key;
        let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
        g.fill(&mut a);
        g.fill(&mut b);
        assert_ne!(a, b);
        assert_ne!(g.key, before);
        // The new key is not any 32-byte window of what was handed out.
        let key = g.key;
        assert!(!a.windows(32).chain(b.windows(32)).any(|w| w == key));
    }

    #[test]
    fn request_sizes_do_not_change_the_stream() {
        // One call of 200 bytes equals the same bytes as the first 200 of a bigger call.
        let mut a = Csprng::new();
        let mut b = Csprng::new();
        a.reseed(b"k");
        b.reseed(b"k");
        let (mut x, mut y) = ([0u8; 200], [0u8; 300]);
        a.fill(&mut x);
        b.fill(&mut y);
        assert_eq!(x[..], y[..200]);
    }

    #[test]
    fn output_is_balanced() {
        let mut g = Csprng::new();
        g.reseed(b"stat");
        let mut buf = [0u8; 65536];
        g.fill(&mut buf);
        let ones: u32 = buf.iter().map(|b| b.count_ones()).sum();
        let total = buf.len() as u32 * 8;
        // 6 sigma around half is about +-1500 bits for 524288 bits.
        assert!(ones.abs_diff(total / 2) < 2000, "{ones} of {total}");
        let mut counts = [0u32; 256];
        for &b in &buf {
            counts[b as usize] += 1;
        }
        assert!(counts.iter().all(|&c| c > 150 && c < 370), "byte histogram is lopsided");
    }

    #[test]
    fn reseed_chains_and_counts() {
        let mut g = Csprng::new();
        assert!(!g.seeded());
        g.reseed(b"a");
        let k1 = g.key;
        g.reseed(b"a");
        assert_ne!(k1, g.key, "the same input twice must still move the key");
        assert!(g.seeded());
        assert_eq!((g.reseeds(), g.material()), (2, 2));
        let mut one = [0u8; 10];
        g.fill(&mut one);
        assert_eq!(g.served(), 10);
    }

    #[test]
    fn pool_changes_with_every_input_and_depends_on_order() {
        let mut a = Pool::new();
        let mut seen = std::collections::HashSet::new();
        for i in 0..1000u64 {
            a.mix(i.wrapping_mul(0x9E37_79B9));
            assert!(seen.insert(a.bytes()), "state repeated at {i}");
        }
        let (mut p, mut q) = (Pool::new(), Pool::new());
        p.mix(1);
        p.mix(2);
        q.mix(2);
        q.mix(1);
        assert_ne!(p.bytes(), q.bytes());
    }
}
