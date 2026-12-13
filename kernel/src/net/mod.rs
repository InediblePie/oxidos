//! Networking (ADR 0018, ADR 0019): one interface plus loopback, `smoltcp` for
//! ARP/IPv4/ICMP/UDP/TCP, and sockets for userland ([`socket`]).
//!
//! The `net` kernel task owns the stack's progress: it runs when the NIC interrupts (MSI) and at
//! least once a tick, which covers the stack's timers and a card whose interrupts do not arrive
//! (`nomsi` on the command line polls only). Socket calls drive the stack themselves too, so
//! loopback traffic does not wait for a tick. Everything goes through [`STACK`], a sleeping
//! mutex, and `/sys/net` reads a snapshot the stack publishes. The address of the wired
//! interface comes from userland (`netif_config`; `/bin/dhcpcd` is the DHCP client).
//! `nonet` on the kernel command line leaves the controller alone (loopback still works).
//!
//! The one interface is the cable while its link is up, and otherwise Wi-Fi once that is
//! connected (ADR 0023). Moving between them changes the interface's address on the link and
//! drops its IP address, which the DHCP client then asks for anew.

mod e1000e;
mod phy;
mod socket;
pub mod syscalls;

pub use socket::SocketFile;

use crate::pci;
use crate::sync::{Mutex, SpinLock, WaitQueue};
use abi::Errno;
use alloc::{boxed::Box, string::String, vec::Vec};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use linkguard::{Action, Guard, Timing};
use phy::{Counters, Phy};
use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address, Ipv4Cidr};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkState {
    pub mbps: u32,
    pub full_duplex: bool,
}

/// What an Ethernet driver provides. Frames exclude the CRC.
pub trait Nic: Send {
    /// `driver`, `device` and similar lines for `/sys/net`.
    fn describe(&self) -> String;
    /// Raw state for bug reports from real machines.
    fn registers(&self) -> String;
    /// What the hardware itself counted (as opposed to what was handed to it), and the state of
    /// the transmit queue.
    fn statistics(&mut self) -> String;
    /// Frames are not getting out: try other ways of setting the controller up, keep the first
    /// that transmits, and describe each attempt. Takes tens of seconds.
    #[cfg_attr(not(any(feature = "selftest", feature = "hwtest")), allow(dead_code))]
    fn diagnose(&mut self, line: &mut dyn FnMut(String));
    fn mac(&self) -> [u8; 6];
    fn link(&self) -> Option<LinkState>;
    /// The link has just come up (or changed): apply what depends on it.
    fn link_up(&mut self);
    /// Reset the controller and PHY and set them up again, for gigabit or the proven way.
    fn restart(&mut self, gigabit: bool) -> Result<(), &'static str>;
    /// Whether the current setup is one that has to prove itself.
    fn on_trial(&self) -> bool;
    /// Whether a transmit queue under trial has stopped moving.
    fn stalled(&mut self, now_ms: u64) -> bool;
    /// Read or write a register for `/dev/netctl`: what happened, and whether anything changed.
    fn debug(&mut self, words: &[&str]) -> Result<(String, bool), &'static str>;
    /// Signal received frames and link changes by message-signalled interrupt to `vector` on
    /// that CPU. False if the controller cannot.
    fn enable_interrupts(&mut self, apic_id: u32, vector: u8) -> bool;
    /// Before sleeping: acknowledge what was signalled and ask to hear about what comes next.
    fn rearm_interrupts(&mut self);
    fn rx_pending(&self) -> bool;
    /// Take the next received frame: `None` if there is none, `Err` if it was bad and dropped.
    fn receive(&mut self, out: &mut [u8]) -> Option<Result<usize, ()>>;
    fn tx_ready(&self) -> bool;
    /// Queue a frame; false if it could not be.
    fn transmit(&mut self, frame: &[u8]) -> bool;
    /// Stop all DMA (power-off, reboot).
    fn stop(&mut self);
}

/// What `/sys/net` and `netif_info` say of a Wi-Fi link: the rate of the frames sent is fixed
/// by the card among the legacy ones, up to this.
const WIFI_LINK: LinkState = LinkState { mbps: 54, full_duplex: false };

