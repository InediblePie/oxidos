//! The supplicant of the 4-way and group key handshakes (IEEE 802.11 §12.7.6) for PSK with
//! CCMP (key descriptor version 2). Input and output are EAPOL payloads (ethertype 0x888E).
//!
//! What keeps it safe: nothing from a message is used before its MIC is verified (message 1 has
//! none, and only proposes a nonce); the replay counter must increase; a repeated message 3 or
//! group message is answered without installing the key again (the KRACK attacks reset packet
//! numbers that way).

use crate::{Mac, crypto};
use alloc::{vec, vec::Vec};

const KEY_TYPE: u8 = 3;
/// Offsets in the packet, header included.
const INFO: usize = 5;
const REPLAY: usize = 9;
const NONCE: usize = 17;
const RSC: usize = 65;
const MIC: usize = 81;
const DATA_LEN: usize = 97;
const DATA: usize = 99;

const VERSION_AES: u16 = 2;
const PAIRWISE: u16 = 1 << 3;
const INSTALL: u16 = 1 << 6;
const ACK: u16 = 1 << 7;
const HAS_MIC: u16 = 1 << 8;
const SECURE: u16 = 1 << 9;
const ERROR: u16 = 1 << 10;
const REQUEST: u16 = 1 << 11;
const ENCRYPTED: u16 = 1 << 12;

const KDE_GTK: [u8; 4] = [0x00, 0x0F, 0xAC, 1];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GroupKey {
    pub index: u8,
    pub key: [u8; 16],
    /// Packet number the access point is at.
    pub rsc: [u8; 8],
}

/// What a message led to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Send this, before installing any key.
    pub reply: Option<Vec<u8>>,
    /// Install the temporal key for traffic with the access point.
    pub pairwise: Option<[u8; 16]>,
    pub group: Option<GroupKey>,
    /// The 4-way handshake is complete.
    pub done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a key message we understand; drop it.
    Ignored,
    /// Wrong MIC: the passphrase is wrong, or the frame is forged.
    BadMic,
    /// The handshake's RSN element differs from the beacon's: a downgrade attempt.
    Downgrade,
}

#[derive(Clone, Copy)]
struct Ptk {
    kck: [u8; 16],
    kek: [u8; 16],
    tk: [u8; 16],
}

pub struct Supplicant {
    pmk: [u8; 32],
    own: Mac,
    ap: Mac,
    ap_rsn: Vec<u8>,
    own_rsn: Vec<u8>,
    /// The counter of the last message whose MIC was right.
    replay: Option<u64>,
    /// Nonces and keys of the handshake in progress.
    pending: Option<([u8; 32], [u8; 32], Ptk)>,
    /// The keys in use.
    installed: Option<([u8; 32], Ptk)>,
    group: Option<GroupKey>,
}

pub(crate) fn derive(pmk: &[u8; 32], a: Mac, b: Mac, anonce: &[u8; 32], snonce: &[u8; 32]) -> [u8; 48] {
    let mut data = Vec::with_capacity(76);
    data.extend_from_slice(&a.min(b));
    data.extend_from_slice(&a.max(b));
    data.extend_from_slice(anonce.min(snonce));
    data.extend_from_slice(anonce.max(snonce));
    let mut out = [0; 48];
    crypto::prf(pmk, "Pairwise key expansion", &data, &mut out);
    out
}

