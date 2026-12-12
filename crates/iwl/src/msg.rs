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
    pub const ADD_KEY: u16 = 0x17;
    pub const SCD_QUEUE: u16 = 0x1D;
    pub const TRANSMIT: u16 = 0x1C;
    pub const PHY_CONTEXT: u16 = 0x08;
    pub const MAC_CONTEXT: u16 = 0x28;
    pub const TIME_EVENT: u16 = 0x29;
    pub const BINDING: u16 = 0x2B;
    pub const TIME_QUOTA: u16 = 0x2C;
    pub const LINK_QUALITY: u16 = 0x4E;
    pub const MULTICAST_FILTER: u16 = 0xD0;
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
    pub const TIME_EVENT: u16 = 0x2A;
    pub const MISSED_BEACONS: u16 = 0xA2;
    pub const CALIBRATION: u16 = 0x6B;
    pub const SCAN_ITERATION: u16 = 0xB5;
    pub const RX_PHY: u16 = 0xC0;
    pub const RX_FRAME: u16 = 0xC1;
}

/// The queue the commands go through, and the one of the station the card scans with.
pub const COMMAND_QUEUE: u8 = 0;
pub const AUX_QUEUE: u8 = 1;
/// The queue of the frames to the access point.
pub const DATA_QUEUE: u8 = 5;
/// The access point, as a station of the firmware.
const AP_STATION: u8 = 0;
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
    /// The card's clock when the frame arrived, in microseconds.
    pub time: u32,
    /// In dBm.
    pub signal: Option<i16>,
}

pub fn radio(payload: &[u8]) -> Option<Radio> {
    let energy = le32(payload, 28)?;
    let signal = [energy & 0xFF, energy >> 8 & 0xFF].into_iter().filter(|&e| e != 0).map(|e| -(e as i16)).max();
    Some(Radio { channel: le16(payload, 22)? as u8, time: le32(payload, 4)?, signal })
}

/// The 802.11 frame in a received-frame message, if it arrived intact, and the card's verdict
/// on it (`decrypted`).
pub fn received(payload: &[u8]) -> Option<(&[u8], u32)> {
    let len = usize::from(le16(payload, 0)?);
    let frame = payload.get(4..4 + len)?;
    let status = le32(payload, 4 + len)?;
    // Checksum right and no overrun.
    (status & 3 == 3).then_some((frame, status))
}

/// Whether the card decrypted a protected frame with CCMP and found it authentic.
pub fn decrypted(status: u32) -> bool {
    status >> 8 & 7 == 2 && status & (1 << 11) != 0 && status & (1 << 6) != 0
}

// Joining: a channel, an interface of ours on it, and the access point as a station.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Add = 1,
    Modify = 2,
}

/// Tune the one radio context: 20 MHz wide, one chain sending and receiving.
pub fn phy_context(change: Change, channel: u8, tx: u8, rx: u8) -> Vec<u8> {
    let band = u8::from(channel <= 14);
    Bytes::new()
        .u32(0) // the context
        .u32(change as u32)
        .u32(0) // now
        .u32(0)
        .u8(band)
        .u8(channel)
        .u8(0) // 20 MHz
        .u8(0)
        .u32(tx.into())
        .u32(u32::from(rx) << 1 | 1 << 10 | 1 << 12)
        .u32(0)
        .u32(0)
        .0
}

/// What the access point's beacons said.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub own: [u8; 6],
    pub bssid: [u8; 6],
    pub channel: u8,
    /// In units of 1024 µs.
    pub beacon_interval: u16,
    pub short_slot: bool,
}

/// What is known once associated: the id the access point gave, and when it next announces
/// waiting group traffic (from the last beacon heard).
#[derive(Clone, Copy, Debug)]
pub struct Association {
    pub aid: u16,
    pub dtim_count: u8,
    pub dtim_period: u8,
    /// The beacon's own time stamp, and the card's clock when it arrived.
    pub tsf: u64,
    pub card_time: u32,
}

