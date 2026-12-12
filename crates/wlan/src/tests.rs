//! Published vectors for the primitives; for the handshake, an access point written here (so it
//! checks the logic, not interoperability with a real one).

use crate::crypto::{self, hmac_sha1, key_unwrap, sha1};
use crate::eapol::{derive, key_packet};
use crate::frame::{self, STATION_RSN, Security};
use crate::station::{Action, Failure, Station};
use crate::{BROADCAST, Mac};
use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.split_whitespace().collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

const AP: Mac = [2, 0, 0, 0, 0, 1];
const STA: Mac = [2, 0, 0, 0, 0, 2];

#[test]
fn sha1_and_hmac() {
    assert_eq!(sha1(b"abc")[..], hex("a9993e364706816aba3e25717850c26c9cd0d89d"));
    assert_eq!(sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")[..], hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1"));
    assert_eq!(hmac_sha1(&[0x0B; 20], b"Hi There")[..], hex("b617318655057264e28bc0b6fb378c8ef146be00"));
    // A key longer than a block (RFC 2202, case 6).
    assert_eq!(hmac_sha1(&[0xAA; 80], b"Test Using Larger Than Block-Size Key - Hash Key First")[..], hex("aa4ae5e15272d00e95705637ce8a3b55ed402112"));
}

/// IEEE 802.11 Annex J, "passphrase to PSK" test vector.
#[test]
fn passphrase() {
    assert_eq!(crypto::psk("password", b"IEEE").unwrap()[..], hex("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e"));
    assert_eq!(crypto::psk("short", b"IEEE"), None);
    assert_eq!(crypto::psk("password", b""), None);
}

/// IEEE 802.11 Annex J, PRF test vector 1.
#[test]
fn prf() {
    let mut out = [0; 24];
    crypto::prf(&[0x0B; 20], "prefix", b"Hi There", &mut out);
    assert_eq!(out[..], hex("bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606"));
}

/// RFC 3394 §4.1.
#[test]
fn unwrap() {
    let kek: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
    let mut wrapped = hex("1FA68B0A8112B447 AEF34BD8FB5A7B82 9D3E862371D2CFE5");
    assert_eq!(key_unwrap(&kek, &wrapped).unwrap(), hex("00112233445566778899aabbccddeeff"));
    wrapped[10] ^= 1;
    assert_eq!(key_unwrap(&kek, &wrapped), None);
    assert_eq!(key_unwrap(&kek, &wrapped[..17]), None);
}

fn wrap(kek: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(kek.into());
    let n = plain.len() / 8;
    let mut a = 0xA6A6_A6A6_A6A6_A6A6u64;
    let mut r = plain.to_vec();
    for j in 0..6 {
        for i in 0..n {
            let mut block = [0u8; 16];
            block[..8].copy_from_slice(&a.to_be_bytes());
            block[8..].copy_from_slice(&r[i * 8..i * 8 + 8]);
            cipher.encrypt_block((&mut block).into());
            a = u64::from_be_bytes(block[..8].try_into().unwrap()) ^ (n * j + i + 1) as u64;
            r[i * 8..i * 8 + 8].copy_from_slice(&block[8..]);
        }
    }
    [&a.to_be_bytes()[..], &r].concat()
}

fn management(kind: u8, body: &[u8]) -> Vec<u8> {
    [&[kind, 0, 0, 0][..], &STA, &AP, &AP, &[0, 0], body].concat()
}

fn beacon(ssid: &[u8], rsn: &[u8]) -> Vec<u8> {
    let mut f = [&[frame::BEACON, 0, 0, 0][..], &BROADCAST, &AP, &AP, &[0, 0]].concat();
    f.extend_from_slice(&[0; 8]);
    f.extend_from_slice(&[100, 0, 0x11, 0x04]);
    f.extend_from_slice(&[0, ssid.len() as u8]);
    f.extend_from_slice(ssid);
    f.extend_from_slice(&[3, 1, 6]);
    f.extend_from_slice(rsn);
    f
}

const PAIRWISE: u16 = 1 << 3;
const INSTALL: u16 = 1 << 6;
const ACK: u16 = 1 << 7;
const MIC: u16 = 1 << 8;
const SECURE: u16 = 1 << 9;
const ENCRYPTED: u16 = 1 << 12;

struct Ap {
    pmk: [u8; 32],
    anonce: [u8; 32],
    ptk: [u8; 48],
    replay: u64,
}

