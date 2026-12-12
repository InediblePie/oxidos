//! Running the card through its firmware: calibrate with the init program, then configure the
//! runtime program, scan, and join one access point. The order of the commands is that of
//! OpenBSD's `iwm` driver. Who says what to the access point is the daemon's business; here are
//! the card's contexts and keys, and the frames going both ways.

use super::iwl8265::{Card, Message};
use super::note;
use crate::time::monotonic_ns;
use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;
use iwl::msg::{self, cmd, notif};
use wlan::device::Event;

const FIRMWARE: &str = "/lib/firmware/iwlwifi-8265-36.ucode";
/// More than any section of the non-volatile memory is long.
const NVM_LIMIT: usize = 32 * 1024;
/// Beacons missed in a row after which the access point is taken to be gone.
const MISSED_LIMIT: u32 = 30;
/// Frames for the network stack not yet taken; more are dropped.
const RECEIVED_LIMIT: usize = 128;
const EAPOL: [u8; 2] = [0x88, 0x8E];

/// A network heard while scanning.
#[derive(Clone)]
pub struct Network {
    pub bss: wlan::frame::Bss,
    /// The strongest reception, in dBm.
    pub signal: Option<i16>,
    short_slot: bool,
    /// The last beacon's time stamp and arrival, and its announcement of waiting group traffic
    /// (count and period).
    tsf: u64,
    card_time: u32,
    dtim: Option<(u8, u8)>,
}

/// The access point we are tuned to.
struct Joined {
    network: Network,
    link: msg::Link,
    pairwise: Option<[u8; 16]>,
    /// Of what we send under the pairwise key.
    packet_number: u64,
    /// The highest seen from the access point under the pairwise key, for each traffic id and
    /// for frames without one, and under the group key. Lower ones are replays.
    seen: [u64; 17],
    group: Option<(u8, [u8; 16])>,
    group_seen: u64,
    connected: bool,
}

#[derive(Default)]
struct Counters {
    data_in: u64,
    data_out: u64,
    /// Protected frames the card could not decrypt or authenticate.
    undecryptable: u64,
    replayed: u64,
}

/// What the card said without being asked.
#[derive(Default)]
struct Heard {
    init_complete: bool,
    calibration: msg::Calibration,
    scan_done: Option<bool>,
    /// The radio report that precedes each received frame.
    radio: Option<msg::Radio>,
    frames: u32,
    networks: Vec<Network>,
    /// Messages nothing is done with, so that each kind is logged once.
    ignored: Vec<u16>,
    joined: Option<Joined>,
    /// For the daemon, encoded.
    events: Vec<Vec<u8>>,
    /// Ethernet frames for the network stack.
    received: Vec<Vec<u8>>,
    counters: Counters,
}

/// What is known once the runtime firmware is configured.
struct Up {
    mac: [u8; 6],
    antennas: (u8, u8),
    channels: Vec<msg::Channel>,
    /// Channel entries of a scan command.
    capacity: usize,
}

pub struct Mvm {
    pub card: Card,
    heard: Heard,
    up: Option<Up>,
    /// The last scan's results, kept while the card is restarted.
    networks: Vec<Network>,
}

impl Mvm {
    pub fn new(card: Card) -> Mvm {
        Mvm { card, heard: Heard::default(), up: None, networks: Vec::new() }
    }

    pub fn mac(&self) -> Option<[u8; 6]> {
        self.up.as_ref().map(|u| u.mac)
    }

    pub fn stop(&mut self) {
        self.up = None;
        self.heard.joined = None;
        self.card.stop();
    }

    pub fn joined(&self) -> bool {
        self.heard.joined.is_some()
    }

    /// Our address, once data may flow.
    pub fn link(&self) -> Option<[u8; 6]> {
        self.heard.joined.as_ref().filter(|j| j.connected).map(|j| j.link.own)
    }

    /// Whether a frame for the access point can be queued.
    pub fn tx_ready(&self) -> bool {
        self.card.tx_room()
    }

