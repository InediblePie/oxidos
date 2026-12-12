//! The commands the running firmware takes and the answers it gives, as bytes. Everything on this
//! interface is little-endian and packed; names and layouts are those of OpenBSD's `iwm` driver,
//! for the API level of the `-36` firmware of the 8265.

use alloc::{vec, vec::Vec};

/// A command or notification: group in the high byte, code in the low one.
pub const fn id(group: u8, code: u8) -> u16 {
    (group as u16) << 8 | code as u16
}

pub mod cmd {
    use super::id;
    pub const SCAN_CFG: u16 = id(1, 0x0C);
    pub const SCAN_REQUEST: u16 = id(1, 0x0D);
    pub const PAGING: u16 = id(1, 0x4F);
    pub const DQA_ENABLE: u16 = id(5, 0x00);
    pub const ADD_STA: u16 = 0x18;
    pub const SCD_QUEUE: u16 = 0x1D;
    pub const PHY_CONFIG: u16 = 0x6A;
    pub const PHY_DB: u16 = 0x6C;
    pub const POWER: u16 = 0x77;
    pub const NVM_ACCESS: u16 = 0x88;
    pub const TX_ANTENNAS: u16 = 0x98;
    pub const BT_CONFIG: u16 = 0x9B;
    pub const MCC_UPDATE: u16 = 0xC8;
    pub const SMART_FIFO: u16 = 0xD1;
}

/// What the firmware sends by itself.
pub mod notif {
    pub const ERROR: u16 = 0x02;
    pub const INIT_COMPLETE: u16 = 0x04;
    pub const SCAN_COMPLETE: u16 = 0x0F;
    pub const CALIBRATION: u16 = 0x6B;
    pub const SCAN_ITERATION: u16 = 0xB5;
    pub const RX_PHY: u16 = 0xC0;
    pub const RX_FRAME: u16 = 0xC1;
}

/// The queue the commands go through, and the one of the station the card scans with.
pub const COMMAND_QUEUE: u8 = 0;
pub const AUX_QUEUE: u8 = 1;
/// The station that belongs to no network.
const AUX_STATION: u8 = 1;

/// A little-endian byte string being put together.
struct Bytes(Vec<u8>);