impl Ap {
    fn new(passphrase: &str) -> Ap {
        Ap { pmk: crypto::psk(passphrase, b"home").unwrap(), anonce: [7; 32], ptk: [0; 48], replay: 0 }
    }

    fn message_1(&mut self) -> Vec<u8> {
        self.replay += 1;
        key_packet(PAIRWISE | ACK, self.replay, &self.anonce, [0; 8], &[], None)
    }

    /// Check message 2's MIC and take its nonce.
    fn message_2(&mut self, m2: &[u8]) -> bool {
        let snonce: [u8; 32] = m2[17..49].try_into().unwrap();
        self.ptk = derive(&self.pmk, AP, STA, &self.anonce, &snonce);
        self.check(m2)
    }

    fn check(&self, packet: &[u8]) -> bool {
        let mut copy = packet.to_vec();
        copy[81..97].fill(0);
        hmac_sha1(&self.ptk[..16], &copy)[..16] == packet[81..97]
    }

    fn encrypted(&mut self, info: u16, rsn: &[u8], gtk: u8) -> Vec<u8> {
        self.replay += 1;
        let mut data = rsn.to_vec();
        data.extend_from_slice(&[0xDD, 22, 0x00, 0x0F, 0xAC, 1, 1, 0]);
        data.extend_from_slice(&[gtk; 16]);
        data.push(0xDD);
        while !data.len().is_multiple_of(8) {
            data.push(0);
        }
        let kck = self.ptk[..16].try_into().unwrap();
        let kek = self.ptk[16..32].try_into().unwrap();
        key_packet(info, self.replay, &self.anonce, [0; 8], &wrap(&kek, &data), Some(&kck))
    }

    fn message_3(&mut self, rsn: &[u8]) -> Vec<u8> {
        self.encrypted(PAIRWISE | INSTALL | ACK | MIC | SECURE | ENCRYPTED, rsn, 9)
    }
}

fn eapol_of(actions: &[Action]) -> &[u8] {
    match &actions[0] {
        Action::SendEapol(p) => p,
        other => panic!("expected an EAPOL reply, got {other:?}"),
    }
}

/// Up to the point where the access point starts the handshake.
fn associated() -> Station {
    let bss = frame::parse_beacon(&beacon(b"home", &STATION_RSN), 1).unwrap();
    assert_eq!((bss.security, bss.channel, &bss.ssid[..]), (Security::Wpa2Personal, 6, &b"home"[..]));
    let mut s = Station::new(STA, bss, crypto::psk("correct horse", b"home").unwrap());
    assert!(matches!(&s.start(0)[..], [Action::Send(f)] if f[0] == frame::AUTH));
    let a = s.frame(&management(frame::AUTH, &[0, 0, 2, 0, 0, 0]), 10);
    assert!(matches!(&a[..], [Action::Send(f)] if f[0] == frame::ASSOC_REQUEST));
    assert_eq!(s.frame(&management(frame::ASSOC_RESPONSE, &[0x11, 4, 0, 0, 1, 0xC0]), 20), [Action::Associated { aid: 1 }]);
    s
}

#[test]
fn join_and_rekey() {
    let mut s = associated();
    let mut ap = Ap::new("correct horse");
    let m2 = s.eapol(&ap.message_1(), [3; 32]);
    assert!(ap.message_2(eapol_of(&m2)));
    let m3 = ap.message_3(&STATION_RSN);
    let done = s.eapol(&m3, [4; 32]);
    assert!(ap.check(eapol_of(&done)));
    assert_eq!(done[1], Action::SetPairwiseKey(ap.ptk[32..].try_into().unwrap()));
    assert!(matches!(&done[2], Action::SetGroupKey(g) if g.key == [9; 16] && g.index == 1));
    assert_eq!(done[3], Action::Connected);

    // A replayed message 3 is dropped; a retransmitted one (newer counter) is answered but
    // installs nothing again.
    assert_eq!(s.eapol(&m3, [5; 32]), []);
    let again = s.eapol(&ap.message_3(&STATION_RSN), [5; 32]);
    assert_eq!(again.len(), 1);
    assert!(ap.check(eapol_of(&again)));

    let group = ap.encrypted(ACK | MIC | SECURE | ENCRYPTED, &[], 10);
    let a = s.eapol(&group, [6; 32]);
    assert!(ap.check(eapol_of(&a)));
    assert!(matches!(&a[1], Action::SetGroupKey(g) if g.key == [10; 16]));
    assert!(s.connected());

    // Rekeying the pairwise key: a whole new handshake.
    ap.anonce = [8; 32];
    let m2 = s.eapol(&ap.message_1(), [11; 32]);
    assert!(ap.message_2(eapol_of(&m2)));
    let done = s.eapol(&ap.message_3(&STATION_RSN), [12; 32]);
    assert_eq!(done[1], Action::SetPairwiseKey(ap.ptk[32..].try_into().unwrap()));
}

