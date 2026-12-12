//! The 802.11 frames a station sends and reads (without the FCS): beacons and probe responses,
//! authentication, association, deauthentication, and data frames to and from Ethernet.
//! Everything here comes off the air, so parsing checks every length and returns `None`.

use crate::{BROADCAST, Mac};
use alloc::{vec, vec::Vec};

/// Frame control, first byte: subtype and type.
pub const ASSOC_REQUEST: u8 = 0x00;
pub const ASSOC_RESPONSE: u8 = 0x10;
pub const PROBE_REQUEST: u8 = 0x40;
pub const PROBE_RESPONSE: u8 = 0x50;
pub const BEACON: u8 = 0x80;
pub const DISASSOC: u8 = 0xA0;
pub const AUTH: u8 = 0xB0;
pub const DEAUTH: u8 = 0xC0;

const DATA: u8 = 0x08;
const QOS_DATA: u8 = 0x88;
/// Frame control, second byte.
const TO_DS: u8 = 0x01;
const FROM_DS: u8 = 0x02;
const MORE_FRAGMENTS: u8 = 0x04;
pub const PROTECTED: u8 = 0x40;

const HEADER: usize = 24;
const LLC_SNAP: [u8; 6] = [0xAA, 0xAA, 0x03, 0, 0, 0];
pub const ETHERTYPE_EAPOL: u16 = 0x888E;

const IE_SSID: u8 = 0;
const IE_RATES: u8 = 1;
const IE_DS_PARAMETER: u8 = 3;
const IE_HT_OPERATION: u8 = 61;
const IE_RSN: u8 = 48;
const IE_EXTENDED_RATES: u8 = 50;

const SUITE_CCMP: [u8; 4] = [0x00, 0x0F, 0xAC, 4];
const SUITE_PSK: [u8; 4] = [0x00, 0x0F, 0xAC, 2];

/// ESS, privacy, short preamble, short slot time.
const CAPABILITIES: u16 = 0x0431;
const CAP_PRIVACY: u16 = 0x0010;

/// The RSN element a station of this crate associates with: CCMP, CCMP, PSK.
pub const STATION_RSN: [u8; 22] = [
    IE_RSN, 20, 1, 0, // version 1
    0x00, 0x0F, 0xAC, 4, // group cipher
    1, 0, 0x00, 0x0F, 0xAC, 4, // pairwise ciphers
    1, 0, 0x00, 0x0F, 0xAC, 2, // key management
    0, 0, // capabilities
];

/// How a network protects itself, as far as joining it is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    Wpa2Personal,
    /// WEP, WPA1, TKIP group cipher, enterprise, WPA3 only or required management protection.
    Unsupported,
}

/// One network heard in a beacon or probe response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bss {
    pub bssid: Mac,
    /// Empty for a hidden network.
    pub ssid: Vec<u8>,
    pub channel: u8,
    /// In units of 1024 µs.
    pub beacon_interval: u16,
    pub security: Security,
    /// The whole RSN element, to compare with the one in the handshake.
    pub rsn: Vec<u8>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn mac_at(b: &[u8], at: usize) -> Option<Mac> {
    b.get(at..at + 6)?.try_into().ok()
}

/// Walk information elements; a truncated one ends the list.
pub fn elements(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let (&id, &len) = (b.first()?, b.get(1)?);
        let body = b.get(2..2 + len as usize)?;
        b = &b[2 + len as usize..];
        Some((id, body))
    })
}

fn rsn_security(body: &[u8]) -> Option<Security> {
    let suites = |at: usize| -> Option<(Vec<[u8; 4]>, usize)> {
        let n = u16_at(body, at)? as usize;
        let list = body.get(at + 2..at + 2 + n.checked_mul(4)?)?;
        Some((list.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(), at + 2 + n * 4))
    };
    if u16_at(body, 0)? != 1 {
        return None;
    }
    let group = body.get(2..6)?;
    let (pairwise, at) = suites(6)?;
    let (akm, at) = suites(at)?;
    let management_required = u16_at(body, at).is_some_and(|c| c & 0x40 != 0);
    let ok = group == SUITE_CCMP && pairwise.contains(&SUITE_CCMP) && akm.contains(&SUITE_PSK) && !management_required;
    Some(if ok { Security::Wpa2Personal } else { Security::Unsupported })
}

/// Read a beacon or probe response. `channel` is what the radio was tuned to, used if the frame
/// does not say.
pub fn parse_beacon(frame: &[u8], channel: u8) -> Option<Bss> {
    if !matches!(*frame.first()?, BEACON | PROBE_RESPONSE) {
        return None;
    }
    let bssid = mac_at(frame, 16)?;
    let beacon_interval = u16_at(frame, HEADER + 8)?;
    let capabilities = u16_at(frame, HEADER + 10)?;
    let mut bss = Bss {
        bssid,
        ssid: Vec::new(),
        channel,
        beacon_interval,
        security: if capabilities & CAP_PRIVACY == 0 { Security::Open } else { Security::Unsupported },
        rsn: Vec::new(),
    };
    for (id, body) in elements(frame.get(HEADER + 12..)?) {
        match id {
            IE_SSID if body.len() <= 32 && body.iter().any(|&b| b != 0) => bss.ssid = body.to_vec(),
            IE_DS_PARAMETER | IE_HT_OPERATION => {
                if let Some(&c) = body.first() {
                    bss.channel = c;
                }
            }
            IE_RSN => {
                bss.security = rsn_security(body).unwrap_or(Security::Unsupported);
                bss.rsn = [&[IE_RSN, body.len() as u8], body].concat();
            }
            _ => {}
        }
    }
    Some(bss)
}