/// The configuration of the interface.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Address {
    pub address: Ipv4Cidr,
    pub gateway: Option<Ipv4Address>,
}

/// What the stack last saw.
#[derive(Clone, Copy)]
pub struct Status {
    pub link: Option<LinkState>,
    pub config: Option<Address>,
    counters: Counters,
    /// Our address on Wi-Fi, while that carries the traffic.
    air: Option<[u8; 6]>,
}

pub struct Stack {
    phy: Phy,
    iface: Interface,
    sockets: SocketSet<'static>,
    table: socket::Table,
    /// The link of whatever carries the traffic, and the cable's own.
    link: Option<LinkState>,
    cable: Option<LinkState>,
    /// Use Wi-Fi although the cable works, until this uptime (`/dev/netctl`).
    air_until: Option<u64>,
    config: Option<Address>,
    /// When our own addresses were last put in the neighbour cache (entries expire).
    primed_ms: u64,
    /// A link setup on trial, and whether an address has been configured since it began.
    guard: Option<Guard>,
    leased: bool,
}

/// The controller's interrupt.
const VECTOR: u8 = 0x30;
static IRQ_ENABLED: AtomicBool = AtomicBool::new(false);
/// An interrupt has arrived since the `net` task last looked.
static IRQ_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static IRQ_WAIT: WaitQueue = WaitQueue::new();

/// Interrupt context. A message-signalled interrupt needs no acknowledging at the device to
/// stay quiet, so no register is touched here: the task does that.
fn interrupt(_: &mut crate::idt::TrapFrame) {
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    IRQ_PENDING.store(true, Ordering::Release);
    IRQ_WAIT.wake_all();
}

static STACK: Mutex<Option<Stack>> = Mutex::new(None);
static STATUS: SpinLock<Option<Status>> = SpinLock::new(None);
/// The driver's identification, fixed after `init` (empty without a controller).
static INFO: SpinLock<String> = SpinLock::new(String::new());

/// What happened to the link setup and what `/dev/netctl` answered, newest last.
static LOG: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
const LOG_LINES: usize = 40;

fn note(line: String) {
    info!("net: {line}");
    let mut log = LOG.lock();
    if log.len() == LOG_LINES {
        log.remove(0);
    }
    log.push(alloc::format!("[{}s] {line}", crate::time::uptime_ms() / 1000));
}

/// The last lines about the link setup (`/dev/netctl`, `/sys/net`).
pub fn log() -> String {
    LOG.lock().iter().flat_map(|l| [l.as_str(), "\n"]).collect()
}

/// The last transmit diagnosis, shown in `/sys/net`.
static DIAGNOSIS: SpinLock<String> = SpinLock::new(String::new());

fn now() -> Instant {
    Instant::from_millis(crate::time::uptime_ms() as i64)
}