/// Our side of the network. Before association beacons are passed up.
pub fn mac_context(change: Change, link: &Link, association: Option<&Association>) -> Vec<u8> {
    // Rates an answer may come at: the mandatory ones.
    let cck = if link.channel <= 14 { 0xF } else { 0 };
    let ofdm = 0x15; // 6, 12 and 24 Mbit/s
    let mut b = Bytes::new()
        .u32(0) // the context
        .u32(change as u32)
        .u32(5) // a station in a network
        .u32(0)
        .raw(&link.own)
        .u16(0)
        .raw(&link.bssid)
        .u16(0)
        .u32(cck)
        .u32(ofdm)
        .u32(0) // no protection
        .u32(0) // long preamble
        .u32(if link.short_slot { 1 << 4 } else { 0 })
        // Group frames pass; so do beacons while there is nothing to tell the firmware yet.
        .u32(1 << 2 | if association.is_none() { 1 << 6 } else { 0 })
        .u32(0); // no quality of service
    // The four transmit FIFOs (and an unused fifth): contention window, AIFS, FIFO.
    for fifo in 0..4 {
        b = b.u16(15).u16(1023).u8(2).u8(1 << fifo).u16(0);
    }
    b = b.zeros(8);
    // The station's part; the field is as large as the largest kind of interface needs.
    let mut station = Bytes::new();
    if let Some(a) = association {
        let interval = u32::from(link.beacon_interval).max(1);
        let dtim = interval * u32::from(a.dtim_period).max(1);
        let until = u32::from(a.dtim_count) * interval * 1024;
        station = station
            .u32(1)
            .u32(a.card_time.wrapping_add(until))
            .raw(&a.tsf.wrapping_add(until.into()).to_le_bytes())
            .u32(interval)
            .u32(u32::MAX / interval)
            .u32(dtim)
            .u32(u32::MAX / dtim)
            .u32(10) // listen interval
            .u32(a.aid.into())
            .u32(a.card_time);
    }
    let mut station = station.0;
    station.resize(48, 0);
    b.raw(&station).0
}

/// Tie the interface to the radio context.
pub fn binding() -> Vec<u8> {
    Bytes::new().u32(0).u32(Change::Add as u32).u32(0).u32(u32::MAX).u32(u32::MAX).u32(0).0
}

pub fn add_ap_station(bssid: [u8; 6]) -> Vec<u8> {
    Bytes::new()
        .u8(0) // add
        .u8(0)
        .u16(0xFFFF) // no aggregation
        .u32(0) // of MAC context 0
        .raw(&bssid)
        .u16(0)
        .u8(AP_STATION)
        .zeros(1 + 2 + 4)
        .u32(3 << 26) // the mask of "40 MHz" and "MIMO": neither
        .zeros(1 + 1 + 2 + 2 + 1)
        .u8(0) // station type: the link
        .zeros(2 + 2)
        .u32(1 << DATA_QUEUE)
        .zeros(4)
        .0
}

/// The data queue: as `aux_queue`, for the access point on the best-effort FIFO.
pub fn data_queue() -> Vec<u8> {
    Bytes::new().u8(0).u8(AP_STATION).u8(0).u8(DATA_QUEUE).u8(1).u8(0).u8(1).u8(64).u32(0).0
}

/// Keep the radio on the channel from now for `duration` (units of 1024 µs), so that the
/// exchange with the access point is not interrupted.
pub fn time_event(duration: u32, max_delay: u32) -> Vec<u8> {
    Bytes::new()
        .u32(0) // MAC context 0
        .u32(Change::Add as u32)
        .u32(0) // the event of a station associating
        .u32(0) // at once
        .u32(max_delay)
        .u32(0)
        .u32(1)
        .u32(duration)
        .u8(1) // once
        .u8(0) // in one piece
        .u16(1 | 1 << 1 | 1 << 11) // report start and end, start immediately
        .0
}

pub fn time_event_accepted(payload: &[u8]) -> bool {
    le32(payload, 0) == Some(0)
}

/// Rate indices for legacy rates, fastest first, as the card codes them.
const OFDM_RATES: [u32; 8] = [3, 1, 11, 9, 7, 5, 15, 13];
/// 11, 5.5, 2 and 1 Mbit/s.
const CCK_RATES: [u32; 4] = [110, 55, 20, 10];
const ANTENNA_A: u32 = 1 << 14;
const CCK: u32 = 1 << 9;

/// How a frame to the access point is retried: each attempt one step down.
pub fn link_quality(channel: u8) -> Vec<u8> {
    let mut rates: Vec<u32> = OFDM_RATES.iter().map(|r| r | ANTENNA_A).collect();
    if channel <= 14 {
        rates.extend(CCK_RATES.iter().map(|r| r | CCK | ANTENNA_A));
    }
    let slowest = *rates.last().unwrap_or(&0);
    rates.resize(16, slowest);
    let mut b = Bytes::new()
        .u8(AP_STATION)
        .u8(0)
        .u16(0)
        .u8(0) // flags
        .u8(0) // no MIMO rates
        .u8(1) // antenna A
        .u8(3)
        .zeros(4)
        .u16(4000)
        .u8(3)
        .u8(0x3F)
        .u32(0);
    for r in rates {
        b = b.u32(r);
    }
    b.u32(0).0
}

/// Accept all group-addressed frames of this network.
pub fn multicast_filter(bssid: [u8; 6]) -> Vec<u8> {
    Bytes::new().u8(1).u8(0).u8(0).u8(1).raw(&bssid).u16(0).0
}

