//! Networking (ADR 0018): one Ethernet interface, `smoltcp` for ARP/IPv4/ICMP/DHCP.
//!
//! The `net` kernel task owns the stack's progress: it polls the NIC (no interrupts yet) every
//! tick, or at once while frames are queued. Everything else goes through [`STACK`], a sleeping
//! mutex, and `/sys/net` reads a snapshot the task publishes. There are no sockets for userland
//! yet. `nonet` on the kernel command line disables the whole thing.

mod e1000e;

use crate::pci;
use crate::sync::{Mutex, SpinLock};
use alloc::{boxed::Box, string::String, vec, vec::Vec};
use core::fmt::Write;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Checksum, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dhcpv4, icmp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, Icmpv4Packet, Icmpv4Repr, IpAddress, IpCidr, Ipv4Address, Ipv4Cidr};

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
    fn rx_pending(&self) -> bool;
    /// Take the next received frame: `None` if there is none, `Err` if it was bad and dropped.
    fn receive(&mut self, out: &mut [u8]) -> Option<Result<usize, ()>>;
    fn tx_ready(&self) -> bool;
    /// Queue a frame; false if it could not be.
    fn transmit(&mut self, frame: &[u8]) -> bool;
    /// Stop all DMA (power-off, reboot).
    fn stop(&mut self);
}

const MAX_FRAME: usize = 1514;
const RX_BUF: usize = 2048;

#[derive(Clone, Copy, Default)]
struct Counters {
    rx_packets: u64,
    rx_errors: u64,
    tx_packets: u64,
    tx_dropped: u64,
    /// Received frames addressed to our MAC, and DHCP server replies among all received.
    rx_for_us: u64,
    dhcp_replies: u64,
}

/// The NIC as `smoltcp` sees it. Received frames are copied out first so that a reply can be
/// built (and sent through the same NIC) while the request is still being read.
struct Phy {
    nic: Box<dyn Nic>,
    rx: Box<[u8; RX_BUF]>,
    counters: Counters,
}

struct Rx<'a>(&'a [u8]);
struct Tx<'a> {
    nic: &'a mut dyn Nic,
    counters: &'a mut Counters,
}

impl RxToken for Rx<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = [0u8; MAX_FRAME];
        let len = len.min(MAX_FRAME);
        let r = f(&mut frame[..len]);
        if self.nic.transmit(&frame[..len]) {
            self.counters.tx_packets += 1;
        } else {
            self.counters.tx_dropped += 1;
        }
        r
    }
}

/// An IPv4 UDP datagram from the DHCP server port to the client port?
fn is_dhcp_reply(frame: &[u8]) -> bool {
    if frame.get(12..14) != Some(&[0x08, 0x00]) || frame.get(23) != Some(&17) {
        return false;
    }
    let udp = 14 + 4 * (frame[14] & 0x0F) as usize;
    frame.get(udp..udp + 4) == Some(&[0, 67, 0, 68])
}

impl Device for Phy {
    type RxToken<'a> = Rx<'a>;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Rx<'_>, Tx<'_>)> {
        loop {
            match self.nic.receive(&mut self.rx[..])? {
                Ok(len) => {
                    self.counters.rx_packets += 1;
                    let frame = &self.rx[..len];
                    self.counters.rx_for_us += frame.starts_with(&self.nic.mac()) as u64;
                    self.counters.dhcp_replies += is_dhcp_reply(frame) as u64;
                    return Some((Rx(&self.rx[..len]), Tx { nic: &mut *self.nic, counters: &mut self.counters }));
                }
                Err(()) => self.counters.rx_errors += 1,
            }
        }
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        if !self.nic.tx_ready() {
            return None;
        }
        Some(Tx { nic: &mut *self.nic, counters: &mut self.counters })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = MAX_FRAME;
        c.max_burst_size = Some(16);
        c.checksum.ipv4 = Checksum::Both;
        c
    }
}

/// An IPv4 configuration obtained by DHCP.
#[derive(Clone, Copy)]
pub struct Lease {
    pub address: Ipv4Cidr,
    pub gateway: Option<Ipv4Address>,
    pub dns: Option<Ipv4Address>,
}

/// What the `net` task last saw.
#[derive(Clone, Copy)]
pub struct Status {
    pub link: Option<LinkState>,
    pub lease: Option<Lease>,
    counters: Counters,
}

