//! Wi-Fi (ADR 0023) with the Intel 8265. Nothing touches the card until something is written to
//! `/dev/wlan` (root); `/sys/wlan` shows its state, the networks of the last scan and what
//! happened.
//!
//! Two kinds of writes share the device. Text, for a person: `start` | `scan` | `stop` |
//! `csr OFFSET` | `prph ADDRESS` | `dump`, and reading gives the log. Binary
//! `wlan::device::Request`s, for the daemon that joins a network: after the first one, reading
//! gives `wlan::device::Event`s, one per read, and `poll` says when there is one. The card is
//! switched off when the daemon that joined closes the device.
//!
//! The network stack sees a connected card as a second Ethernet controller ([`link`],
//! [`receive`], [`transmit`]). Frames go through two queues, so that the stack never waits for
//! the card, which a scan holds for seconds.

mod iwl8265;
mod mvm;

use crate::pci;
use crate::sync::{Mutex, SpinLock, WaitQueue};
use crate::vfs::{FileOps, POLL_WQ, Result};
use abi::{Errno, FileKind, Stat};
use alloc::{collections::VecDeque, format, string::String, sync::Arc, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use wlan::device::{Event, Request};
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

/// Events the daemon has not read yet; the oldest go when nobody does.
static EVENTS: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
const EVENT_LIMIT: usize = 512;
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// The open file the events are for, and the one that sends requests; 0 for none.
static OWNER: AtomicU64 = AtomicU64::new(0);
static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
/// The owner closed the device.
static ABANDONED: AtomicBool = AtomicBool::new(false);
/// Joined to an access point, so the card must be looked at all the time.
static JOINED: AtomicBool = AtomicBool::new(false);
static WAKE: WaitQueue = WaitQueue::new();

/// Our address while connected.
static LINK: SpinLock<Option<[u8; 6]>> = SpinLock::new(None);
static RECEIVED: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static TO_SEND: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
/// The stack has queued a frame since the task last looked.
static TX_PENDING: AtomicBool = AtomicBool::new(false);
const RECEIVE_LIMIT: usize = 256;
const SEND_LIMIT: usize = 64;

/// Whether this machine has a supported card.
pub fn present() -> bool {
    DEVICE.lock().is_some()
}

/// Our address while data can flow.
pub fn link() -> Option<[u8; 6]> {
    *LINK.lock()
}

pub fn rx_pending() -> bool {
    !RECEIVED.lock().is_empty()
}

/// The next received Ethernet frame.
pub fn receive(out: &mut [u8]) -> Option<usize> {
    let frame = RECEIVED.lock().pop_front()?;
    let len = frame.len().min(out.len());
    out[..len].copy_from_slice(&frame[..len]);
    Some(len)
}

pub fn tx_ready() -> bool {
    TO_SEND.lock().len() < SEND_LIMIT
}

/// Queue an Ethernet frame; false if it was dropped.
pub fn transmit(frame: &[u8]) -> bool {
    if link().is_none() || !tx_ready() {
        return false;
    }
    TO_SEND.lock().push_back(frame.to_vec());
    TX_PENDING.store(true, Ordering::SeqCst);
    WAKE.wake_all();
    true
}

/// Move frames between the card and the queues, and tell the stack what changed.
fn exchange(mvm: &mut mvm::Mvm) {
    let link = mvm.link();
    let changed = core::mem::replace(&mut *LINK.lock(), link) != link;
    TX_PENDING.store(false, Ordering::SeqCst);
    let mut arrived = false;
    if link.is_none() {
        mvm.take_received();
        RECEIVED.lock().clear();
        TO_SEND.lock().clear();
    } else {
        while mvm.tx_ready() {
            let Some(frame) = TO_SEND.lock().pop_front() else { break };
            mvm.send_ethernet(&frame);
        }
        for frame in mvm.take_received() {
            let mut queue = RECEIVED.lock();
            if queue.len() < RECEIVE_LIMIT {
                queue.push_back(frame);
                arrived = true;
            }
        }
    }
    if changed || arrived {
        crate::net::kick();
    }
}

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
        crate::sched::spawn("wlan", task);
    }
}

fn number(word: &str) -> Result<u32> {
    u32::from_str_radix(word.trim_start_matches("0x"), 16).map_err(|_| Errno::Inval)
}