/// An EAPOL-Key packet, with the MIC filled in if `kck` is given.
pub(crate) fn key_packet(info: u16, replay: u64, nonce: &[u8; 32], rsc: [u8; 8], data: &[u8], kck: Option<&[u8; 16]>) -> Vec<u8> {
    let mut p = vec![0u8; DATA + data.len()];
    p[0] = 2;
    p[1] = KEY_TYPE;
    p[2..4].copy_from_slice(&((DATA - 4 + data.len()) as u16).to_be_bytes());
    p[4] = 2; // RSN key descriptor
    p[INFO..INFO + 2].copy_from_slice(&(info | VERSION_AES).to_be_bytes());
    p[REPLAY..REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
    p[NONCE..NONCE + 32].copy_from_slice(nonce);
    p[RSC..RSC + 8].copy_from_slice(&rsc);
    p[DATA_LEN..DATA].copy_from_slice(&(data.len() as u16).to_be_bytes());
    p[DATA..].copy_from_slice(data);
    if let Some(kck) = kck {
        let mic = crypto::hmac_sha1(kck, &p);
        p[MIC..MIC + 16].copy_from_slice(&mic[..16]);
    }
    p
}

struct Key<'a> {
    packet: &'a [u8],
    info: u16,
    replay: u64,
    nonce: [u8; 32],
    rsc: [u8; 8],
    data: &'a [u8],
}

fn parse(p: &[u8]) -> Option<Key<'_>> {
    if *p.get(1)? != KEY_TYPE {
        return None;
    }
    // Ethernet pads short frames: the header's length says where the packet ends.
    let p = p.get(..4 + u16::from_be_bytes([*p.get(2)?, *p.get(3)?]) as usize)?;
    if p.len() < DATA || p[4] != 2 {
        return None;
    }
    let len = u16::from_be_bytes([p[DATA_LEN], p[DATA_LEN + 1]]) as usize;
    Some(Key {
        packet: p,
        info: u16::from_be_bytes([p[INFO], p[INFO + 1]]),
        replay: u64::from_be_bytes(p[REPLAY..REPLAY + 8].try_into().ok()?),
        nonce: p[NONCE..NONCE + 32].try_into().ok()?,
        rsc: p[RSC..RSC + 8].try_into().ok()?,
        data: p.get(DATA..DATA + len)?,
    })
}

fn mic_ok(key: &Key, kck: &[u8; 16]) -> bool {
    let mut copy = key.packet.to_vec();
    copy[MIC..MIC + 16].fill(0);
    crypto::equal(&crypto::hmac_sha1(kck, &copy)[..16], &key.packet[MIC..MIC + 16])
}

/// The group key and RSN element in decrypted key data. Padding is `dd 00 ...`.
fn key_data(data: &[u8], rsc: [u8; 8]) -> (Option<GroupKey>, Option<&[u8]>) {
    let (mut group, mut rsn) = (None, None);
    let mut rest = data;
    while let [id, len, ..] = *rest {
        let Some(element) = rest.get(..2 + len as usize) else { break };
        rest = &rest[element.len()..];
        match id {
            48 => rsn = rsn.or(Some(element)),
            0xDD if element.len() >= 2 + 4 + 2 + 16 && element[2..6] == KDE_GTK => {
                if let Ok(key) = <[u8; 16]>::try_from(&element[8..]) {
                    group = Some(GroupKey { index: element[6] & 3, key, rsc });
                }
            }
            _ => {}
        }
    }
    (group, rsn)
}

impl Supplicant {
    /// `ap_rsn` is the RSN element from the beacon, `own_rsn` the one sent when associating.
    pub fn new(pmk: [u8; 32], own: Mac, ap: Mac, ap_rsn: &[u8], own_rsn: &[u8]) -> Supplicant {
        Supplicant { pmk, own, ap, ap_rsn: ap_rsn.to_vec(), own_rsn: own_rsn.to_vec(), replay: None, pending: None, installed: None, group: None }
    }

    /// Handle one EAPOL packet. `nonce` must be 32 fresh random bytes on every call.
    pub fn receive(&mut self, packet: &[u8], nonce: [u8; 32]) -> Result<Output, Error> {
        let key = parse(packet).ok_or(Error::Ignored)?;
        let info = key.info;
        if info & 7 != VERSION_AES || info & ACK == 0 || info & (ERROR | REQUEST) != 0 {
            return Err(Error::Ignored);
        }
        if self.replay.is_some_and(|r| key.replay <= r) {
            return Err(Error::Ignored);
        }
        match (info & PAIRWISE != 0, info & HAS_MIC != 0) {
            (true, false) => Ok(self.message_1(&key, nonce)),
            (true, true) if info & (INSTALL | SECURE | ENCRYPTED) == INSTALL | SECURE | ENCRYPTED => self.message_3(&key),
            (false, true) if info & (SECURE | ENCRYPTED) == SECURE | ENCRYPTED => self.group_message(&key),
            _ => Err(Error::Ignored),
        }
    }