struct Stack {
    phy: Phy,
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp: SocketHandle,
    #[cfg_attr(not(any(feature = "selftest", feature = "hwtest")), allow(dead_code))]
    icmp: SocketHandle,
}

static STACK: Mutex<Option<Stack>> = Mutex::new(None);
static STATUS: SpinLock<Option<Status>> = SpinLock::new(None);
/// The driver's identification, fixed after `init`.
static INFO: SpinLock<String> = SpinLock::new(String::new());

/// The last transmit diagnosis, shown in `/sys/net`.
static DIAGNOSIS: SpinLock<String> = SpinLock::new(String::new());

/// Identifier of our echo requests.
const PING_IDENT: u16 = 0x5254;

fn now() -> Instant {
    Instant::from_millis(crate::time::uptime_ms() as i64)
}

fn mac_text(m: [u8; 6]) -> String {
    alloc::format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

/// Bring up the first supported Ethernet controller and start the `net` task.
pub fn init(devs: &[pci::Device]) {
    if crate::boot::has_flag("nonet") {
        info!("net: disabled by the kernel command line (nonet)");
        return;
    }
    let Some(nic) = e1000e::probe(devs) else {
        info!("net: no supported ethernet controller");
        return;
    };
    let mac = nic.mac();
    let describe = nic.describe();
    info!("net: {} mac {}", describe.trim_end().replace('\n', ", "), mac_text(mac));
    *INFO.lock() = alloc::format!("{describe}mac {}\n", mac_text(mac));

    let mut phy = Phy { nic: Box::new(nic), rx: Box::new([0; RX_BUF]), counters: Counters::default() };
    let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    // Seeds DHCP transaction ids and the like; not a security-grade source.
    // SAFETY: RDTSC exists on every x86-64 CPU and only reads a counter.
    config.random_seed = unsafe { core::arch::x86_64::_rdtsc() } ^ u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0]);
    let iface = Interface::new(config, &mut phy, now());
    let mut sockets = SocketSet::new(Vec::new());
    let dhcp = sockets.add(dhcpv4::Socket::new());
    let buffer = || icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 4], vec![0u8; 1024]);
    let mut ping = icmp::Socket::new(buffer(), buffer());
    ping.bind(icmp::Endpoint::Ident(PING_IDENT)).expect("a fresh socket binds");
    let icmp = sockets.add(ping);

    *STATUS.lock() = Some(Status { link: None, lease: None, counters: Counters::default() });
    *STACK.lock() = Some(Stack { phy, iface, sockets, dhcp, icmp });
    crate::sched::spawn("net", run);
}

fn run() {
    loop {
        let more = {
            let mut guard = STACK.lock();
            let Some(stack) = guard.as_mut() else { return };
            stack.step();
            stack.phy.nic.rx_pending()
        };
        if more {
            crate::sched::yield_now();
        } else {
            crate::sched::sleep_ticks(1);
        }
    }
}

impl Stack {
    fn step(&mut self) {
        let link = self.phy.nic.link();
        let (old_link, mut lease) = STATUS.lock().map_or((None, None), |s| (s.link, s.lease));
        if link.is_some() && link != old_link {
            self.phy.nic.link_up();
        }
        if link.is_some() != old_link.is_some() {
            match link {
                Some(l) => info!("net: link up, {} Mbit/s {} duplex", l.mbps, if l.full_duplex { "full" } else { "half" }),
                None => info!("net: link down"),
            }
            // Ask again at once when the cable returns; forget the address when it leaves (it may
            // be plugged into a different network next).
            self.sockets.get_mut::<dhcpv4::Socket>(self.dhcp).reset();
            self.deconfigure();
            lease = None;
        }

        self.iface.poll(now(), &mut self.phy, &mut self.sockets);

        match self.sockets.get_mut::<dhcpv4::Socket>(self.dhcp).poll() {
            Some(dhcpv4::Event::Configured(c)) => {
                let new = Lease { address: c.address, gateway: c.router, dns: c.dns_servers.first().copied() };
                self.deconfigure();
                self.iface.update_ip_addrs(|a| {
                    let _ = a.push(IpCidr::Ipv4(new.address));
                });
                if let Some(g) = new.gateway {
                    let _ = self.iface.routes_mut().add_default_ipv4_route(g);
                }
                if lease.map(|l| l.address) != Some(new.address) {
                    let or_none = |a: Option<Ipv4Address>| a.map_or_else(|| String::from("none"), |a| alloc::format!("{a}"));
                    info!("net: dhcp lease {} gateway {} dns {}", new.address, or_none(new.gateway), or_none(new.dns));
                }
                lease = Some(new);
            }
            Some(dhcpv4::Event::Deconfigured) => {
                if lease.take().is_some() {
                    info!("net: dhcp lease lost");
                }
                self.deconfigure();
            }
            None => {}
        }
        *STATUS.lock() = Some(Status { link, lease, counters: self.phy.counters });
    }