fn mac_text(m: [u8; 6]) -> String {
    alloc::format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

/// Set up the stack (with the first supported Ethernet controller, if any) and start the `net`
/// task.
pub fn init(devs: &[pci::Device]) {
    let nic: Option<Box<dyn Nic>> = if crate::boot::has_flag("nonet") {
        info!("net: controllers disabled by the kernel command line (nonet)");
        None
    } else {
        match e1000e::probe(devs) {
            Some(nic) => Some(Box::new(nic)),
            None => {
                info!("net: no supported ethernet controller");
                None
            }
        }
    };
    let present = nic.is_some() || crate::wlan::present();
    let mut nic = nic;
    if let Some(nic) = &mut nic {
        crate::idt::register(VECTOR, interrupt);
        let boot_cpu = crate::percpu::cpu(0).map_or_else(crate::apic::lapic_id, |c| c.lapic_id);
        let enabled = !crate::boot::has_flag("nomsi") && nic.enable_interrupts(boot_cpu, VECTOR);
        IRQ_ENABLED.store(enabled, Ordering::Relaxed);
        let describe = nic.describe();
        let mac = mac_text(nic.mac());
        info!("net: {} mac {mac}, {}", describe.trim_end().replace('\n', ", "), if enabled { "MSI" } else { "polled" });
        *INFO.lock() = alloc::format!("{describe}mac {mac}\n");
    }

    let mut phy = Phy::new(nic);
    let mac = phy.mac;
    let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    // Seeds TCP sequence numbers, ports and the like: from the CSPRNG (ADR 0022).
    config.random_seed = crate::entropy::u64();
    let iface = Interface::new(config, &mut phy, now());
    let mut stack = Stack {
        phy,
        iface,
        sockets: SocketSet::new(Vec::new()),
        table: Default::default(),
        link: None,
        cable: None,
        air_until: None,
        config: None,
        primed_ms: 0,
        guard: None,
        leased: false,
    };
    stack.apply(None);
    if stack.phy.nic.as_ref().is_some_and(|n| n.on_trial()) {
        stack.start_guard(linkguard::TIMING);
    }

    if present {
        *STATUS.lock() = Some(Status { link: None, config: None, counters: Counters::default(), air: None });
    }
    *STACK.lock() = Some(stack);
    crate::sched::spawn("net", run);
}

/// Something has arrived for the stack, or its link has changed, without the wired
/// controller's interrupt.
pub fn kick() {
    IRQ_PENDING.store(true, Ordering::Release);
    IRQ_WAIT.wake_all();
}

fn run() {
    loop {
        IRQ_PENDING.store(false, Ordering::SeqCst);
        let more = {
            let mut guard = STACK.lock();
            let Some(stack) = guard.as_mut() else { return };
            stack.step();
            stack.rearm_if_idle()
        };
        if more {
            crate::sched::yield_now();
        } else {
            IRQ_WAIT.wait_until_deadline(|| IRQ_PENDING.load(Ordering::Acquire), crate::time::ticks() + 1);
        }
    }
}

impl Stack {
    fn work_queued(&self) -> bool {
        self.phy.loop_pending() || self.phy.rx_pending()
    }

    /// If nothing is queued, ask for the next interrupt. Returns whether there is work after all
    /// (a frame may have arrived before the card was asked).
    fn rearm_if_idle(&mut self) -> bool {
        if self.work_queued() {
            return true;
        }
        if let Some(nic) = self.phy.nic.as_mut().filter(|_| IRQ_ENABLED.load(Ordering::Relaxed)) {
            nic.rearm_interrupts();
        }
        self.work_queued()
    }

    fn step(&mut self) {
        self.watch_link();
        self.watch_setup();
        self.close_pending();
        let now_ms = crate::time::uptime_ms();
        if now_ms - self.primed_ms >= 20_000 {
            self.primed_ms = now_ms;
            self.phy.prime_neighbours();
        }
        // Each round may queue frames to ourselves; a bound keeps a busy loopback connection
        // from holding the stack.
        for _ in 0..32 {
            self.iface.poll(now(), &mut self.phy, &mut self.sockets);
            if !self.phy.loop_pending() {
                break;
            }
        }
        self.reap_sockets();
        self.refresh_sockets();
        if self.has_interface() {
            let air = self.phy.air.then_some(self.phy.mac);
            *STATUS.lock() = Some(Status { link: self.link, config: self.config, counters: self.phy.counters, air });
        }
    }

    fn has_interface(&self) -> bool {
        self.phy.nic.is_some() || crate::wlan::present()
    }

    fn start_guard(&mut self, timing: Timing) {
        self.guard = Some(Guard::new(crate::time::uptime_ms(), timing));
        self.leased = false;
    }

    /// Judge a link setup that is on trial, and go back to the proven one if it fails.
    fn watch_setup(&mut self) {
        // The trial is of the cable's setup.
        if self.phy.air {
            return;
        }
        let now = crate::time::uptime_ms();
        let Some(nic) = self.phy.nic.as_mut() else { return };
        if nic.stalled(now) {
            self.give_up("the transmit queue is stuck");
            return;
        }
        let Some(guard) = self.guard.as_mut() else { return };
        let gateway = self.config.and_then(|c| c.gateway);
        let c = self.phy.counters;
        let input = linkguard::Input {
            now,
            link: self.link.is_some(),
            sent: c.tx_packets + c.tx_dropped,
            replies: c.arp_replies,
            gateway: gateway.is_some(),
            leased: self.leased,
        };
        match guard.poll(input) {
            Action::Wait => {}
            Action::Probe => {
                if let Some(g) = gateway {
                    self.phy.probe(g.octets());
                }
            }
            Action::Confirm => {
                self.guard = None;
                let speed = self.link.map_or(0, |l| l.mbps);
                note(alloc::format!("setup confirmed at {speed} Mbit/s"));
            }
            Action::GiveUp(why) => self.give_up(why.text()),
        }
    }

    /// Record what the card looked like, then set it up the way that is known to work.
    fn give_up(&mut self, why: &str) {
        self.guard = None;
        let Some(nic) = self.phy.nic.as_mut() else { return };
        let speed = self.link.map_or(0, |l| l.mbps);
        note(alloc::format!("gave up the new setup ({why}); link {speed}"));
        let state = alloc::format!("{}\n{}", nic.registers(), nic.statistics());
        for line in state.lines() {
            note(alloc::format!("  {line}"));
        }
        self.set_up_again(false);
    }

    fn set_up_again(&mut self, gigabit: bool) {
        let Some(nic) = self.phy.nic.as_mut() else { return };
        if let Err(why) = nic.restart(gigabit).or_else(|_| nic.restart(gigabit)) {
            note(alloc::format!("restarting the controller failed: {why}"));
        }
        // Whatever comes up now is a new link.
        self.cable = None;
        if !self.phy.air {
            self.link = None;
        }
    }

    fn watch_link(&mut self) {
        let cable = self.phy.nic.as_mut().and_then(|n| n.link());
        if cable != self.cable {
            if let Some(nic) = self.phy.nic.as_mut().filter(|_| cable.is_some()) {
                nic.link_up();
            }
            if cable.is_some() != self.cable.is_some() {
                match cable {
                    Some(l) => info!("net: link up, {} Mbit/s {} duplex", l.mbps, if l.full_duplex { "full" } else { "half" }),
                    None => info!("net: link down"),
                }
            }
            self.cable = cable;
        }
        if self.air_until.is_some_and(|t| crate::time::uptime_ms() >= t) {
            self.air_until = None;
        }
        let air = crate::wlan::link().filter(|_| self.cable.is_none() || self.air_until.is_some());
        let mac = air.unwrap_or_else(|| self.phy.nic.as_ref().map_or(self.phy.mac, |n| n.mac()));
        if air.is_some() != self.phy.air || mac != self.phy.mac {
            self.switch(air.is_some(), mac);
        }
        self.link = if self.phy.air { Some(WIFI_LINK) } else { self.cable };
    }

    /// Move the interface to the cable or to Wi-Fi: a different address on a link that may
    /// lead elsewhere, so nothing learned on the old one holds.
    fn switch(&mut self, air: bool, mac: [u8; 6]) {
        (self.phy.air, self.phy.mac) = (air, mac);
        self.phy.forget_looped();
        self.iface.set_hardware_addr(HardwareAddress::Ethernet(EthernetAddress(mac)));
        self.apply(None);
        // The cable's trial starts over: nothing could be judged meanwhile.
        if !air && self.guard.is_some() {
            self.start_guard(linkguard::TIMING);
        }
        info!("net: now on {}", if air { "Wi-Fi" } else { "the cable" });
    }

    /// Give the interface its addresses and default route. The outside address comes first: it is
    /// the source of choice for anything that is not loopback.
    fn apply(&mut self, config: Option<Address>) {
        self.iface.update_ip_addrs(|a| {
            a.clear();
            if let Some(c) = config {
                let _ = a.push(IpCidr::Ipv4(c.address));
            }
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(Ipv4Address::LOCALHOST), 8));
        });
        let routes = self.iface.routes_mut();
        routes.remove_default_ipv4_route();
        if let Some(g) = config.and_then(|c| c.gateway) {
            let _ = routes.add_default_ipv4_route(g);
        }
        self.config = config;
        self.phy.address = config.map_or([0; 4], |c| c.address.address().octets());
        // `update_ip_addrs` emptied the neighbour cache.
        self.primed_ms = crate::time::uptime_ms();
        self.phy.prime_neighbours();
    }
}

