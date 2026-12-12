//! Wi-Fi (ADR 0023): so far, loading the Intel 8265's firmware. Nothing touches the card until
//! `start` is written to `/dev/wlan` (root); `/sys/wlan` shows its state and what happened.
//!
//! `start` [`runtime`] | `stop` | `csr OFFSET` | `prph ADDRESS` | `dump`

mod iwl8265;

use crate::pci;
use crate::sync::{Mutex, SpinLock};
use abi::Errno;
use alloc::{format, string::String, vec::Vec};

const PCI_ID: (u16, u16) = (0x8086, 0x24FD);

static DEVICE: SpinLock<Option<pci::Device>> = SpinLock::new(None);
/// The card, once touched. Its DMA memory is never freed: the device may still hold addresses.
static CARD: Mutex<Option<iwl8265::Card>> = Mutex::new(None);
static STATE: SpinLock<&str> = SpinLock::new("off");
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
        *card = Some(iwl8265::Card::new(device).map_err(|e| {
            note(e.into());
            Errno::Io
        })?);
    }
    let card = card.as_mut().ok_or(Errno::Io)?;
    match words[..] {
        [] => {}
        ["start"] | ["start", "init" | "runtime"] => {
            *STATE.lock() = "starting";
            match card.start(words.get(1) == Some(&"runtime")) {
                Ok(()) => *STATE.lock() = "alive",
                Err(e) => {
                    note(format!("start failed: {e}"));
                    card.dump();
                    card.stop();
                    *STATE.lock() = "failed";
                    return Err(Errno::Io);
                }
            }
        }
        ["stop"] => {
            card.stop();
            *STATE.lock() = "off";
            note("stopped".into());
        }
        ["dump"] => card.dump(),
        ["csr", offset] => {
            let offset = number(offset)?;
            let value = card.read_register(offset).ok_or(Errno::Inval)?;
            note(format!("csr {offset:#x} = {value:#010x}"));
        }
        ["prph", address] => {
            let address = number(address)?;
            match card.read_periphery(address) {
                Ok(value) => note(format!("prph {address:#x} = {value:#010x}")),
                Err(e) => note(format!("prph {address:#x}: {e}")),
            }
        }
        _ => return Err(Errno::Inval),
    }
    Ok(())
}

/// `/sys/wlan`.
pub fn report() -> String {
    if DEVICE.lock().is_none() {
        return "no supported wireless card\n".into();
    }
    format!("device 8086:24fd Intel 8265\nstate {}\nlog:\n{}", *STATE.lock(), log())
}

/// Stop the card's DMA before power-off or reboot.
pub fn shutdown() {
    if let Some(card) = CARD.lock().as_mut() {
        card.stop();
    }
}