fn management(kind: u8, to: Mac, from: Mac, bssid: Mac, body: &[u8]) -> Vec<u8> {
    // Duration and sequence number are filled in by the card.
    let mut f = vec![kind, 0, 0, 0];
    f.extend_from_slice(&to);
    f.extend_from_slice(&from);
    f.extend_from_slice(&bssid);
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(body);
    f
}

fn element(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    out.push(body.len() as u8);
    out.extend_from_slice(body);
}

/// Legacy rates in units of 500 kbit/s. 802.11b rates exist only on 2.4 GHz.
fn rates(out: &mut Vec<u8>, channel: u8) {
    if channel <= 14 {
        element(out, IE_RATES, &[0x82, 0x84, 0x8B, 0x96, 12, 18, 24, 36]);
        element(out, IE_EXTENDED_RATES, &[48, 72, 96, 108]);
    } else {
        element(out, IE_RATES, &[0x8C, 18, 0x98, 36, 0xB0, 72, 96, 108]);
    }
}

/// An empty `ssid` asks every network to answer.
pub fn probe_request(own: Mac, ssid: &[u8], channel: u8) -> Vec<u8> {
    let mut body = Vec::new();
    element(&mut body, IE_SSID, ssid);
    rates(&mut body, channel);
    management(PROBE_REQUEST, BROADCAST, own, BROADCAST, &body)
}

/// Open System authentication, the step WPA2 goes through before associating.
pub fn auth_request(own: Mac, bssid: Mac) -> Vec<u8> {
    management(AUTH, bssid, own, bssid, &[0, 0, 1, 0, 0, 0])
}

pub fn assoc_request(own: Mac, bss: &Bss) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&CAPABILITIES.to_le_bytes());
    body.extend_from_slice(&10u16.to_le_bytes()); // listen interval
    element(&mut body, IE_SSID, &bss.ssid);
    rates(&mut body, bss.channel);
    body.extend_from_slice(&STATION_RSN);
    management(ASSOC_REQUEST, bss.bssid, own, bss.bssid, &body)
}

pub fn deauth(own: Mac, bssid: Mac, reason: u16) -> Vec<u8> {
    management(DEAUTH, bssid, own, bssid, &reason.to_le_bytes())
}

/// What a management frame addressed to us says.
#[derive(Debug, PartialEq, Eq)]
pub enum Management {
    Auth { status: u16 },
    Assoc { status: u16, aid: u16 },
    Deauth { reason: u16 },
}

/// Read an answer from `bssid` to `own`; anything else is `None`.
pub fn parse_management(frame: &[u8], own: Mac, bssid: Mac) -> Option<Management> {
    let kind = *frame.first()?;
    let to = mac_at(frame, 4)?;
    if (to != own && to != BROADCAST) || mac_at(frame, 10)? != bssid || mac_at(frame, 16)? != bssid {
        return None;
    }
    let body = frame.get(HEADER..)?;
    match kind {
        AUTH if to == own && u16_at(body, 0)? == 0 && u16_at(body, 2)? == 2 => Some(Management::Auth { status: u16_at(body, 4)? }),
        ASSOC_RESPONSE if to == own => Some(Management::Assoc { status: u16_at(body, 2)?, aid: u16_at(body, 4)? & 0x3FFF }),
        DEAUTH | DISASSOC => Some(Management::Deauth { reason: u16_at(body, 0)? }),
        _ => None,
    }
}

/// An Ethernet frame as a data frame to the access point. `protected` sets the bit; the CCMP
/// header and the encryption are the card's.
pub fn from_ethernet(ethernet: &[u8], bssid: Mac, protected: bool) -> Option<Vec<u8>> {
    let (to, from) = (mac_at(ethernet, 0)?, mac_at(ethernet, 6)?);
    let kind_and_payload = ethernet.get(12..)?;
    if kind_and_payload.len() < 2 {
        return None;
    }
    let flags = TO_DS | if protected { PROTECTED } else { 0 };
    let mut f = vec![DATA, flags, 0, 0];
    f.extend_from_slice(&bssid);
    f.extend_from_slice(&from);
    f.extend_from_slice(&to);
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(&LLC_SNAP);
    f.extend_from_slice(kind_and_payload);
    Some(f)
}

/// A data frame from the access point as an Ethernet frame. `iv_len` is what the card left of
/// the CCMP header after decrypting (0 or 8). Fragments and aggregates are not accepted.
pub fn to_ethernet(frame: &[u8], iv_len: usize) -> Option<Vec<u8>> {
    let (kind, flags) = (*frame.first()?, *frame.get(1)?);
    if !matches!(kind, DATA | QOS_DATA) || flags & (TO_DS | FROM_DS) != FROM_DS || flags & MORE_FRAGMENTS != 0 {
        return None;
    }
    if frame.get(22)? & 0x0F != 0 {
        return None; // a later fragment
    }
    let mut at = HEADER;
    if kind == QOS_DATA {
        if frame.get(at)? & 0x80 != 0 {
            return None; // A-MSDU
        }
        at += 2;
    }
    if flags & PROTECTED != 0 {
        at += iv_len;
    }
    let payload = frame.get(at..)?.strip_prefix(&LLC_SNAP)?;
    if payload.len() < 2 {
        return None;
    }
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(&mac_at(frame, 4)?);
    out.extend_from_slice(&mac_at(frame, 16)?);
    out.extend_from_slice(payload);
    Some(out)
}