    pub fn take_events(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.heard.events)
    }

    pub fn take_received(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.heard.received)
    }

    /// Take in what has arrived.
    pub fn poll(&mut self) -> Result<(), &'static str> {
        for m in self.card.receive() {
            self.heard.message(m);
        }
        if self.card.failed() { Err("the firmware or the hardware reports an error") } else { Ok(()) }
    }

    /// Lines about the connection for `/sys/wlan`.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        if let Some(j) = &self.heard.joined {
            let [a, b, c, d, e, f] = j.link.bssid;
            let _ = writeln!(out, "access point {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x} channel {}", j.link.channel);
        }
        let c = &self.heard.counters;
        let _ = writeln!(out, "data in {} out {} unsent {} undecryptable {} replayed {}", c.data_in, c.data_out, self.card.tx_failed, c.undecryptable, c.replayed);
        out
    }

    /// Bring the card to where it can scan. Nothing to do if it already is.
    pub fn up(&mut self) -> Result<(), &'static str> {
        if self.up.is_some() && !self.card.failed() {
            return Ok(());
        }
        self.up = None;
        self.heard = Heard::default();
        let file = crate::vfs::read_file(abi::perm::Cred::ROOT, "/", FIRMWARE, abi::perm::R).map_err(|_| "cannot read /lib/firmware/iwlwifi-8265-36.ucode")?;
        let fw = iwl::parse(&file).map_err(|_| "the firmware file is not valid")?;
        note(format!("firmware {}", fw.version));

        // The init program reads the card's memory and calibrates the radio.
        self.card.boot(&fw, false)?;
        let nvm = self.read_nvm()?;
        let mac = match nvm.mac {
            Some(mac) => mac,
            None => {
                let (first, second) = self.card.mac_registers()?;
                msg::mac_from_registers(first, second)
            }
        };
        let [a, b, c, d, e, f] = mac;
        note(format!("address {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}, {} channels, antennas tx {} rx {}", nvm.channels.len(), nvm.tx_antennas, nvm.rx_antennas));
        // The antennas the firmware file and the card agree on.
        let from_file = |shift: u32, card: u8| {
            let mask = (fw.phy_config >> shift) as u8 & 0xF;
            if card == 0 { mask } else { mask & card }
        };
        let (tx, rx) = (from_file(16, nvm.tx_antennas), from_file(20, nvm.rx_antennas));

        self.command(cmd::SMART_FIFO, &msg::smart_fifo_off())?;
        self.command(cmd::TX_ANTENNAS, &msg::tx_antennas(tx))?;
        self.command(cmd::PHY_CONFIG, &msg::phy_config(fw.phy_config, fw.init_calibration))?;
        self.wait(2_000, "calibration did not finish", |h| h.init_complete && h.calibration.complete())?;
        let calibration = core::mem::take(&mut self.heard.calibration);
        note(format!("calibrated, {} results", calibration.len()));

        // The runtime program, which is given those results.
        self.card.boot(&fw, true)?;
        if fw.paging_size != 0 {
            let (pages, blocks) = self.card.setup_paging(&fw.runtime, fw.paging_size)?;
            self.command(cmd::PAGING, &msg::paging(pages, &blocks))?;
        }
        self.command(cmd::TX_ANTENNAS, &msg::tx_antennas(tx))?;
        for payload in calibration.commands() {
            self.command(cmd::PHY_DB, &payload)?;
        }
        self.command(cmd::PHY_CONFIG, &msg::phy_config(fw.phy_config, fw.runtime_calibration))?;
        self.command(cmd::BT_CONFIG, &msg::bt_coexistence())?;
        self.command(cmd::DQA_ENABLE, &msg::dqa_enable())?;
        self.card.reset_queue(msg::AUX_QUEUE);
        self.command(cmd::SCD_QUEUE, &msg::aux_queue())?;
        if !msg::station_added(&self.command(cmd::ADD_STA, &msg::add_aux_station())?) {
            return Err("the firmware refuses the scanning station");
        }
        self.command(cmd::POWER, &msg::power_awake())?;
        if nvm.location_rules {
            let answer = self.command(cmd::MCC_UPDATE, &msg::country_query())?;
            match msg::country(&answer) {
                Some(([x, y], channels)) => note(format!("country rules {}{}, {channels} channels", x as char, y as char)),
                None => note("the country rules answer is too short".into()),
            }
        }
        self.command(cmd::SCAN_CFG, &msg::scan_config(tx, rx, mac, &nvm.channels, fw.scan_channels))?;
        self.up = Some(Up { mac, antennas: (tx, rx), channels: nvm.channels, capacity: fw.scan_channels });
        note("ready".into());
        Ok(())
    }

    /// Listen on every channel once and report the networks, strongest first.
    pub fn scan(&mut self) -> Result<Vec<Network>, &'static str> {
        if self.joined() {
            return Err("no scanning while joined to a network");
        }
        self.up()?;
        let up = self.up.as_ref().ok_or("not up")?;
        let request = msg::scan_request(up.mac, &up.channels, up.capacity);
        self.heard.scan_done = None;
        self.heard.frames = 0;
        self.heard.networks.clear();
        self.command(cmd::SCAN_REQUEST, &request)?;
        self.wait(20_000, "the scan did not finish", |h| h.scan_done.is_some())?;
        let how = if self.heard.scan_done == Some(true) { "completed" } else { "was cut short" };
        note(format!("scan {how}: {} frames, {} networks", self.heard.frames, self.heard.networks.len()));
        let mut networks = core::mem::take(&mut self.heard.networks);
        networks.sort_by_key(|n| -n.signal.unwrap_or(i16::MIN + 1));
        self.networks = networks.clone();
        Ok(networks)
    }

    /// Set the card's contexts up for an access point of the last scan, ready for the
    /// authentication frame.
    pub fn join(&mut self, bssid: [u8; 6]) -> Result<(), &'static str> {
        let network = self.networks.iter().find(|n| n.bss.bssid == bssid).cloned().ok_or("not heard in the last scan")?;
        // Leaving one access point for another is a restart: there is less to get wrong.
        if self.joined() {
            self.stop();
        }
        self.up()?;
        let up = self.up.as_ref().ok_or("not up")?;
        let (tx, rx) = up.antennas;
        let link = msg::Link { own: up.mac, bssid, channel: network.bss.channel, beacon_interval: network.bss.beacon_interval, short_slot: network.short_slot };

        self.card.reset_queue(msg::DATA_QUEUE);
        self.command(cmd::SCD_QUEUE, &msg::data_queue())?;
        self.command(cmd::PHY_CONTEXT, &msg::phy_context(msg::Change::Add, link.channel, tx, rx))?;
        self.command(cmd::MAC_CONTEXT, &msg::mac_context(msg::Change::Add, &link, None))?;
        if self.command(cmd::BINDING, &msg::binding())?.get(..4) != Some(&[0; 4]) {
            return Err("the firmware refuses the binding");
        }
        if !msg::station_added(&self.command(cmd::ADD_STA, &msg::add_ap_station(bssid))?) {
            return Err("the firmware refuses the access point's station");
        }
        self.command(cmd::LINK_QUALITY, &msg::link_quality(link.channel))?;
        let interval = u32::from(link.beacon_interval);
        if !msg::time_event_accepted(&self.command(cmd::TIME_EVENT, &msg::time_event(900, interval / 2))?) {
            note("the firmware does not hold the channel for us".into());
        }
        let [a, b, c, d, e, f] = bssid;
        note(format!("tuned to {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x} on channel {}", link.channel));
        self.heard.joined =
            Some(Joined { network, link, pairwise: None, packet_number: 0, seen: [0; 17], group: None, group_seen: 0, connected: false });
        Ok(())
    }

    /// The access point accepted us under this association id.
    pub fn associated(&mut self, aid: u16) -> Result<(), &'static str> {
        let j = self.heard.joined.as_ref().ok_or("not joined")?;
        let (link, n) = (j.link, &j.network);
        let association =
            n.dtim.map(|(dtim_count, dtim_period)| msg::Association { aid, dtim_count, dtim_period, tsf: n.tsf, card_time: n.card_time });
        self.command(cmd::MAC_CONTEXT, &msg::mac_context(msg::Change::Modify, &link, association.as_ref()))?;
        self.command(cmd::MULTICAST_FILTER, &msg::multicast_filter(link.bssid))?;
        self.command(cmd::TIME_QUOTA, &msg::time_quota())?;
        note(format!("associated, id {aid}"));
        Ok(())
    }

    pub fn pairwise_key(&mut self, key: [u8; 16]) -> Result<(), &'static str> {
        let j = self.heard.joined.as_ref().ok_or("not joined")?;
        // Installing the key in use again would start the packet numbers over, which is what the
        // "KRACK" attacks are after.
        if j.pairwise == Some(key) {
            return Ok(());
        }
        self.command(cmd::ADD_KEY, &msg::add_key(&key, None))?;
        if let Some(j) = &mut self.heard.joined {
            (j.pairwise, j.packet_number, j.seen) = (Some(key), 0, [0; 17]);
        }
        Ok(())
    }

    pub fn group_key(&mut self, index: u8, packet_number: u64, key: [u8; 16]) -> Result<(), &'static str> {
        let j = self.heard.joined.as_ref().ok_or("not joined")?;
        if j.group == Some((index, key)) {
            return Ok(());
        }
        self.command(cmd::ADD_KEY, &msg::add_key(&key, Some(index)))?;
        if let Some(j) = &mut self.heard.joined {
            (j.group, j.group_seen) = (Some((index, key)), packet_number);
        }
        Ok(())
    }

    pub fn connected(&mut self) -> Result<(), &'static str> {
        let j = self.heard.joined.as_mut().ok_or("not joined")?;
        if j.pairwise.is_none() {
            return Err("no key yet");
        }
        j.connected = true;
        note("connected".into());
        Ok(())
    }

    /// A management frame the daemon made.
    pub fn send_management(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        let j = self.heard.joined.as_ref().ok_or("not joined")?;
        let (Some(header), Some(body)) = (frame.get(..24), frame.get(24..)) else { return Err("a frame without a header") };
        let kind = msg::Kind::Management { association_request: frame[0] == 0 };
        if !self.card.transmit(header, body, kind, None, j.link.channel) {
            note("a management frame could not be queued".into());
        }
        Ok(())
    }

    /// An EAPOL message to the access point: encrypted once there is a key.
    pub fn send_eapol(&mut self, packet: &[u8]) -> Result<(), &'static str> {
        let j = self.heard.joined.as_ref().ok_or("not joined")?;
        let ethernet = [&j.link.bssid[..], &j.link.own, &EAPOL, packet].concat();
        self.send_data(&ethernet, msg::Kind::Handshake);
        Ok(())
    }

    /// An Ethernet frame from the network stack. False if it was dropped.
    pub fn send_ethernet(&mut self, ethernet: &[u8]) -> bool {
        self.heard.joined.as_ref().is_some_and(|j| j.connected) && self.send_data(ethernet, msg::Kind::Data)
    }

    fn send_data(&mut self, ethernet: &[u8], kind: msg::Kind) -> bool {
        let Some(j) = &mut self.heard.joined else { return false };
        let Some(frame) = wlan::frame::from_ethernet(ethernet, j.link.bssid, j.pairwise.is_some()) else { return false };
        let (header, rest) = frame.split_at(24);
        let body = match j.pairwise {
            Some(_) => {
                j.packet_number += 1;
                [&msg::ccmp_header(j.packet_number)[..], rest].concat()
            }
            None => rest.to_vec(),
        };
        let sent = self.card.transmit(header, &body, kind, j.pairwise.as_ref(), j.link.channel);
        self.heard.counters.data_out += u64::from(sent);
        sent
    }

    fn read_nvm(&mut self) -> Result<msg::Nvm, &'static str> {
        use msg::section::{MAC_OVERRIDE, PHY_SKU, REGULATORY, SW};
        let mut read = |section: u16| -> Result<Vec<u8>, &'static str> {
            let mut data = Vec::new();
            while data.len() < NVM_LIMIT {
                let answer = self.command(cmd::NVM_ACCESS, &msg::nvm_read(section, data.len() as u16))?;
                let Some(piece) = msg::nvm_piece(&answer) else { break };
                data.extend_from_slice(piece);
                if piece.len() < usize::from(msg::NVM_PIECE) {
                    break;
                }
            }
            Ok(data)
        };
        let (sw, regulatory, sku, mac) = (read(SW)?, read(REGULATORY)?, read(PHY_SKU)?, read(MAC_OVERRIDE)?);
        note(format!("nvm sections: sw {} regulatory {} phy_sku {} mac {}", sw.len(), regulatory.len(), sku.len(), mac.len()));
        msg::parse_nvm(&sw, &regulatory, &sku, &mac).ok_or("the card's memory is not as expected")
    }

    /// Send a command and return the card's answer to it.
    fn command(&mut self, id: u16, payload: &[u8]) -> Result<Vec<u8>, &'static str> {
        let index = self.card.submit(id, payload)?;
        let end = monotonic_ns() + 1_000_000_000;
        loop {
            let mut answer = None;
            for m in self.card.receive() {
                // What the card sends by itself has bit 7 of the queue set.
                if m.queue == msg::COMMAND_QUEUE && m.index == index {
                    answer = Some(m);
                } else {
                    self.heard.message(m);
                }
            }
            if let Some(m) = answer {
                // In an answer the group byte carries flags; 0x40 is "failed".
                if m.id & 0x4000 != 0 {
                    note(format!("command {id:#x} was refused"));
                    return Err("the firmware refuses a command");
                }
                return Ok(m.payload);
            }
            if self.card.failed() {
                note(format!("error while waiting for command {id:#x}"));
                return Err("the firmware or the hardware reports an error");
            }
            if monotonic_ns() > end {
                note(format!("no answer to command {id:#x}"));
                return Err("the firmware does not answer");
            }
            crate::sched::sleep_ms(1);
        }
    }

    /// Take in messages until `done`.
    fn wait(&mut self, ms: u64, timeout: &'static str, done: impl Fn(&Heard) -> bool) -> Result<(), &'static str> {
        let end = monotonic_ns() + ms * 1_000_000;
        loop {
            for m in self.card.receive() {
                self.heard.message(m);
            }
            if done(&self.heard) {
                return Ok(());
            }
            if self.card.failed() {
                return Err("the firmware or the hardware reports an error");
            }
            if monotonic_ns() > end {
                return Err(timeout);
            }
            crate::sched::sleep_ms(2);
        }
    }
}

