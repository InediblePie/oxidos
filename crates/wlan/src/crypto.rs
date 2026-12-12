//! What WPA2-Personal needs (IEEE 802.11 §12.7): SHA-1, HMAC-SHA1, the PBKDF2 that turns a
//! passphrase into the PSK, the PRF that derives session keys, and RFC 3394 key unwrap. SHA-1 is
//! broken for signatures; its use here as a MAC and KDF is what the standard requires.

use aes::Aes128;
use aes::cipher::{BlockCipherDecrypt, KeyInit};
use alloc::vec::Vec;

const BLOCK: usize = 64;

#[derive(Clone)]
struct Sha1 {
    h: [u32; 5],
    buf: [u8; BLOCK],
    used: usize,
    len: u64,
}

impl Sha1 {
    fn new() -> Sha1 {
        Sha1 { h: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0], buf: [0; BLOCK], used: 0, len: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        while !data.is_empty() {
            let n = data.len().min(BLOCK - self.used);
            self.buf[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
            if self.used == BLOCK {
                self.compress();
                self.used = 0;
            }
        }
    }

    fn compress(&mut self) {
        let mut w = [0u32; 80];
        for (i, c) in self.buf.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (h, v) in self.h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }

    fn finish(mut self) -> [u8; 20] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.used != BLOCK - 8 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0; 20];
        for (o, h) in out.chunks_exact_mut(4).zip(self.h) {
            o.copy_from_slice(&h.to_be_bytes());
        }
        out
    }
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut s = Sha1::new();
    s.update(data);
    s.finish()
}

/// HMAC-SHA1 with the two pads already absorbed, so PBKDF2 does not redo them 4096 times.
#[derive(Clone)]
struct Hmac {
    inner: Sha1,
    outer: Sha1,
}

impl Hmac {
    fn new(key: &[u8]) -> Hmac {
        let mut k = [0u8; BLOCK];
        if key.len() > BLOCK {
            k[..20].copy_from_slice(&sha1(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha1::new();
        inner.update(&k.map(|b| b ^ 0x36));
        let mut outer = Sha1::new();
        outer.update(&k.map(|b| b ^ 0x5C));
        Hmac { inner, outer }
    }

    fn mac(&self, parts: &[&[u8]]) -> [u8; 20] {
        let mut inner = self.inner.clone();
        for p in parts {
            inner.update(p);
        }
        let mut outer = self.outer.clone();
        outer.update(&inner.finish());
        outer.finish()
    }
}

pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    Hmac::new(key).mac(&[data])
}

/// The pre-shared key of a passphrase (8 to 63 printable characters) on a network: PBKDF2 with
/// 4096 rounds, the SSID as salt.
pub fn psk(passphrase: &str, ssid: &[u8]) -> Option<[u8; 32]> {
    let p = passphrase.as_bytes();
    if !(8..=63).contains(&p.len()) || !p.iter().all(|b| (0x20..=0x7E).contains(b)) || ssid.is_empty() || ssid.len() > 32 {
        return None;
    }
    let hmac = Hmac::new(p);
    let mut out = [0u8; 32];
    for (index, block) in out.chunks_mut(20).enumerate() {
        let mut u = hmac.mac(&[ssid, &(index as u32 + 1).to_be_bytes()]);
        let mut t = u;
        for _ in 1..4096 {
            u = hmac.mac(&[&u]);
            for (t, u) in t.iter_mut().zip(u) {
                *t ^= u;
            }
        }
        block.copy_from_slice(&t[..block.len()]);
    }
    Some(out)
}

/// The 802.11 PRF: fill `out` from `key`, a label and context data.
pub fn prf(key: &[u8], label: &str, data: &[u8], out: &mut [u8]) {
    let hmac = Hmac::new(key);
    for (i, chunk) in out.chunks_mut(20).enumerate() {
        let block = hmac.mac(&[label.as_bytes(), &[0], data, &[i as u8]]);
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
}

/// RFC 3394 unwrap with a 128-bit key. `None` if the length or the integrity value is wrong.
pub fn key_unwrap(kek: &[u8; 16], wrapped: &[u8]) -> Option<Vec<u8>> {
    if wrapped.len() < 24 || !wrapped.len().is_multiple_of(8) {
        return None;
    }
    let cipher = Aes128::new(kek.into());
    let n = wrapped.len() / 8 - 1;
    let mut a = u64::from_be_bytes(wrapped[..8].try_into().ok()?);
    let mut r = wrapped[8..].to_vec();
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let mut block = [0u8; 16];
            block[..8].copy_from_slice(&(a ^ (n * j + i + 1) as u64).to_be_bytes());
            block[8..].copy_from_slice(&r[i * 8..i * 8 + 8]);
            cipher.decrypt_block((&mut block).into());
            a = u64::from_be_bytes(block[..8].try_into().ok()?);
            r[i * 8..i * 8 + 8].copy_from_slice(&block[8..]);
        }
    }
    (a == 0xA6A6_A6A6_A6A6_A6A6).then_some(r)
}

/// Comparison whose time does not depend on where the difference is.
pub fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}