/// `netif_config`: set or (with an all-zero address) remove the interface's address.
pub fn configure(c: abi::NetConfig) -> Result<(), Errno> {
    let address = Ipv4Address::from(c.addr);
    let gateway = Ipv4Address::from(c.gateway);
    let usable = |a: Ipv4Address| !(a.is_loopback() || a.is_multicast() || a.is_broadcast());
    let new = if address.is_unspecified() {
        None
    } else {
        if !usable(address) || !usable(gateway) || !(1..=32).contains(&c.prefix) {
            return Err(Errno::Inval);
        }
        Some(Address { address: Ipv4Cidr::new(address, c.prefix), gateway: (!gateway.is_unspecified()).then_some(gateway) })
    };
    let mut guard = STACK.lock();
    let stack = guard.as_mut().ok_or(Errno::NetUnreach)?;
    if !stack.has_interface() {
        return Err(Errno::NoEnt);
    }
    stack.leased |= new.is_some() && !stack.phy.air;
    if new != stack.config {
        match new {
            Some(a) => info!("net: address {} gateway {}", a.address, a.gateway.map_or_else(|| String::from("none"), |g| alloc::format!("{g}"))),
            None => info!("net: address removed"),
        }
        stack.apply(new);
    }
    stack.step();
    Ok(())
}