/// Give the one channel context all the radio's time.
pub fn time_quota() -> Vec<u8> {
    let mut b = Bytes::new().u32(0).u32(128).u32(0).u32(0);
    for _ in 1..4 {
        b = b.u32(u32::MAX).u32(0).u32(0).u32(0);
    }
    b.0
}

/// Give the card a CCMP key, so that it decrypts what arrives under it. `group` is the key's
/// index if it is the group key.
pub fn add_key(key: &[u8; 16], group: Option<u8>) -> Vec<u8> {
    // CCMP, looked up by key id, and whether it is for group frames.
    let mut flags: u16 = 2 | 1 << 3;
    let mut slot = 0;
    if let Some(index) = group {
        flags |= u16::from(index & 3) << 8 | 1 << 14;
        slot = 1;
    }
    Bytes::new().u8(AP_STATION).u8(slot).u16(flags).raw(key).zeros(16 + 16 + 12).0
}

// Transmitting.

/// Bytes of a transmit command before the 802.11 header: command header and parameters.
const TRANSMIT_HEADER: usize = 4 + 56;
/// Where in it the card writes its own notes.
pub const TRANSMIT_SCRATCH: u64 = 4 + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A management frame: at the lowest rate.
    Management { association_request: bool },
    /// An EAPOL message: a data frame, at the lowest rate, so that it arrives.
    Handshake,
    /// Any other data: at the rates of `link_quality`.
    Data,
}

/// A transmit command up to the end of the 802.11 header `header`; `body` bytes of payload
/// follow it in memory (with the CCMP header in front, if `key` is given). `buffer` is where the
/// command starts in memory.
pub fn transmit(index: u8, header: &[u8], body: usize, kind: Kind, key: Option<&[u8; 16]>, channel: u8, buffer: u64) -> Vec<u8> {
    let group = header.get(4).is_some_and(|b| b & 1 != 0);
    // No Bluetooth priority over us, sequence numbers from the card.
    let mut flags: u32 = 1 << 12 | 1 << 13;
    if !group {
        flags |= 1 << 3; // expect an acknowledgement
    }
    let mut rate = 0;
    if kind == Kind::Data && !group {
        flags |= 1 << 4; // the station's rate table
    } else {
        rate = if channel <= 14 { CCK_RATES[3] | CCK | ANTENNA_A } else { OFDM_RATES[7] | ANTENNA_A };
    }
    let (retries, power_management) = match kind {
        Kind::Management { association_request } => (3, if association_request { 3 } else { 2 }),
        Kind::Handshake | Kind::Data => (7, 0),
    };
    let scratch = buffer + TRANSMIT_SCRATCH;
    let b = Bytes::new()
        .u8(cmd::TRANSMIT as u8)
        .u8(0)
        .u8(index)
        .u8(DATA_QUEUE)
        .u16((header.len() + body) as u16)
        .u16(0)
        .u32(flags)
        .u32(0) // scratch
        .u32(rate)
        .u8(AP_STATION)
        .u8(if key.is_some() { 2 } else { 0 })
        .u8(0) // first entry of the rate table
        .u8(0)
        .raw(key.map_or(&[0; 16][..], |k| &k[..]))
        .u32(0)
        .u32(u32::MAX) // no lifetime
        .u32(scratch as u32)
        .u8((scratch >> 32) as u8 & 0xF)
        .u8(3) // RTS retries
        .u8(retries)
        .u8(if matches!(kind, Kind::Management { .. }) { 8 } else { 0 }) // traffic id
        .u16(power_management)
        .u16(0);
    debug_assert_eq!(b.0.len(), TRANSMIT_HEADER);
    b.raw(header).0
}

/// Whether a transmit command's answer says the frame was acknowledged.
pub fn transmitted(payload: &[u8]) -> bool {
    le16(payload, 36).is_some_and(|s| matches!(s & 0xFF, 1 | 2))
}

/// The CCMP header of a frame with this packet number, under the pairwise key.
pub fn ccmp_header(packet_number: u64) -> [u8; 8] {
    let p = packet_number.to_le_bytes();
    [p[0], p[1], 0, 0x20, p[2], p[3], p[4], p[5]]
}

/// Key id and packet number of a CCMP header.
pub fn ccmp_packet_number(header: &[u8]) -> Option<(u8, u64)> {
    let h: [u8; 8] = header.get(..8)?.try_into().ok()?;
    (h[3] & 0x20 != 0).then(|| (h[3] >> 6, u64::from_le_bytes([h[0], h[1], h[4], h[5], h[6], h[7], 0, 0])))
}

/// How many beacons in a row the card has missed.
pub fn missed_beacons(payload: &[u8]) -> Option<u32> {
    le32(payload, 8)
}