/// Run `work` on the card, creating its driver first if this is the first time.
fn with_card<T>(work: impl FnOnce(&mut mvm::Mvm) -> Result<T>) -> Result<T> {
    let device = (*DEVICE.lock()).ok_or(Errno::NoEnt)?;
    let mut card = CARD.lock();
    if card.is_none() {
        *card = Some(mvm::Mvm::new(iwl8265::Card::new(device).map_err(|e| {
            note(e.into());
            Errno::Io
        })?));
    }
    let mvm = card.as_mut().ok_or(Errno::Io)?;
    let result = work(mvm);
    exchange(mvm);
    queue(mvm.take_events());
    JOINED.store(mvm.joined(), Ordering::SeqCst);
    WAKE.wake_all();
    result
}

fn queue(events: Vec<Vec<u8>>) {
    if events.is_empty() {
        return;
    }
    let mut queue = EVENTS.lock();
    // One longer than any reader's buffer would never leave the queue.
    for event in events.into_iter().filter(|e| e.len() <= wlan::device::MAX) {
        if queue.len() == EVENT_LIMIT {
            queue.pop_front();
        }
        queue.push_back(event);
    }
    PENDING.store(queue.len(), Ordering::SeqCst);
    drop(queue);
    POLL_WQ.wake_all();
}

fn forget_events() {
    EVENTS.lock().clear();
    PENDING.store(0, Ordering::SeqCst);
}

/// The card failed at something: say so, and switch it off.
fn failed(mvm: &mut mvm::Mvm, what: &str, why: &str) -> Errno {
    note(format!("{what} failed: {why}"));
    mvm.card.dump();
    mvm.stop();
    *STATE.lock() = "failed";
    Errno::Io
}

fn off(mvm: &mut mvm::Mvm) {
    mvm.stop();
    *STATE.lock() = "off";
    note("stopped".into());
}

fn scan(mvm: &mut mvm::Mvm) -> Result<Vec<mvm::Network>> {
    if mvm.joined() {
        note("no scanning while joined to a network".into());
        return Err(Errno::Busy);
    }
    *STATE.lock() = "busy";
    let networks = mvm.scan().map_err(|e| failed(mvm, "scan", e))?;
    SEEN.lock().1 = table(&networks);
    ready(mvm);
    Ok(networks)
}

fn ready(mvm: &mvm::Mvm) {
    SEEN.lock().0 = mvm.mac();
    *STATE.lock() = "ready";
}

