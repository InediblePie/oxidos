//! Running the card through its firmware: calibrate with the init program, then configure the
//! runtime program and scan. The order of the commands is that of OpenBSD's `iwm` driver.

use super::iwl8265::{Card, Message};
use super::note;
use crate::time::monotonic_ns;
use alloc::{format, vec::Vec};
use iwl::msg::{self, cmd, notif};

const FIRMWARE: &str = "/lib/firmware/iwlwifi-8265-36.ucode";
/// More than any section of the non-volatile memory is long.
const NVM_LIMIT: usize = 32 * 1024;

/// A network heard while scanning.
pub struct Network {
    pub bss: wlan::frame::Bss,
    /// The strongest reception, in dBm.
    pub signal: Option<i16>,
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
}

/// What is known once the runtime firmware is configured.
struct Up {
    mac: [u8; 6],
    channels: Vec<msg::Channel>,
    /// Channel entries of a scan command.
    capacity: usize,
}

pub struct Mvm {
    pub card: Card,
    heard: Heard,
    up: Option<Up>,
}

impl Mvm {
    pub fn new(card: Card) -> Mvm {
        Mvm { card, heard: Heard::default(), up: None }
    }

    pub fn mac(&self) -> Option<[u8; 6]> {
        self.up.as_ref().map(|u| u.mac)
    }

    pub fn stop(&mut self) {
        self.up = None;
        self.card.stop();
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
        self.up = Some(Up { mac, channels: nvm.channels, capacity: fw.scan_channels });
        note("ready".into());
        Ok(())
    }

    /// Listen on every channel once and report the networks, strongest first.
    pub fn scan(&mut self) -> Result<Vec<Network>, &'static str> {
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
        Ok(networks)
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
            notif::SCAN_ITERATION => {}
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
        let (Some(frame), Some(radio)) = (msg::received(payload), self.radio) else { return };
        self.frames += 1;
        let Some(bss) = wlan::frame::parse_beacon(frame, radio.channel) else { return };
        match self.networks.iter_mut().find(|n| n.bss.bssid == bss.bssid) {
            Some(n) => {
                n.signal = n.signal.max(radio.signal);
                // A probe response names a network whose beacons do not.
                if !bss.ssid.is_empty() {
                    n.bss = bss;
                }
            }
            None => self.networks.push(Network { bss, signal: radio.signal }),
        }
    }
}
