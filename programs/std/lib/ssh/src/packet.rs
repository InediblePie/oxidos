//! The binary packet protocol (RFC 4253 section 6) with the one cipher this crate offers,
//! `chacha20-poly1305@openssh.com` (PROTOCOL.chacha20poly1305 in the OpenSSH sources):
//!
//! ```text
//! packet:   uint32 length | byte padding_length | payload | padding     (before keys: plain)
//! protected: ChaCha20(K_1, seq).xor(length) | ChaCha20(K_2, seq, counter 1).xor(rest) | tag
//! tag = Poly1305(first 32 bytes of ChaCha20(K_2, seq, counter 0)) over the two encrypted parts
//! ```
//! `K_2` is the first 32 bytes of the 64-byte key, `K_1` the last 32. The nonce is the packet's
//! sequence number as 8 big-endian bytes. The length is encrypted by its own key so that nothing
//! about the packet is readable before the tag has been checked.

use crate::Error;
use csprng::chacha20_block;
use poly1305::Poly1305;
use poly1305::universal_hash::KeyInit;
use subtle::ConstantTimeEq;

/// The largest packet accepted (RFC 4253 asks for at least 35000).
pub const MAX_PACKET: usize = 256 * 1024;
const TAG_LEN: usize = 16;

pub struct Keys {
    main: [u8; 32],
    header: [u8; 32],
}

impl Keys {
    /// From the 64 bytes the key exchange derived.
    pub fn from_bytes(k: &[u8; 64]) -> Keys {
        let (mut main, mut header) = ([0u8; 32], [0u8; 32]);
        main.copy_from_slice(&k[..32]);
        header.copy_from_slice(&k[32..]);
        Keys { main, header }
    }
}

/// The ChaCha20 nonce for a sequence number: OpenSSH's 64-bit counter and 64-bit nonce layout is
/// the IETF one with the counter's high word (and nothing else) zero in front of the nonce.
fn nonce(seq: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[8..].copy_from_slice(&seq.to_be_bytes());
    n
}

/// XOR `data` with the ChaCha20 stream of `key` and `seq`, from block `counter`.
fn xor_stream(key: &[u8; 32], seq: u32, counter: u32, data: &mut [u8]) {
    let n = nonce(seq);
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        let block = chacha20_block(key, counter + i as u32, &n);
        for (d, k) in chunk.iter_mut().zip(block) {
            *d ^= k;
        }
    }
}

fn tag(main: &[u8; 32], seq: u32, data: &[u8]) -> [u8; 16] {
    let block = chacha20_block(main, 0, &nonce(seq));
    let mut key = poly1305::Key::default();
    key.copy_from_slice(&block[..32]);
    let t = Poly1305::new(&key).compute_unpadded(data);
    let mut out = [0u8; 16];
    out.copy_from_slice(&t);
    out
}

#[derive(Default)]
struct Direction {
    keys: Option<Keys>,
    seq: u32,
}

#[derive(Default)]
pub struct Transport {
    send: Direction,
    recv: Direction,
    inbuf: Vec<u8>,
}

impl Transport {
    pub fn new() -> Transport {
        Transport::default()
    }

    /// Sequence number of the next packet to be received (what `UNIMPLEMENTED` must carry).
    pub fn recv_seq(&self) -> u32 {
        self.recv.seq
    }

    pub fn send_seq(&self) -> u32 {
        self.send.seq
    }

    /// After sending `NEWKEYS`: protect what follows with `keys`. In strict key exchange mode the
    /// sequence number starts again at 0.
    pub fn install_send(&mut self, keys: Keys, strict: bool) {
        self.send.keys = Some(keys);
        if strict {
            self.send.seq = 0;
        }
    }

    /// After receiving `NEWKEYS`.
    pub fn install_recv(&mut self, keys: Keys, strict: bool) {
        self.recv.keys = Some(keys);
        if strict {
            self.recv.seq = 0;
        }
    }

    /// Whether the send direction is protected yet.
    pub fn encrypting(&self) -> bool {
        self.send.keys.is_some()
    }

