//! The one device `smoltcp` sees: the Ethernet controller (if any) or the Wi-Fi card
//! (`crate::wlan`), whichever carries the traffic, plus a loopback path.
//!
//! `smoltcp` has no loopback of its own, so the interface carries `127.0.0.1` next to the wired
//! address and this layer turns frames the stack addresses to itself back into input.

use core::sync::atomic::{AtomicU64, Ordering};
use super::Nic;
use alloc::{boxed::Box, collections::VecDeque, vec::Vec};
use smoltcp::phy::{Checksum, Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

pub const MAX_FRAME: usize = 1514;
const RX_BUF: usize = 2048;
/// Frames waiting to be looped back; more are dropped (TCP retransmits).
const LOOP_FRAMES: usize = 256;
/// The MAC of a machine without a network controller (locally administered).
const NO_NIC_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

/// Bytes of frames received from and sent on the wire or air (`/sys/iostat`).
pub static RX_BYTES: AtomicU64 = AtomicU64::new(0);
pub static TX_BYTES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Default)]
pub struct Counters {
    pub rx_packets: u64,
    pub rx_errors: u64,
    pub tx_packets: u64,
    pub tx_dropped: u64,
    /// Received frames addressed to our MAC, and DHCP server replies among all received.
    pub rx_for_us: u64,
    pub dhcp_replies: u64,
    /// ARP replies to our address: proof that what we send gets out.
    pub arp_replies: u64,
}

pub struct Phy {
    pub nic: Option<Box<dyn Nic>>,
    pub mac: [u8; 6],
    /// Frames go over Wi-Fi, not the cable.
    pub air: bool,
    /// The configured address of the interface (all zero = none).
    pub address: [u8; 4],
    pub counters: Counters,
    looped: VecDeque<Vec<u8>>,
    /// Received frames are copied out first so that a reply can be built (and sent through the
    /// same device) while the request is still being read.
    rx: Box<[u8; RX_BUF]>,
}

fn is_loopback(ip: &[u8]) -> bool {
    ip[0] == 127
}

/// An ARP request or reply for IPv4 over Ethernet: (operation, sender IP, target IP).
fn arp(frame: &[u8]) -> Option<(u8, [u8; 4], [u8; 4])> {
    if frame.len() < 42 || frame[12..14] != [0x08, 0x06] {
        return None;
    }
    Some((frame[21], frame[28..32].try_into().ok()?, frame[38..42].try_into().ok()?))
}

/// The ARP reply "`ip` is at `mac`", addressed to ourselves.
fn arp_reply(mac: [u8; 6], ip: [u8; 4], to_ip: [u8; 4]) -> Vec<u8> {
    let mut f = Vec::with_capacity(42);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 2]);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&ip);
    f.extend_from_slice(&mac);
    f.extend_from_slice(&to_ip);
    f
}

/// Offset of the UDP header if `frame` is an IPv4 datagram from the DHCP server to the client port.
fn dhcp_reply(frame: &[u8]) -> Option<usize> {
    if frame.get(12..14) != Some(&[0x08, 0x00]) || frame.get(23) != Some(&17) {
        return None;
    }
    let udp = 14 + 4 * (frame[14] & 0x0F) as usize;
    (frame.get(udp..udp + 4) == Some(&[0, 67, 0, 68]) && frame.len() >= udp + 8).then_some(udp)
}

fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum: u32 = header.chunks(2).map(|w| u16::from_be_bytes([w[0], *w.get(1).unwrap_or(&0)]) as u32).sum();
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// A frame from the wire may not claim to be loopback traffic: the interface owns `127.0.0.1`,
/// so it would otherwise reach services that listen only locally.
fn forged_loopback(frame: &[u8]) -> bool {
    if let Some((_, from, to)) = arp(frame) {
        return is_loopback(&from) || is_loopback(&to);
    }
    frame.get(12..14) == Some(&[0x08, 0x00]) && frame.len() >= 34 && (is_loopback(&frame[26..30]) || is_loopback(&frame[30..34]))
}

/// While the interface has no address, `smoltcp` drops unicast datagrams. A DHCP server may
/// unicast its offer to the address it is offering, so turn such a reply into a broadcast one.
fn accept_unicast_offer(frame: &mut [u8]) {
    let Some(udp) = dhcp_reply(frame) else { return };
    if frame[30..34] == [255; 4] {
        return;
    }
    frame[30..34].fill(255);
    frame[24..26].fill(0);
    let sum = ipv4_checksum(&frame[14..udp]);
    frame[24..26].copy_from_slice(&sum.to_be_bytes());
    frame[udp + 6..udp + 8].fill(0); // "no UDP checksum", allowed for IPv4
}

impl Phy {
    pub fn new(nic: Option<Box<dyn Nic>>) -> Phy {
        let mac = nic.as_ref().map_or(NO_NIC_MAC, |n| n.mac());
        Phy { nic, mac, air: false, address: [0; 4], counters: Counters::default(), looped: VecDeque::new(), rx: Box::new([0; RX_BUF]) }
    }

    /// Ask who has `target` (the gateway), on the wire.
    pub fn probe(&mut self, target: [u8; 4]) {
        if self.address == [0; 4] {
            return;
        }
        let mut f = [0u8; 60];
        f[..6].fill(0xFF);
        f[6..12].copy_from_slice(&self.mac);
        f[12..22].copy_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
        f[22..28].copy_from_slice(&self.mac);
        f[28..32].copy_from_slice(&self.address);
        f[38..42].copy_from_slice(&target);
        if self.nic.as_mut().is_some_and(|n| n.transmit(&f)) {
            self.counters.tx_packets += 1;
        }
    }