/// A line of text written to `/dev/wlan`. Failures of the card are in the log.
fn command(mvm: &mut mvm::Mvm, command: &str) -> Result<()> {
    let words: Vec<&str> = command.split_whitespace().collect();
    match words[..] {
        [] => {}
        ["start"] => {
            mvm.up().map_err(|e| failed(mvm, "start", e))?;
            if !mvm.joined() {
                ready(mvm);
            }
        }
        ["scan"] => {
            scan(mvm)?;
        }
        ["stop"] => off(mvm),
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

/// A request of the daemon.
fn request(mvm: &mut mvm::Mvm, request: Request) -> Result<()> {
    // Refusals that leave the card as it is: nothing has gone wrong with it.
    let refused = |why: &str| {
        note(format!("request refused: {why}"));
        Errno::Inval
    };
    match request {
        Request::Scan => {
            forget_events();
            let networks = scan(mvm)?;
            let mut events: Vec<Vec<u8>> =
                networks.iter().map(|n| Event::Network { bss: n.bss.clone(), signal: n.signal.map_or(i8::MIN, |s| s.clamp(-127, 0) as i8) }.encode()).collect();
            events.push(Event::ScanDone { own: mvm.mac().unwrap_or_default() }.encode());
            queue(events);
        }
        Request::Join { bssid } => {
            forget_events();
            *STATE.lock() = "busy";
            mvm.join(bssid).map_err(|e| failed(mvm, "join", e))?;
            *STATE.lock() = "joining";
        }
        Request::Send(frame) => mvm.send_management(frame).map_err(refused)?,
        Request::SendEapol(packet) => mvm.send_eapol(packet).map_err(refused)?,
        Request::Associated { aid } => mvm.associated(aid).map_err(refused)?,
        Request::PairwiseKey(key) => mvm.pairwise_key(key).map_err(refused)?,
        Request::GroupKey { index, packet_number, key } => mvm.group_key(index, packet_number, key).map_err(refused)?,
        Request::Connected => {
            mvm.connected().map_err(refused)?;
            *STATE.lock() = "connected";
        }
        Request::Leave => {
            forget_events();
            // Time for a last frame, the goodbye, to get out.
            crate::sched::sleep_ms(30);
            off(mvm);
        }
    }
    Ok(())
}

/// A write to `/dev/wlan` from the open file `file`.
fn control(file: &WlanFile, data: &[u8]) -> Result<()> {
    if wlan::device::is_request(data) {
        let parsed = Request::decode(data).ok_or(Errno::Inval)?;
        match OWNER.compare_exchange(0, file.id, Ordering::SeqCst, Ordering::SeqCst) {
            Err(other) if other != file.id => return Err(Errno::Busy),
            _ => file.daemon.store(true, Ordering::SeqCst),
        }
        with_card(|mvm| request(mvm, parsed))
    } else {
        let text = core::str::from_utf8(data).map_err(|_| Errno::Inval)?;
        with_card(|mvm| command(mvm, text))
    }
}

/// Looks at the card while joined: what it received, and what there is to send.
fn task() {
    loop {
        WAKE.wait_until_uninterruptible(|| JOINED.load(Ordering::SeqCst) || ABANDONED.load(Ordering::SeqCst));
        let abandoned = ABANDONED.swap(false, Ordering::SeqCst);
        let _ = with_card(|mvm| {
            if abandoned && mvm.joined() {
                off(mvm);
            } else if mvm.joined() {
                if let Err(e) = mvm.poll() {
                    failed(mvm, "the connection", e);
                    queue(alloc::vec![Event::Lost.encode()]);
                } else if !mvm.joined() {
                    // The access point is gone: the daemon starts over.
                    off(mvm);
                }
            }
            Ok(())
        });
        WAKE.wait_until_deadline(|| TX_PENDING.load(Ordering::SeqCst) || ABANDONED.load(Ordering::SeqCst), crate::time::ticks() + 1);
    }
}

/// An open `/dev/wlan`.
struct WlanFile {
    id: u64,
    /// It has sent a request, so what it reads are events.
    daemon: AtomicBool,
    /// How much of the log it has read.
    position: SpinLock<usize>,
}

pub fn open() -> Arc<dyn FileOps> {
    Arc::new(WlanFile { id: NEXT_OWNER.fetch_add(1, Ordering::SeqCst), daemon: AtomicBool::new(false), position: SpinLock::new(0) })
}

impl FileOps for WlanFile {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if self.daemon.load(Ordering::SeqCst) {
            let mut queue = EVENTS.lock();
            let event = queue.front().ok_or(Errno::Again)?;
            if event.len() > buf.len() {
                return Err(Errno::Inval);
            }
            let len = event.len();
            buf[..len].copy_from_slice(event);
            queue.pop_front();
            PENDING.store(queue.len(), Ordering::SeqCst);
            return Ok(len);
        }
        let log = log();
        let mut position = self.position.lock();
        let from = (*position).min(log.len());
        let len = buf.len().min(log.len() - from);
        buf[..len].copy_from_slice(&log.as_bytes()[from..from + len]);
        *position = from + len;
        Ok(len)
    }

    fn write(&self, data: &[u8]) -> Result<usize> {
        control(self, data)?;
        Ok(data.len())
    }

    fn poll(&self, events: u16) -> u16 {
        let readable = !self.daemon.load(Ordering::SeqCst) || PENDING.load(Ordering::SeqCst) != 0;
        events & (abi::poll::OUT | if readable { abi::poll::IN } else { 0 })
    }

    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Char as u32, mode: 0o600, nlink: 1, ..Default::default() })
    }
}

/// Closing may happen under a spin lock, so the task does the work.
impl Drop for WlanFile {
    fn drop(&mut self) {
        if OWNER.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            ABANDONED.store(true, Ordering::SeqCst);
            WAKE.wake_all();
        }
    }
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
    // Not waiting for the card: a scan holds it for seconds.
    if let Some(card) = CARD.try_lock()
        && let Some(mvm) = card.as_ref()
    {
        out += &mvm.describe();
    }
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