/// `/dev/netctl` (root): try link setups and registers on a running machine. Whatever changes
/// something is on trial, and undone by a reset if the gateway stops answering.
///
/// `gigabit` | `safe` | `renegotiate` | `phy PAGE REG [VALUE]` | `mac OFFSET [VALUE]`, and
/// `use wifi SECONDS` | `use auto`: move to a connected Wi-Fi although the cable works, for a
/// limited time, so that a session over the cable cannot lock itself out.
pub fn control(command: &str) -> Result<(), Errno> {
    control_timed(command, linkguard::TIMING)
}

pub fn control_timed(command: &str, timing: Timing) -> Result<(), Errno> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut guard = STACK.lock();
    let stack = guard.as_mut().ok_or(Errno::NetUnreach)?;
    match words[..] {
        ["use", "auto"] => {
            stack.air_until = None;
            stack.step();
            return Ok(());
        }
        ["use", "wifi", seconds] => {
            let seconds: u64 = seconds.parse().ok().filter(|s| (1..=3600).contains(s)).ok_or(Errno::Inval)?;
            if crate::wlan::link().is_none() {
                note("Wi-Fi is not connected".into());
                return Err(Errno::NetUnreach);
            }
            stack.air_until = Some(crate::time::uptime_ms() + seconds * 1000);
            note(alloc::format!("using Wi-Fi for {seconds} s"));
            stack.step();
            return Ok(());
        }
        _ => {}
    }
    let nic = stack.phy.nic.as_mut().ok_or(Errno::NoEnt)?;
    match words[..] {
        [] => return Ok(()),
        ["gigabit"] => {
            note("trying the gigabit setup".into());
            stack.set_up_again(true);
            stack.start_guard(timing);
        }
        ["safe"] => {
            note("back to the safe setup".into());
            stack.guard = None;
            stack.set_up_again(false);
        }
        _ => match nic.debug(&words) {
            Ok((result, changed)) => {
                note(result);
                if changed {
                    stack.start_guard(timing);
                }
            }
            Err(why) => {
                note(alloc::format!("{command:?}: {why}"));
                return Err(Errno::Inval);
            }
        },
    }
    Ok(())
}

/// `netif_info`.
pub fn info() -> abi::NetInfo {
    let guard = STACK.lock();
    let Some(stack) = guard.as_ref().filter(|s| s.has_interface()) else { return Default::default() };
    let c = stack.config;
    abi::NetInfo {
        present: 1,
        link_mbps: stack.link.map_or(0, |l| l.mbps),
        mac: stack.phy.mac,
        prefix: c.map_or(0, |c| c.address.prefix_len()),
        _pad: 0,
        addr: c.map_or([0; 4], |c| c.address.address().octets()),
        gateway: c.and_then(|c| c.gateway).map_or([0; 4], |g| g.octets()),
    }
}