    pub fn loop_pending(&self) -> bool {
        !self.looped.is_empty()
    }

    /// Whether a received frame is waiting in the card that carries the traffic.
    pub fn rx_pending(&self) -> bool {
        if self.air { crate::wlan::rx_pending() } else { self.nic.as_ref().is_some_and(|n| n.rx_pending()) }
    }

    /// Drop the frames to ourselves (our address on the link is changing).
    pub fn forget_looped(&mut self) {
        self.looped.clear();
    }

    /// Put our own addresses in the neighbour cache, so that talking to ourselves needs no ARP
    /// exchange (`smoltcp` sends at most one ARP request a second).
    pub fn prime_neighbours(&mut self) {
        for ip in [[127, 0, 0, 1], self.address] {
            if ip != [0; 4] && self.looped.len() < LOOP_FRAMES {
                self.looped.push_back(arp_reply(self.mac, ip, ip));
            }
        }
    }

    /// Fetch the next frame into `rx`; returns its length.
    fn next_frame(&mut self) -> Option<usize> {
        if let Some(f) = self.looped.pop_front() {
            let n = f.len().min(RX_BUF);
            self.rx[..n].copy_from_slice(&f[..n]);
            return Some(n);
        }
        // While Wi-Fi carries the traffic the cable's frames are not ours, but they are taken
        // out so that its ring does not stay full.
        if let Some(nic) = self.nic.as_mut().filter(|_| self.air) {
            for _ in 0..64 {
                if nic.receive(&mut self.rx[..]).is_none() {
                    break;
                }
            }
        }
        loop {
            let len = if self.air {
                crate::wlan::receive(&mut self.rx[..])?
            } else {
                match self.nic.as_mut()?.receive(&mut self.rx[..])? {
                    Ok(len) => len,
                    Err(()) => {
                        self.counters.rx_errors += 1;
                        continue;
                    }
                }
            };
            let frame = &mut self.rx[..len];
            self.counters.rx_packets += 1;
            RX_BYTES.fetch_add(len as u64, Ordering::Relaxed);
            self.counters.rx_for_us += frame.starts_with(&self.mac) as u64;
            self.counters.dhcp_replies += dhcp_reply(frame).is_some() as u64;
            let answered = arp(frame).is_some_and(|(op, _, to)| op == 2 && to == self.address && to != [0; 4]);
            self.counters.arp_replies += (answered && frame.starts_with(&self.mac)) as u64;
            if forged_loopback(frame) {
                continue;
            }
            if self.address == [0; 4] {
                accept_unicast_offer(frame);
            }
            return Some(len);
        }
    }
}

pub struct Rx<'a>(&'a [u8]);

/// The transmit side, as separate borrows: a reply is built while the received frame (another
/// field of `Phy`) is still borrowed.
pub struct Tx<'a> {
    mac: [u8; 6],
    address: [u8; 4],
    air: bool,
    nic: &'a mut Option<Box<dyn Nic>>,
    looped: &'a mut VecDeque<Vec<u8>>,
    counters: &'a mut Counters,
}

impl Tx<'_> {
    fn is_local(&self, ip: [u8; 4]) -> bool {
        ip == [127, 0, 0, 1] || (ip != [0; 4] && ip == self.address)
    }

    /// Route a frame the stack wants to send: back to ourselves, or to the wire.
    fn send(&mut self, frame: &[u8]) {
        let looped = if frame.len() >= 14 && frame[..6] == self.mac {
            Some(frame.to_vec())
        } else {
            arp(frame).filter(|a| a.0 == 1 && self.is_local(a.2)).map(|(_, from, to)| arp_reply(self.mac, to, from))
        };
        if let Some(f) = looped {
            if self.looped.len() < LOOP_FRAMES {
                self.looped.push_back(f);
            }
        } else {
            let sent = if self.air { Some(crate::wlan::transmit(frame)) } else { self.nic.as_mut().map(|n| n.transmit(frame)) };
            match sent {
                Some(true) => {
                    TX_BYTES.fetch_add(frame.len() as u64, Ordering::Relaxed);
                    self.counters.tx_packets += 1;
                }
                Some(false) => self.counters.tx_dropped += 1,
                None => {}
            }
        }
    }
}

impl RxToken for Rx<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(mut self, len: usize, f: F) -> R {
        let mut frame = [0u8; MAX_FRAME];
        let len = len.min(MAX_FRAME);
        let r = f(&mut frame[..len]);
        self.send(&frame[..len]);
        r
    }
}

impl Device for Phy {
    type RxToken<'a> = Rx<'a>;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Rx<'_>, Tx<'_>)> {
        let len = self.next_frame()?;
        let tx = Tx { mac: self.mac, address: self.address, air: self.air, nic: &mut self.nic, looped: &mut self.looped, counters: &mut self.counters };
        Some((Rx(&self.rx[..len]), tx))
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        // A full hardware ring only holds back what goes to the wire, but the stack cannot say
        // which this frame will be: wait for room (it empties within microseconds).
        let full = if self.air { !crate::wlan::tx_ready() } else { self.nic.as_ref().is_some_and(|n| !n.tx_ready()) };
        if full {
            return None;
        }
        Some(Tx { mac: self.mac, address: self.address, air: self.air, nic: &mut self.nic, looped: &mut self.looped, counters: &mut self.counters })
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