impl Bytes {
    fn new() -> Bytes {
        Bytes(Vec::new())
    }
    fn u8(mut self, v: u8) -> Bytes {
        self.0.push(v);
        self
    }
    fn u16(mut self, v: u16) -> Bytes {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(mut self, v: u32) -> Bytes {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn raw(mut self, v: &[u8]) -> Bytes {
        self.0.extend_from_slice(v);
        self
    }
    fn zeros(mut self, n: usize) -> Bytes {
        self.0.resize(self.0.len() + n, 0);
        self
    }
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A whole command as it goes into the queue: header, then payload. Commands outside group 0
/// have the longer header.
pub fn command(id: u16, index: u8, payload: &[u8]) -> Vec<u8> {
    let [code, group] = id.to_le_bytes();
    let b = Bytes::new().u8(code).u8(group).u8(index).u8(COMMAND_QUEUE);
    let b = if group == 0 { b } else { b.u16(payload.len() as u16).u16(0) };
    b.raw(payload).0
}

// What the "alive" message says.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alive {
    pub ok: bool,
    /// Where the first processor writes why it stopped, in the card's memory.
    pub lmac_errors: u32,
    /// The same for the second.
    pub umac_errors: u32,
    /// The transmit scheduler's state, in the card's memory.
    pub scheduler: u32,
}

pub fn alive(payload: &[u8]) -> Option<Alive> {
    Some(Alive {
        ok: le16(payload, 0)? == crate::ALIVE_OK,
        lmac_errors: le32(payload, 20)?,
        umac_errors: le32(payload, 60)?,
        scheduler: le32(payload, 40)?,
    })
}

// The card's non-volatile memory.

/// The sections of it that matter here.
pub mod section {
    pub const SW: u16 = 1;
    pub const REGULATORY: u16 = 3;
    pub const HW: u16 = 10;
    pub const MAC_OVERRIDE: u16 = 11;
    pub const PHY_SKU: u16 = 12;
}

pub const NVM_PIECE: u16 = 2048;

pub fn nvm_read(section: u16, offset: u16) -> Vec<u8> {
    Bytes::new().u8(0).u8(0).u16(section).u16(offset).u16(NVM_PIECE).0
}

/// The bytes of an answer to `nvm_read`, or `None` if the card has nothing there.
pub fn nvm_piece(payload: &[u8]) -> Option<&[u8]> {
    let (len, status) = (le16(payload, 2)?, le16(payload, 6)?);
    if status != 0 {
        return None;
    }
    payload.get(8..8 + usize::from(len))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub number: u8,
    /// Whether the card may transmit on it without first hearing a network there.
    pub active: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Nvm {
    pub version: u16,
    /// Bit masks.
    pub tx_antennas: u8,
    pub rx_antennas: u8,
    pub band_5ghz: bool,
    /// Whether the firmware decides by location which channels may be used.
    pub location_rules: bool,
    /// Absent: the address is in two registers (`mac_from_registers`).
    pub mac: Option<[u8; 6]>,
    pub channels: Vec<Channel>,
}

const CHANNELS: [u8; 51] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, //
    36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84, 88, 92, 96, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149,
    153, 157, 161, 165, 169, 173, 177, 181,
];
const CHANNELS_2GHZ: usize = 14;

/// Read the sections; `mac_override` may be empty.
pub fn parse_nvm(sw: &[u8], regulatory: &[u8], phy_sku: &[u8], mac_override: &[u8]) -> Option<Nvm> {
    let version = le16(sw, 0)?;
    let radio = le32(phy_sku, 0)?;
    let sku = le32(phy_sku, 4)?;
    let mut nvm = Nvm {
        version,
        tx_antennas: (radio >> 24) as u8 & 0xF,
        rx_antennas: (radio >> 28) as u8,
        band_5ghz: sku & 2 != 0,
        ..Nvm::default()
    };
    let lar_word = if version < 0xE39 { 0x4C7 } else { 0x507 };
    nvm.location_rules = le16(regulatory, lar_word * 2).is_some_and(|w| w & 7 != 0);
    nvm.mac = mac_override.get(2..8).and_then(|m| <[u8; 6]>::try_from(m).ok()).filter(|m| {
        // Not a group address, not empty, and not the value that stands for "none".
        m[0] & 1 == 0 && *m != [0; 6] && *m != [0x02, 0xCC, 0xAA, 0xFF, 0xEE, 0x00]
    });
    for (i, &number) in CHANNELS.iter().enumerate() {
        let Some(flags) = le16(regulatory, i * 2) else { break };
        if flags & 1 != 0 && (i < CHANNELS_2GHZ || nvm.band_5ghz) {
            nvm.channels.push(Channel { number, active: flags & 8 != 0 });
        }
    }
    Some(nvm)
}

pub fn mac_from_registers(first: u32, second: u32) -> [u8; 6] {
    let a = first.to_be_bytes();
    let b = second.to_le_bytes();
    [a[0], a[1], a[2], a[3], b[1], b[0]]
}

// Set-up.

/// The smart FIFO, set for a card that is not associated.
pub fn smart_fifo_off() -> Vec<u8> {
    // State "init off", then the two watermarks.
    let mut b = Bytes::new().u32(3).u32(4096).u32(8192);
    for _ in 0..5 * 2 {
        b = b.u32(1_000_000);
    }
    // Idle and aging timers for the five traffic scenarios.
    for _ in 0..5 {
        b = b.u32(400).u32(160);
    }
    b.0
}

pub fn tx_antennas(mask: u8) -> Vec<u8> {
    Bytes::new().u32(mask.into()).0
}

/// `calibration` is the pair from the firmware file for the image that runs.
pub fn phy_config(phy: u32, calibration: [u32; 2]) -> Vec<u8> {
    Bytes::new().u32(phy).u32(calibration[0]).u32(calibration[1]).0
}

/// Share the air with the Bluetooth half of the card.
pub fn bt_coexistence() -> Vec<u8> {
    Bytes::new().u32(3).u32(1 << 4).0
}

pub fn dqa_enable() -> Vec<u8> {
    Bytes::new().u32(COMMAND_QUEUE.into()).0
}

/// No power saving: the card stays awake.
pub fn power_awake() -> Vec<u8> {
    vec![0; 4]
}

/// Give the scanning station its transmit queue.
pub fn aux_queue() -> Vec<u8> {
    // Token, station, traffic id (the value for "none"), queue, enable, aggregate, FIFO
    // (multicast), window; then the first sequence number.
    Bytes::new().u8(0).u8(AUX_STATION).u8(8).u8(AUX_QUEUE).u8(1).u8(0).u8(5).u8(64).u32(0).0
}

pub fn add_aux_station() -> Vec<u8> {
    Bytes::new()
        .u8(0) // add
        .u8(0)
        .u16(0xFFFF) // no traffic ids
        .u32(4) // the MAC index reserved for this
        .zeros(8) // address
        .u8(AUX_STATION)
        .zeros(1 + 2 + 4 + 4 + 1 + 1 + 2 + 2 + 1)
        .u8(4) // station type: auxiliary activity
        .zeros(2 + 2)
        .u32(1 << AUX_QUEUE)
        .zeros(4)
        .0
}

/// The answer to `add_aux_station` (and to other station commands).
pub fn station_added(payload: &[u8]) -> bool {
    le32(payload, 0).is_some_and(|s| s & 0xFF == 1)
}

/// Where the parts of the firmware that are paged in while it runs are: one block of a page, then
/// blocks of eight pages. `pages` is how many the eight-page blocks hold together.
pub fn paging(pages: u32, blocks: &[u64]) -> Vec<u8> {
    let count = pages.div_ceil(8);
    let in_last = pages - 8 * count.saturating_sub(1);
    let mut b = Bytes::new()
        .u32(1 << 9 | 1 << 8 | in_last) // secured, enabled
        .u32(15) // log2 of a block
        .u32(count);
    for i in 0..33 {
        b = b.u32(blocks.get(i).map_or(0, |&a| (a >> 12) as u32));
    }
    b.0
}

// Calibration results: the init firmware produces them, the runtime firmware is given them.

#[derive(Default)]
pub struct Calibration {
    /// Type, channel group and the bytes as received.
    entries: Vec<(u16, u16, Vec<u8>)>,
}

const PHY_DB_CFG: u16 = 1;
const PHY_DB_NON_CHANNEL: u16 = 2;
const PHY_DB_PAPD: u16 = 4;
const PHY_DB_TX_POWER: u16 = 5;

impl Calibration {
    /// Keep the contents of a `notif::CALIBRATION`.
    pub fn store(&mut self, payload: &[u8]) -> Option<()> {
        let (kind, len) = (le16(payload, 0)?, le16(payload, 2)?);
        let data = payload.get(4..4 + usize::from(len))?;
        let group = match kind {
            PHY_DB_PAPD | PHY_DB_TX_POWER => le16(data, 0)?,
            PHY_DB_CFG | PHY_DB_NON_CHANNEL => 0,
            _ => return None,
        };
        self.entries.retain(|e| (e.0, e.1) != (kind, group));
        self.entries.push((kind, group, data.to_vec()));
        self.entries.sort_by_key(|e| (e.0, e.1));
        Some(())
    }

    /// Whether the two parts that do not depend on the channel arrived.
    pub fn complete(&self) -> bool {
        [PHY_DB_CFG, PHY_DB_NON_CHANNEL].iter().all(|k| self.entries.iter().any(|e| e.0 == *k))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The payloads of the `cmd::PHY_DB` commands, in the order to send them.
    pub fn commands(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        self.entries.iter().filter(|e| !e.2.is_empty()).map(|(kind, _, data)| Bytes::new().u16(*kind).u16(data.len() as u16).raw(data).0)
    }
}

// Which channels the law here allows.

/// Ask for the rules of the country stored in the card ("ZZ").
pub fn country_query() -> Vec<u8> {
    // Country, source "current", key, five reserved words.
    Bytes::new().u16(u16::from_be_bytes(*b"ZZ")).u8(0x10).u8(0).zeros(4 + 5 * 4).0
}

/// The country and the number of channels in the answer.
pub fn country(payload: &[u8]) -> Option<([u8; 2], u32)> {
    Some((le16(payload, 4)?.to_be_bytes(), le32(payload, 12)?))
}

// Scanning.

pub fn scan_config(tx: u8, rx: u8, mac: [u8; 6], channels: &[Channel], capacity: usize) -> Vec<u8> {
    let count = channels.len().min(capacity);
    // Activate, set chains, the auxiliary station, all times, channel flags, rates and address.
    let flags = 1 | 1 << 3 | 1 << 8 | 1 << 9 | 1 << 10 | 1 << 11 | 1 << 13 | 1 << 14 | 1 << 15 | 1 << 17 | (count as u32) << 26;
    // The twelve legacy rates, as supported and as basic.
    let rates = 0x0FFF | 0x0FFF << 16;
    let mut b = Bytes::new()
        .u32(flags)
        .u32(tx.into())
        .u32(rx.into())
        .u32(rates)
        .u32(0)
        .u32(0)
        .u8(10) // active dwell
        .u8(110) // passive
        .u8(44) // fragmented
        .u8(90) // extended
        .raw(&mac)
        .u8(AUX_STATION)
        .u8(0);
    for c in &channels[..count] {
        b = b.u8(c.number);
    }
    b.zeros(capacity - count).0
}

/// One passive pass over `channels`: listen for beacons, transmit nothing. `capacity` is the
/// number of channel entries the firmware expects.
pub fn scan_request(mac: [u8; 6], channels: &[Channel], capacity: usize) -> Vec<u8> {
    let count = channels.len().min(capacity);
    let mut b = Bytes::new()
        .u32(0) // flags
        .u32(0) // scan id
        .u32(2) // priority out of channel: high
        // Pass all frames, report each pass, passive, adaptive dwell.
        .u16(1 << 2 | 1 << 5 | 1 << 3 | 1 << 13)
        .u8(0)
        .u8(0)
        .u8(10) // active dwell
        .u8(110) // passive
        .u8(44) // fragmented
        .u8(2) // networks expected on a channel
        .u8(10) // on a social channel
        .u8(0)
        .u16(300) // most extra time
        .zeros(4 * 4) // time out of channel and suspension, for both bands
        .u32(2) // priority
        .u8(0)
        .u8(count as u8)
        .u16(0);
    for c in &channels[..count] {
        b = b.u32(0).u8(c.number).u8(1).u16(0);
    }
    b = b.zeros((capacity - count) * 8);
    // One pass, now.
    b = b.u16(0).u8(1).u8(0).zeros(4).zeros(4);
    // A probe request is part of the command even though a passive scan sends none: its header
    // and an empty name, and where the parts are.
    let mut probe = [0u8; 512];
    probe[0] = 0x40;
    probe[4..10].fill(0xFF);
    probe[10..16].copy_from_slice(&mac);
    probe[16..22].fill(0xFF);
    b = b.u16(0).u16(26).zeros(3 * 4).raw(&probe);
    // Twenty names to ask for, none used.
    b.zeros(20 * 34).0
}

/// How a scan ended: true for "completed".
pub fn scan_completed(payload: &[u8]) -> bool {
    payload.get(6) == Some(&1)
}

// Reception.

/// What the radio says about the frame that follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Radio {
    pub channel: u8,
    /// In dBm.
    pub signal: Option<i16>,
}

pub fn radio(payload: &[u8]) -> Option<Radio> {
    let energy = le32(payload, 28)?;
    let signal = [energy & 0xFF, energy >> 8 & 0xFF].into_iter().filter(|&e| e != 0).map(|e| -(e as i16)).max();
    Some(Radio { channel: le16(payload, 22)? as u8, signal })
}

/// The 802.11 frame in a received-frame message, if it arrived intact.
pub fn received(payload: &[u8]) -> Option<&[u8]> {
    let len = usize::from(le16(payload, 0)?);
    let frame = payload.get(4..4 + len)?;
    // Checksum right and no overrun.
    (le32(payload, 4 + len)? & 3 == 3).then_some(frame)
}