impl Heard {
    fn message(&mut self, m: Message) {
        match m.id {
            notif::INIT_COMPLETE => self.init_complete = true,
            notif::CALIBRATION => {
                if self.calibration.store(&m.payload).is_none() {
                    note(format!("calibration result of an unknown kind ({} bytes)", m.payload.len()));
                }
            }
            notif::RX_PHY => self.radio = msg::radio(&m.payload),
            notif::RX_FRAME => self.frame(&m.payload),
            notif::SCAN_COMPLETE => self.scan_done = Some(msg::scan_completed(&m.payload)),
            notif::SCAN_ITERATION | notif::TIME_EVENT => {}
            notif::MISSED_BEACONS => {
                if self.joined.is_some() && msg::missed_beacons(&m.payload).is_some_and(|n| n > MISSED_LIMIT) {
                    note("the access point's beacons have stopped".into());
                    self.joined = None;
                    self.events.push(Event::Lost.encode());
                }
            }
            notif::ERROR => {
                let word = |at: usize| m.payload.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                note(format!("firmware error {:#x} in command {:#x}", word(0), word(4) & 0xFF));
            }
            id => {
                if !self.ignored.contains(&id) {
                    self.ignored.push(id);
                    note(format!("ignoring message {id:#x} ({} bytes)", m.payload.len()));
                }
            }
        }
    }