/// The interface state, or `None` without a usable controller.
pub fn status() -> Option<Status> {
    *STATUS.lock()
}

/// Send one ICMP echo request and wait for the reply: the round-trip time in microseconds, or
/// `None` on timeout or without an address (boot-time tests).
#[cfg_attr(not(any(feature = "selftest", feature = "hwtest")), allow(dead_code))]
pub fn ping(target: Ipv4Address, timeout_ms: u64) -> Option<u64> {
    let socket = SocketFile::new(abi::sock::PING, 0).ok()?;
    socket.set_option(abi::sock::OPT_RCVTIMEO_MS, timeout_ms).ok()?;
    let start = crate::time::monotonic_ns();
    socket.send_to(&[0x5A; 32], Some((target, 1)), false).ok()?;
    let mut reply = [0u8; 64];
    socket.recv_from(&mut reply, 0).ok()?;
    Some((crate::time::monotonic_ns() - start) / 1000)
}

/// Run the driver's transmit diagnosis (boot-time tests).
#[cfg(any(feature = "selftest", feature = "hwtest"))]
pub fn diagnose() -> Option<String> {
    let mut text = String::new();
    {
        let mut guard = STACK.lock();
        let stack = guard.as_mut()?;
        // The diagnosis sets the card up in its own ways: nothing is on trial any more.
        stack.guard = None;
        let nic = stack.phy.nic.as_mut()?;
        nic.diagnose(&mut |line| {
            text.push_str(&line);
            text.push('\n');
        });
    }
    *DIAGNOSIS.lock() = text.clone();
    Some(text)
}

/// (received, sent) bytes on the wire or air since boot.
pub fn byte_counts() -> (u64, u64) {
    (phy::RX_BYTES.load(Ordering::Relaxed), phy::TX_BYTES.load(Ordering::Relaxed))
}

/// `/sys/net`.
pub fn report() -> String {
    let Some(s) = status() else { return String::from("no ethernet controller\n") };
    let mut out = INFO.lock().clone();
    if let Some(mac) = s.air {
        let _ = writeln!(out, "using wifi mac {}", mac_text(mac));
    }
    match s.link {
        Some(l) => {
            let _ = writeln!(out, "link up {} {}", l.mbps, if l.full_duplex { "full" } else { "half" });
        }
        None => out.push_str("link down\n"),
    }
    match s.config {
        Some(c) => {
            let _ = writeln!(out, "ipv4 {}", c.address);
            if let Some(g) = c.gateway {
                let _ = writeln!(out, "gateway {g}");
            }
        }
        None => out.push_str("ipv4 none\n"),
    }
    if let Some(nic) = STACK.lock().as_mut().and_then(|s| s.phy.nic.as_mut()) {
        if IRQ_ENABLED.load(Ordering::Relaxed) {
            let _ = writeln!(out, "interrupts msi {}", IRQ_COUNT.load(Ordering::Relaxed));
        } else {
            out.push_str("interrupts none (polled)\n");
        }
        let _ = writeln!(out, "registers {}", nic.registers());
        out.push_str(&nic.statistics());
    }
    let log = log();
    if !log.is_empty() {
        let _ = write!(out, "log:\n{log}");
    }
    let c = s.counters;
    let diagnosis = DIAGNOSIS.lock().clone();
    if !diagnosis.is_empty() {
        let _ = write!(out, "diagnosis:\n{diagnosis}");
    }
    let _ = writeln!(out, "rx_packets {} for_us {} errors {}\ntx_packets {} dropped {}\ndhcp_replies {}", c.rx_packets, c.rx_for_us, c.rx_errors, c.tx_packets, c.tx_dropped, c.dhcp_replies);
    out
}

/// Stop the controller before power-off or reboot, so that it no longer writes to memory.
pub fn shutdown() {
    if let Some(mut stack) = STACK.lock().take() {
        if let Some(nic) = stack.phy.nic.as_mut() {
            nic.stop();
        }
    }
    *STATUS.lock() = None;
}