#[test]
fn wrong_passphrase_times_out() {
    let mut s = associated();
    let mut ap = Ap::new("battery staple");
    let m2 = s.eapol(&ap.message_1(), [3; 32]);
    assert!(!ap.message_2(eapol_of(&m2)));
    assert_eq!(s.eapol(&ap.message_3(&STATION_RSN), [4; 32]), []);
    assert_eq!(s.tick(100_000), [Action::Failed(Failure::Handshake)]);
}

#[test]
fn downgrade_is_refused() {
    let mut s = associated();
    let mut ap = Ap::new("correct horse");
    let m2 = s.eapol(&ap.message_1(), [3; 32]);
    assert!(ap.message_2(eapol_of(&m2)));
    let mut other = STATION_RSN;
    other[20] = 1;
    let a = s.eapol(&ap.message_3(&other), [4; 32]);
    assert!(matches!(&a[..], [Action::Send(_), Action::Failed(Failure::Downgrade)]));
}

#[test]
fn retries_then_gives_up() {
    let bss = frame::parse_beacon(&beacon(b"home", &STATION_RSN), 6).unwrap();
    let mut s = Station::new(STA, bss, [0; 32]);
    s.start(0);
    let mut sent = 1;
    let mut now = 0;
    loop {
        now += 500;
        match &s.tick(now)[..] {
            [Action::Send(_)] => sent += 1,
            [Action::Failed(Failure::NoAnswer)] => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(sent, 5);
}

#[test]
fn security_of_networks() {
    let of = |rsn: &[u8]| frame::parse_beacon(&beacon(b"x", rsn), 1).unwrap().security;
    assert_eq!(of(&STATION_RSN), Security::Wpa2Personal);
    assert_eq!(of(&[]), Security::Unsupported, "privacy bit without RSN is WEP or WPA1");
    let mut tkip_group = STATION_RSN;
    tkip_group[7] = 2;
    assert_eq!(of(&tkip_group), Security::Unsupported);
    let mut sae_only = STATION_RSN;
    sae_only[19] = 8;
    assert_eq!(of(&sae_only), Security::Unsupported);
    let mut management_required = STATION_RSN;
    management_required[20] = 0xC0;
    assert_eq!(of(&management_required), Security::Unsupported);
}

#[test]
fn data_frames() {
    let ethernet = [&AP[..], &STA, &[0x08, 0x00], b"payload"].concat();
    let up = frame::from_ethernet(&ethernet, AP, true).unwrap();
    assert_eq!(up[..4], [0x08, 0x41, 0, 0]);
    assert_eq!((&up[4..10], &up[10..16], &up[16..22]), (&AP[..], &STA[..], &AP[..]));
    // What comes down: from the distribution system, with the CCMP header still in place.
    let mut down = [&[0x88, 0x42, 0, 0][..], &STA, &AP, &AP, &[0, 0], &[0, 0], &[0xEE; 8]].concat();
    down.extend_from_slice(&[0xAA, 0xAA, 3, 0, 0, 0, 0x08, 0x00]);
    down.extend_from_slice(b"payload");
    assert_eq!(frame::to_ethernet(&down, 8).unwrap(), [&STA[..], &AP, &[0x08, 0x00], b"payload"].concat());
}

/// Truncated and random input must be rejected, never panic.
#[test]
fn garbage() {
    let full = beacon(b"home", &STATION_RSN);
    let mut s = associated();
    let mut x = 1u32;
    for round in 0..4000 {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let mut f = full[..round % full.len()].to_vec();
        if let Some(b) = f.get_mut((x >> 8) as usize % full.len()) {
            *b ^= x as u8;
        }
        let _ = frame::parse_beacon(&f, 1);
        let _ = frame::parse_management(&f, STA, AP);
        let _ = frame::to_ethernet(&f, 8);
        let _ = s.eapol(&f, [1; 32]);
    }
    let mut ap = Ap::new("correct horse");
    let m2 = s.eapol(&ap.message_1(), [3; 32]);
    assert!(ap.message_2(eapol_of(&m2)));
    let m3 = ap.message_3(&STATION_RSN);
    for n in 0..m3.len() {
        assert_eq!(s.eapol(&m3[..n], [1; 32]), []);
    }
}