    fn frame(&mut self, payload: &[u8]) {
        let (Some((frame, status)), Some(radio)) = (msg::received(payload), self.radio) else { return };
        if self.joined.is_some() {
            self.from_access_point(frame, status);
        } else {
            self.frames += 1;
            self.beacon(frame, radio);
        }
    }

    fn beacon(&mut self, frame: &[u8], radio: msg::Radio) {
        let Some(bss) = wlan::frame::parse_beacon(frame, radio.channel) else { return };
        // `parse_beacon` has seen to it that the fixed part is there.
        let tsf = frame.get(24..32).and_then(|b| b.try_into().ok()).map_or(0, u64::from_le_bytes);
        let short_slot = frame.get(35).is_some_and(|b| b & 4 != 0);
        let dtim = frame.get(36..).and_then(|e| wlan::frame::elements(e).find(|e| e.0 == 5)).and_then(|e| Some((*e.1.first()?, *e.1.get(1)?)));
        let heard = Network { bss, signal: radio.signal, short_slot, tsf, card_time: radio.time, dtim };
        match self.networks.iter_mut().find(|n| n.bss.bssid == heard.bss.bssid) {
            Some(n) => {
                let signal = n.signal.max(heard.signal);
                // A probe response names a network whose beacons do not.
                if !heard.bss.ssid.is_empty() {
                    *n = Network { dtim: heard.dtim.or(n.dtim), ..heard };
                }
                n.signal = signal;
            }
            None => self.networks.push(heard),
        }
    }

