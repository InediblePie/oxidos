//! What goes over `/dev/wlan` between the kernel, which drives the card, and the daemon, which
//! joins networks (ADR 0023). One write is one request and one read one event. A request starts
//! with a byte below 0x20, so that the text commands typed by hand stay apart from these.

use crate::Mac;
use crate::frame::{Bss, Security};
use alloc::{vec, vec::Vec};

/// The longest message either way.
pub const MAX: usize = 2400;

#[derive(Debug, PartialEq, Eq)]
pub enum Request<'a> {
    /// Listen for networks; they arrive as events. Blocks until done.
    Scan,
    /// Tune to an access point of the last scan and get ready to talk to it.
    Join { bssid: Mac },
    /// Transmit a management frame (header included).
    Send(&'a [u8]),
    /// Transmit an EAPOL payload to the access point.
    SendEapol(&'a [u8]),
    Associated { aid: u16 },
    PairwiseKey([u8; 16]),
    /// `packet_number` is where the access point's counter for this key stands.
    GroupKey { index: u8, packet_number: u64, key: [u8; 16] },
    /// The handshake is done: data may flow.
    Connected,
    /// Forget the connection and switch the radio off.
    Leave,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    Network { bss: Bss, signal: i8 },
    /// The end of a scan's results, with the card's own address.
    ScanDone { own: Mac },
    /// A management frame from the joined access point.
    Frame(&'a [u8]),
    Eapol(&'a [u8]),
    /// The card no longer hears the access point, or stopped working.
    Lost,
}

/// Whether a write is a [`Request`] and not text typed by hand. Some request codes are white
/// space to a text parser (9 is a tab), so this and nothing else must decide.
pub fn is_request(data: &[u8]) -> bool {
    data.first().is_some_and(|&b| b < b' ')
}

impl<'a> Request<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let with = |code: u8, body: &[u8]| [&[code], body].concat();
        match *self {
            Request::Scan => vec![1],
            Request::Join { bssid } => with(2, &bssid),
            Request::Send(frame) => with(3, frame),
            Request::SendEapol(packet) => with(4, packet),
            Request::Associated { aid } => with(5, &aid.to_le_bytes()),
            Request::PairwiseKey(key) => with(6, &key),
            Request::GroupKey { index, packet_number, key } => with(7, &[&[index][..], &packet_number.to_le_bytes(), &key].concat()),
            Request::Connected => vec![8],
            Request::Leave => vec![9],
        }
    }

    pub fn decode(message: &'a [u8]) -> Option<Request<'a>> {
        let (&code, body) = message.split_first()?;
        Some(match code {
            1 if body.is_empty() => Request::Scan,
            2 => Request::Join { bssid: body.try_into().ok()? },
            3 => Request::Send(body),
            4 => Request::SendEapol(body),
            5 => Request::Associated { aid: u16::from_le_bytes(body.try_into().ok()?) },
            6 => Request::PairwiseKey(body.try_into().ok()?),
            7 if body.len() == 25 => Request::GroupKey {
                index: body[0],
                packet_number: u64::from_le_bytes(body[1..9].try_into().ok()?),
                key: body[9..].try_into().ok()?,
            },
            8 if body.is_empty() => Request::Connected,
            9 if body.is_empty() => Request::Leave,
            _ => return None,
        })
    }
}

fn security_code(s: Security) -> u8 {
    match s {
        Security::Open => 0,
        Security::Wpa2Personal => 1,
        Security::Unsupported => 2,
    }
}

impl<'a> Event<'a> {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Event::Network { bss, signal } => {
                let mut b = vec![1];
                b.extend_from_slice(&bss.bssid);
                b.extend_from_slice(&[bss.channel, *signal as u8, security_code(bss.security)]);
                b.extend_from_slice(&bss.beacon_interval.to_le_bytes());
                b.push(bss.ssid.len() as u8);
                b.extend_from_slice(&bss.ssid);
                b.extend_from_slice(&bss.rsn);
                b
            }
            Event::ScanDone { own } => [&[2][..], own].concat(),
            Event::Frame(f) => [&[3][..], f].concat(),
            Event::Eapol(p) => [&[4][..], p].concat(),
            Event::Lost => vec![5],
        }
    }

    pub fn decode(message: &'a [u8]) -> Option<Event<'a>> {
        let (&code, body) = message.split_first()?;
        Some(match code {
            1 => {
                let bssid: Mac = body.get(..6)?.try_into().ok()?;
                let [channel, signal, security, low, high, len] = body.get(6..12)?.try_into().ok()?;
                let ssid = body.get(12..12 + usize::from(len))?.to_vec();
                let security = match security {
                    0 => Security::Open,
                    1 => Security::Wpa2Personal,
                    _ => Security::Unsupported,
                };
                let rsn = body[12 + usize::from(len)..].to_vec();
                Event::Network {
                    bss: Bss { bssid, ssid, channel, beacon_interval: u16::from_le_bytes([low, high]), security, rsn },
                    signal: signal as i8,
                }
            }
            2 => Event::ScanDone { own: body.try_into().ok()? },
            3 => Event::Frame(body),
            4 => Event::Eapol(body),
            5 if body.is_empty() => Event::Lost,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        for r in [
            Request::Scan,
            Request::Join { bssid: [1, 2, 3, 4, 5, 6] },
            Request::Send(&[0xB0, 0]),
            Request::SendEapol(&[2, 3]),
            Request::Associated { aid: 0x123 },
            Request::PairwiseKey([7; 16]),
            Request::GroupKey { index: 2, packet_number: 0x0102_0304_0506, key: [9; 16] },
            Request::Connected,
            Request::Leave,
        ] {
            let bytes = r.encode();
            assert!(is_request(&bytes), "{r:?}");
            assert_eq!(Request::decode(&bytes), Some(r));
        }
        for text in [&b"scan"[..], b"start\n", b""] {
            assert!(!is_request(text), "{text:?}");
        }
        for bad in [&b""[..], b"scan", &[2, 1], &[5, 1], &[7, 1, 2], &[1, 0]] {
            assert_eq!(Request::decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn events() {
        let bss = Bss { bssid: [6; 6], ssid: b"home".to_vec(), channel: 36, beacon_interval: 100, security: Security::Wpa2Personal, rsn: vec![48, 2, 1, 0] };
        let network = Event::Network { bss, signal: -61 };
        for e in [network, Event::ScanDone { own: [2; 6] }, Event::Frame(&[0xB0, 1]), Event::Eapol(&[2]), Event::Lost] {
            assert_eq!(Event::decode(&e.encode()), Some(e));
        }
        // Cut short anywhere: nothing, or a shorter whole event; never a panic.
        let bytes = Event::Network { bss: Bss { bssid: [1; 6], ssid: vec![b'x'; 32], channel: 1, beacon_interval: 1, security: Security::Open, rsn: vec![] }, signal: 0 }.encode();
        for n in 0..bytes.len() {
            let _ = Event::decode(&bytes[..n]);
        }
    }
}