    fn deconfigure(&mut self) {
        self.iface.update_ip_addrs(|a| a.clear());
        self.iface.routes_mut().remove_default_ipv4_route();
    }
}

/// The interface state, or `None` without a usable controller.
pub fn status() -> Option<Status> {
    *STATUS.lock()
}

/// Send one ICMP echo request and wait for the reply: the round-trip time in microseconds, or
/// `None` on timeout or without an address. One caller at a time (boot-time tests).
#[cfg_attr(not(any(feature = "selftest", feature = "hwtest")), allow(dead_code))]
pub fn ping(target: Ipv4Address, timeout_ms: u64) -> Option<u64> {
    use core::sync::atomic::{AtomicU16, Ordering};
    static SEQ: AtomicU16 = AtomicU16::new(0);
    let seq_no = SEQ.fetch_add(1, Ordering::Relaxed);
    let data = [0x5Au8; 32];
    let request = Icmpv4Repr::EchoRequest { ident: PING_IDENT, seq_no, data: &data };
    let start = crate::time::monotonic_ns();
    {
        let mut guard = STACK.lock();
        let stack = guard.as_mut()?;
        stack.iface.ipv4_addr()?;
        let socket = stack.sockets.get_mut::<icmp::Socket>(stack.icmp);
        let buf = socket.send(request.buffer_len(), IpAddress::Ipv4(target)).ok()?;
        request.emit(&mut Icmpv4Packet::new_unchecked(buf), &Default::default());
        stack.step();
    }
    while crate::time::monotonic_ns() - start < timeout_ms * 1_000_000 {
        crate::sched::yield_now();
        let mut guard = STACK.lock();
        let stack = guard.as_mut()?;
        stack.step();
        let socket = stack.sockets.get_mut::<icmp::Socket>(stack.icmp);
        while let Ok((packet, from)) = socket.recv() {
            let Ok(packet) = Icmpv4Packet::new_checked(packet) else { continue };
            if let Ok(Icmpv4Repr::EchoReply { seq_no: s, .. }) = Icmpv4Repr::parse(&packet, &Default::default()) {
                if s == seq_no && from == IpAddress::Ipv4(target) {
                    return Some((crate::time::monotonic_ns() - start) / 1000);
                }
            }
        }
    }
    None
}

/// Run the driver's transmit diagnosis (boot-time tests), then start the interface afresh.
#[cfg(any(feature = "selftest", feature = "hwtest"))]
pub fn diagnose() -> Option<String> {
    let mut text = String::new();
    {
        let mut guard = STACK.lock();
        let stack = guard.as_mut()?;
        stack.phy.nic.diagnose(&mut |line| {
            text.push_str(&line);
            text.push('\n');
        });
        stack.sockets.get_mut::<dhcpv4::Socket>(stack.dhcp).reset();
        stack.deconfigure();
        *STATUS.lock() = Some(Status { link: None, lease: None, counters: stack.phy.counters });
    }
    *DIAGNOSIS.lock() = text.clone();
    Some(text)
}

/// `/sys/net`.
pub fn report() -> String {
    let Some(s) = status() else { return String::from("no ethernet controller\n") };
    let mut out = INFO.lock().clone();
    match s.link {
        Some(l) => {
            let _ = writeln!(out, "link up {} {}", l.mbps, if l.full_duplex { "full" } else { "half" });
        }
        None => out.push_str("link down\n"),
    }
    match s.lease {
        Some(l) => {
            let _ = writeln!(out, "ipv4 {}", l.address);
            if let Some(g) = l.gateway {
                let _ = writeln!(out, "gateway {g}");
            }
            if let Some(d) = l.dns {
                let _ = writeln!(out, "dns {d}");
            }
        }
        None => out.push_str("ipv4 none\n"),
    }
    if let Some(stack) = STACK.lock().as_mut() {
        let _ = writeln!(out, "registers {}", stack.phy.nic.registers());
        out.push_str(&stack.phy.nic.statistics());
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
        stack.phy.nic.stop();
    }
    *STATUS.lock() = None;
}
