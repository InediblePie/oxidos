//! Wi-Fi (ADR 0023): so far, scanning with the Intel 8265. Nothing touches the card until a
//! command is written to `/dev/wlan` (root); `/sys/wlan` shows its state, the networks of the
//! last scan and what happened.
//!
//! `start` | `scan` | `stop` | `csr OFFSET` | `prph ADDRESS` | `dump`

mod iwl8265;
mod mvm;

use crate::pci;
use crate::sync::{Mutex, SpinLock};
use abi::Errno;
use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;
use wlan::frame::Security;

const PCI_ID: (u16, u16) = (0x8086, 0x24FD);

static DEVICE: SpinLock<Option<pci::Device>> = SpinLock::new(None);
/// The card, once touched. Its DMA memory is never freed: the device may still hold addresses.
static CARD: Mutex<Option<mvm::Mvm>> = Mutex::new(None);
static STATE: SpinLock<&str> = SpinLock::new("off");
/// The MAC address once known, and the last scan's results as text.
static SEEN: SpinLock<(Option<[u8; 6]>, String)> = SpinLock::new((None, String::new()));
static LOG: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
const LOG_LINES: usize = 200;

pub(crate) fn note(line: String) {
    info!("wlan: {line}");
    let mut log = LOG.lock();
    if log.len() == LOG_LINES {
        log.remove(0);
    }
    let ms = crate::time::uptime_ms();
    log.push(format!("[{}.{:03}] {line}", ms / 1000, ms % 1000));
}

pub fn log() -> String {
    LOG.lock().iter().flat_map(|l| [l.as_str(), "\n"]).collect()
}

pub fn init(devs: &[pci::Device]) {
    if let Some(d) = devs.iter().find(|d| (d.vendor, d.device) == PCI_ID) {
        info!("wlan: Intel 8265 (off until started through /dev/wlan)");
        *DEVICE.lock() = Some(*d);
    }
}

fn number(word: &str) -> Result<u32, Errno> {
    u32::from_str_radix(word.trim_start_matches("0x"), 16).map_err(|_| Errno::Inval)
}

/// A command written to `/dev/wlan`. Failures of the card are in the log.
pub fn control(command: &str) -> Result<(), Errno> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let device = (*DEVICE.lock()).ok_or(Errno::NoEnt)?;
    let mut card = CARD.lock();
    if card.is_none() {
        *card = Some(mvm::Mvm::new(iwl8265::Card::new(device).map_err(|e| {
            note(e.into());
            Errno::Io
        })?));
    }
    let mvm = card.as_mut().ok_or(Errno::Io)?;
    match words[..] {
        [] => {}
        ["start"] | ["scan"] => {
            *STATE.lock() = "busy";
            let result = if words[0] == "scan" { mvm.scan().map(|n| SEEN.lock().1 = table(&n)) } else { mvm.up() };
            match result {
                Ok(()) => {
                    SEEN.lock().0 = mvm.mac();
                    *STATE.lock() = "ready";
                }
                Err(e) => {
                    note(format!("{} failed: {e}", words[0]));
                    mvm.card.dump();
                    mvm.stop();
                    *STATE.lock() = "failed";
                    return Err(Errno::Io);
                }
            }
        }
        ["stop"] => {
            mvm.stop();
            *STATE.lock() = "off";
            note("stopped".into());
        }
        ["dump"] => mvm.card.dump(),
        ["csr", offset] => {
            let offset = number(offset)?;
            let value = mvm.card.read_register(offset).ok_or(Errno::Inval)?;
            note(format!("csr {offset:#x} = {value:#010x}"));
        }
        ["prph", address] => {
            let address = number(address)?;
            match mvm.card.read_periphery(address) {
                Ok(value) => note(format!("prph {address:#x} = {value:#010x}")),
                Err(e) => note(format!("prph {address:#x}: {e}")),
            }
        }
        _ => return Err(Errno::Inval),
    }
    Ok(())
}

/// One line per network. Names are whatever a stranger chose to broadcast, so anything that
/// could act on a terminal is replaced.
fn table(networks: &[mvm::Network]) -> String {
    let mut out = String::from("bssid              channel  dBm  security     name\n");
    for n in networks {
        let b = &n.bss.bssid;
        let security = match n.bss.security {
            Security::Open => "open",
            Security::Wpa2Personal => "wpa2",
            Security::Unsupported => "unsupported",
        };
        let name: String = String::from_utf8_lossy(&n.bss.ssid).chars().map(|c| if c.is_control() { '?' } else { c }).collect();
        let name = if n.bss.ssid.iter().all(|&c| c == 0) { String::from("(hidden)") } else { name };
        let signal = n.signal.map_or_else(|| String::from("?"), |s| format!("{s}"));
        let _ = writeln!(out, "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}  {:>7}  {signal:>3}  {security:<11}  {name}", b[0], b[1], b[2], b[3], b[4], b[5], n.bss.channel);
    }
    out
}

/// `/sys/wlan`.
pub fn report() -> String {
    if DEVICE.lock().is_none() {
        return "no supported wireless card\n".into();
    }
    let mut out = format!("device 8086:24fd Intel 8265\nstate {}\n", *STATE.lock());
    let (mac, networks) = SEEN.lock().clone();
    if let Some([a, b, c, d, e, f]) = mac {
        let _ = writeln!(out, "address {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}");
    }
    out + &networks + "log:\n" + &log()
}

/// Stop the card's DMA before power-off or reboot.
pub fn shutdown() {
    if let Some(mvm) = CARD.lock().as_mut() {
        mvm.stop();
    }
}