    fn message_1(&mut self, key: &Key, nonce: [u8; 32]) -> Output {
        // A retransmission keeps our nonce, so a late message 3 for either copy still fits.
        let snonce = match self.pending {
            Some((anonce, snonce, _)) if anonce == key.nonce => snonce,
            _ => nonce,
        };
        let bytes = derive(&self.pmk, self.own, self.ap, &key.nonce, &snonce);
        let mut ptk = Ptk { kck: [0; 16], kek: [0; 16], tk: [0; 16] };
        ptk.kck.copy_from_slice(&bytes[..16]);
        ptk.kek.copy_from_slice(&bytes[16..32]);
        ptk.tk.copy_from_slice(&bytes[32..]);
        self.pending = Some((key.nonce, snonce, ptk));
        let reply = key_packet(PAIRWISE | HAS_MIC, key.replay, &snonce, [0; 8], &self.own_rsn, Some(&ptk.kck));
        Output { reply: Some(reply), ..Output::default() }
    }

    fn message_3(&mut self, key: &Key) -> Result<Output, Error> {
        // Either the handshake in progress, or a repeat of the one already completed.
        let fresh = self.pending.filter(|(anonce, ..)| *anonce == key.nonce).map(|(_, _, ptk)| ptk);
        let repeat = self.installed.filter(|(anonce, _)| *anonce == key.nonce).map(|(_, ptk)| ptk);
        let ptk = fresh.or(repeat).ok_or(Error::Ignored)?;
        if !mic_ok(key, &ptk.kck) {
            return Err(Error::BadMic);
        }
        let data = crypto::key_unwrap(&ptk.kek, key.data).ok_or(Error::Ignored)?;
        let (group, rsn) = key_data(&data, key.rsc);
        if rsn != Some(&self.ap_rsn[..]) {
            return Err(Error::Downgrade);
        }
        let group = group.ok_or(Error::Ignored)?;
        self.replay = Some(key.replay);
        let reply = key_packet(PAIRWISE | HAS_MIC | SECURE, key.replay, &[0; 32], [0; 8], &[], Some(&ptk.kck));
        let mut out = Output { reply: Some(reply), ..Output::default() };
        if fresh.is_some() {
            self.installed = Some((key.nonce, ptk));
            self.pending = None;
            out.pairwise = Some(ptk.tk);
            out.done = true;
        }
        out.group = self.take_group(group);
        Ok(out)
    }

    fn group_message(&mut self, key: &Key) -> Result<Output, Error> {
        let (_, ptk) = self.installed.ok_or(Error::Ignored)?;
        if !mic_ok(key, &ptk.kck) {
            return Err(Error::BadMic);
        }
        let data = crypto::key_unwrap(&ptk.kek, key.data).ok_or(Error::Ignored)?;
        let group = key_data(&data, key.rsc).0.ok_or(Error::Ignored)?;
        self.replay = Some(key.replay);
        let reply = key_packet(HAS_MIC | SECURE, key.replay, &[0; 32], [0; 8], &[], Some(&ptk.kck));
        Ok(Output { reply: Some(reply), group: self.take_group(group), ..Output::default() })
    }

    /// The key, if it is not the one already installed.
    fn take_group(&mut self, group: GroupKey) -> Option<GroupKey> {
        let same = self.group.is_some_and(|g| g.index == group.index && g.key == group.key);
        (!same).then(|| {
            self.group = Some(group);
            group
        })
    }
}