    /// A frame while joined: only the access point's, addressed to us or to a group.
    fn from_access_point(&mut self, frame: &[u8], status: u32) {
        let Some(j) = &mut self.joined else { return };
        if frame.len() < 24 || frame[10..16] != j.link.bssid {
            return;
        }
        let group = frame[4] & 1 != 0;
        if !group && frame[4..10] != j.link.own {
            return;
        }
        match frame[0] & 0x0C {
            // Management: the answers to the daemon's requests, and being sent away.
            0x00 => {
                // The answer and where its status or reason code is, for the log.
                let answer = match frame[0] & 0xF0 {
                    0x10 => Some(("association answer, status", 26)),
                    0x30 => Some(("reassociation answer, status", 26)),
                    0xA0 => Some(("disassociation, reason", 24)),
                    0xB0 => Some(("authentication answer, status", 28)),
                    0xC0 => Some(("deauthentication, reason", 24)),
                    _ => None,
                };
                if let Some((what, at)) = answer {
                    if let Some(&[low, high]) = frame.get(at..at + 2) {
                        note(format!("{what} {}", u16::from_le_bytes([low, high])));
                    }
                    self.events.push(Event::Frame(frame).encode());
                }
            }
            0x08 => {
                let quality = frame[0] & 0x80 != 0;
                let header = if quality { 26 } else { 24 };
                let mut iv = 0;
                if frame[1] & 0x40 != 0 {
                    let numbered = frame.get(header..).and_then(msg::ccmp_packet_number);
                    let (true, Some((_, number))) = (msg::decrypted(status), numbered) else {
                        self.counters.undecryptable += 1;
                        return;
                    };
                    let seen = if group {
                        &mut j.group_seen
                    } else {
                        let traffic = if quality { usize::from(frame.get(24).map_or(0, |b| b & 0x0F)) } else { 16 };
                        &mut j.seen[traffic]
                    };
                    if number <= *seen {
                        self.counters.replayed += 1;
                        return;
                    }
                    *seen = number;
                    iv = 8;
                }
                let Some(mut ethernet) = wlan::frame::to_ethernet(frame, iv) else { return };
                if ethernet.get(12..14) == Some(&EAPOL) {
                    if !group {
                        // The card may leave the check of the encryption after the message.
                        let packet = &ethernet[14..];
                        let len = packet.get(2..4).map_or(0, |b| 4 + usize::from(u16::from_be_bytes([b[0], b[1]])));
                        self.events.push(Event::Eapol(packet.get(..len).unwrap_or(packet)).encode());
                    }
                    return;
                }
                // Anything else counts only when it came encrypted over a finished connection,
                // and is not our own group frame coming back.
                if iv == 0 || !j.connected || ethernet[6..12] == j.link.own {
                    return;
                }
                self.counters.data_in += 1;
                if self.received.len() < RECEIVED_LIMIT {
                    ethernet.truncate(1514);
                    self.received.push(ethernet);
                }
            }
            _ => {}
        }
    }
}