    /// Frame (and protect) `payload` and append the packet to `out`. `random` fills the padding.
    pub fn encode(&mut self, payload: &[u8], random: &mut dyn FnMut(&mut [u8]), out: &mut Vec<u8>) {
        let encrypted = self.send.keys.is_some();
        // Before keys the padding aligns length field included; with the AEAD cipher the length
        // is not part of what is aligned.
        let head = if encrypted { 1 } else { 5 };
        let mut pad = 8 - (head + payload.len()) % 8;
        if pad < 4 {
            pad += 8;
        }
        let mut body = Vec::with_capacity(1 + payload.len() + pad);
        body.push(pad as u8);
        body.extend_from_slice(payload);
        let at = body.len();
        body.resize(at + pad, 0);
        random(&mut body[at..]);
        let mut length = (body.len() as u32).to_be_bytes();
        let seq = self.send.seq;
        match &self.send.keys {
            None => {
                out.extend_from_slice(&length);
                out.extend_from_slice(&body);
            }
            Some(k) => {
                xor_stream(&k.header, seq, 0, &mut length);
                xor_stream(&k.main, seq, 1, &mut body);
                let start = out.len();
                out.extend_from_slice(&length);
                out.extend_from_slice(&body);
                let t = tag(&k.main, seq, &out[start..]);
                out.extend_from_slice(&t);
            }
        }
        self.send.seq = self.send.seq.wrapping_add(1);
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.inbuf.extend_from_slice(data);
    }

    /// The payload of the next complete packet, if one has arrived.
    pub fn decode(&mut self) -> Result<Option<Vec<u8>>, Error> {
        let seq = self.recv.seq;
        let (total, body_start, body): (usize, usize, Vec<u8>);
        match &self.recv.keys {
            None => {
                if self.inbuf.len() < 4 {
                    return Ok(None);
                }
                let len = u32::from_be_bytes([self.inbuf[0], self.inbuf[1], self.inbuf[2], self.inbuf[3]]) as usize;
                if !(5..=MAX_PACKET).contains(&len) {
                    return Err(Error::Malformed);
                }
                if self.inbuf.len() < 4 + len {
                    return Ok(None);
                }
                total = 4 + len;
                body_start = 4;
                body = self.inbuf[4..4 + len].to_vec();
            }
            Some(k) => {
                if self.inbuf.len() < 4 {
                    return Ok(None);
                }
                let mut lb = [self.inbuf[0], self.inbuf[1], self.inbuf[2], self.inbuf[3]];
                xor_stream(&k.header, seq, 0, &mut lb);
                let len = u32::from_be_bytes(lb) as usize;
                if !(5..=MAX_PACKET).contains(&len) {
                    return Err(Error::Malformed);
                }
                if self.inbuf.len() < 4 + len + TAG_LEN {
                    return Ok(None);
                }
                let want = tag(&k.main, seq, &self.inbuf[..4 + len]);
                if !bool::from(want.ct_eq(&self.inbuf[4 + len..4 + len + TAG_LEN])) {
                    return Err(Error::BadMac);
                }
                let mut b = self.inbuf[4..4 + len].to_vec();
                xor_stream(&k.main, seq, 1, &mut b);
                total = 4 + len + TAG_LEN;
                body_start = 4;
                body = b;
            }
        }
        let _ = body_start;
        let pad = body[0] as usize;
        if pad < 4 || pad + 1 > body.len() {
            return Err(Error::Malformed);
        }
        let payload = body[1..body.len() - pad].to_vec();
        self.inbuf.drain(..total);
        self.recv.seq = self.recv.seq.wrapping_add(1);
        Ok(Some(payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng() -> impl FnMut(&mut [u8]) {
        let mut x = 0x1234_5678u32;
        move |b: &mut [u8]| {
            for v in b {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *v = x as u8;
            }
        }
    }

    fn keys(seed: u8) -> Keys {
        Keys::from_bytes(&core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)))
    }

    /// RFC 8439 section 2.5.2: the Poly1305 one-time authenticator.
    #[test]
    fn poly1305_matches_the_rfc() {
        let key: [u8; 32] = [
            0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5, 0x06, 0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d, 0xb2, 0xfd, 0x4a, 0xbf, 0xf6, 0xaf, 0x41, 0x49, 0xf5, 0x1b,
        ];
        let mut k = poly1305::Key::default();
        k.copy_from_slice(&key);
        let t = Poly1305::new(&k).compute_unpadded(b"Cryptographic Forum Research Group");
        assert_eq!(t.as_slice(), [0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c, 0x01, 0x27, 0xa9]);
    }

    #[test]
    fn plain_packets_round_trip_and_are_aligned() {
        let (mut a, mut b) = (Transport::new(), Transport::new());
        let mut r = rng();
        for len in [0usize, 1, 2, 3, 4, 5, 11, 12, 100, 1000] {
            let payload: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let mut wire = Vec::new();
            a.encode(&payload, &mut r, &mut wire);
            assert_eq!(wire.len() % 8, 0, "len {len}");
            assert!(wire[4] >= 4, "padding too short");
            // Delivered in small pieces.
            for piece in wire.chunks(3) {
                assert_eq!(b.decode().unwrap(), None);
                b.feed(piece);
            }
            assert_eq!(b.decode().unwrap(), Some(payload));
        }
    }

    #[test]
    fn encrypted_packets_round_trip_across_the_sequence_numbers() {
        let (mut a, mut b) = (Transport::new(), Transport::new());
        let mut r = rng();
        a.install_send(keys(1), false);
        b.install_recv(keys(1), false);
        for i in 0..300u32 {
            let payload = vec![i as u8; (i as usize * 37) % 700];
            let mut wire = Vec::new();
            a.encode(&payload, &mut r, &mut wire);
            assert_eq!((wire.len() - 4 - TAG_LEN) % 8, 0, "the body is a multiple of the block size");
            b.feed(&wire);
            assert_eq!(b.decode().unwrap(), Some(payload), "packet {i}");
        }
        assert_eq!((a.send_seq(), b.recv_seq()), (300, 300));
    }

    #[test]
    fn a_flipped_bit_anywhere_is_caught() {
        let mut r = rng();
        let mut a = Transport::new();
        a.install_send(keys(2), false);
        let mut wire = Vec::new();
        a.encode(b"attack at dawn", &mut r, &mut wire);
        for i in 0..wire.len() {
            let mut b = Transport::new();
            b.install_recv(keys(2), false);
            let mut bad = wire.clone();
            bad[i] ^= 0x40;
            b.feed(&bad);
            // A damaged length may also make the packet look incomplete (nothing is accepted
            // either way); what must never happen is a decoded payload.
            match b.decode() {
                Ok(Some(p)) => panic!("byte {i}: accepted {p:?}"),
                _ => {}
            }
        }
        // And the right key is needed.
        let mut b = Transport::new();
        b.install_recv(keys(3), false);
        b.feed(&wire);
        assert!(b.decode().is_err());
    }

    #[test]
    fn packets_cannot_be_replayed_or_reordered() {
        let mut r = rng();
        let (mut a, mut b) = (Transport::new(), Transport::new());
        a.install_send(keys(4), false);
        b.install_recv(keys(4), false);
        let (mut p1, mut p2) = (Vec::new(), Vec::new());
        a.encode(b"one", &mut r, &mut p1);
        a.encode(b"two", &mut r, &mut p2);
        b.feed(&p2);
        assert!(b.decode().is_err(), "the second packet first");
        let mut b = Transport::new();
        b.install_recv(keys(4), false);
        b.feed(&p1);
        assert!(b.decode().unwrap().is_some());
        b.feed(&p1);
        assert!(b.decode().is_err(), "a replay");
    }

    #[test]
    fn strict_mode_restarts_the_sequence_numbers() {
        let mut r = rng();
        let (mut a, mut b) = (Transport::new(), Transport::new());
        let mut wire = Vec::new();
        a.encode(b"kexinit", &mut r, &mut wire);
        a.encode(b"newkeys", &mut r, &mut wire);
        b.feed(&wire);
        assert!(b.decode().unwrap().is_some() && b.decode().unwrap().is_some());
        a.install_send(keys(5), true);
        b.install_recv(keys(5), true);
        assert_eq!((a.send_seq(), b.recv_seq()), (0, 0));
        let mut w = Vec::new();
        a.encode(b"after", &mut r, &mut w);
        b.feed(&w);
        assert_eq!(b.decode().unwrap(), Some(b"after".to_vec()));
        // Without strict mode the numbers keep counting, and a mismatch is a MAC error.
        let (mut c, mut d) = (Transport::new(), Transport::new());
        let mut w = Vec::new();
        c.encode(b"x", &mut r, &mut w);
        d.feed(&w);
        d.decode().unwrap();
        c.install_send(keys(6), true); // the sender restarts, the receiver does not
        d.install_recv(keys(6), false);
        let mut w = Vec::new();
        c.encode(b"y", &mut r, &mut w);
        d.feed(&w);
        assert!(d.decode().is_err());
    }

    #[test]
    fn absurd_lengths_are_refused() {
        let mut t = Transport::new();
        t.feed(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]);
        assert_eq!(t.decode(), Err(Error::Malformed));
        let mut t = Transport::new();
        t.feed(&[0, 0, 0, 2, 0, 0]);
        assert_eq!(t.decode(), Err(Error::Malformed));
    }
}
