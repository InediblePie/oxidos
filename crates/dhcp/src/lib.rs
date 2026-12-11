#![cfg_attr(not(test), no_std)]
//! A DHCPv4 client (RFC 2131) as a state machine without I/O: the caller feeds it time and the
//! datagrams that arrive on UDP port 68, and carries out the [`Action`]s it returns.
//! `/bin/dhcpcd` is the caller.

extern crate alloc;
use alloc::{vec, vec::Vec};

pub const CLIENT_PORT: u16 = 68;
pub const SERVER_PORT: u16 = 67;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
/// Longest wait between two attempts.
const MAX_BACKOFF_MS: u64 = 32_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub address: [u8; 4],
    pub prefix: u8,
    pub router: Option<[u8; 4]>,
    pub dns: Vec<[u8; 4]>,
    pub server: [u8; 4],
    /// `u32::MAX` = for ever.
    pub lease_secs: u32,
    renew_secs: u32,
    rebind_secs: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Send the datagram to port 67 of `to` (`255.255.255.255` = broadcast).
    Send { to: [u8; 4], packet: Vec<u8> },
    /// Put this configuration on the interface.
    Configure(Lease),
    /// The address is no longer ours.
    Deconfigure,
}

#[derive(Debug)]
enum State {
    Selecting,
    Requesting { address: [u8; 4], server: [u8; 4], tries: u32 },
    Bound { lease: Lease, since: u64 },
    /// Past the renewal time: asking the server that gave the lease, then (after the rebinding
    /// time) anyone.
    Renewing { lease: Lease, since: u64 },
}

pub struct Client {
    mac: [u8; 6],
    xid: u32,
    state: State,
    /// When to send next.
    next: u64,
    backoff: u64,
    started: u64,
}

impl Client {
    pub fn new(mac: [u8; 6], xid: u32, now: u64) -> Client {
        Client { mac, xid, state: State::Selecting, next: now, backoff: 1000, started: now }
    }

    /// The lease in force, if any.
    pub fn lease(&self) -> Option<&Lease> {
        match &self.state {
            State::Bound { lease, .. } | State::Renewing { lease, .. } => Some(lease),
            _ => None,
        }
    }

    /// When [`poll`](Client::poll) has something to do again.
    pub fn deadline(&self) -> u64 {
        match &self.state {
            State::Bound { lease, since } => since.saturating_add(secs_ms(lease.renew_secs)),
            State::Renewing { lease, since } => self.next.min(since.saturating_add(secs_ms(lease.lease_secs))),
            _ => self.next,
        }
    }

    fn restart(&mut self, now: u64) {
        self.state = State::Selecting;
        self.xid = self.xid.wrapping_add(1);
        self.next = now;
        self.backoff = 1000;
        self.started = now;
    }

    fn later(&mut self, now: u64) {
        self.next = now + self.backoff;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF_MS);
    }

    /// Do what is due at `now` (milliseconds).
    pub fn poll(&mut self, now: u64) -> Vec<Action> {
        let broadcast = [255; 4];
        match &mut self.state {
            State::Bound { lease, since } => {
                if now < since.saturating_add(secs_ms(lease.renew_secs)) {
                    return Vec::new();
                }
                self.state = State::Renewing { lease: lease.clone(), since: *since };
                self.xid = self.xid.wrapping_add(1);
                self.next = now;
                self.backoff = 4000;
                self.started = now;
                self.poll(now)
            }
            State::Renewing { lease, since } => {
                if now >= since.saturating_add(secs_ms(lease.lease_secs)) {
                    self.restart(now);
                    let mut actions = vec![Action::Deconfigure];
                    actions.extend(self.poll(now));
                    return actions;
                }
                if now < self.next {
                    return Vec::new();
                }
                let rebinding = now >= since.saturating_add(secs_ms(lease.rebind_secs));
                let to = if rebinding { broadcast } else { lease.server };
                let address = lease.address;
                let packet = self.message(REQUEST, now, address, None, None);
                self.later(now);
                vec![Action::Send { to, packet }]
            }
            State::Selecting => {
                if now < self.next {
                    return Vec::new();
                }
                let packet = self.message(DISCOVER, now, [0; 4], None, None);
                self.later(now);
                vec![Action::Send { to: broadcast, packet }]
            }
            State::Requesting { address, server, tries } => {
                if now < self.next {
                    return Vec::new();
                }
                if *tries >= 4 {
                    self.restart(now);
                    return self.poll(now);
                }
                *tries += 1;
                let (address, server) = (*address, *server);
                let packet = self.message(REQUEST, now, [0; 4], Some(address), Some(server));
                self.later(now);
                vec![Action::Send { to: broadcast, packet }]
            }
        }
    }

    /// A datagram arrived on port 68.
    pub fn receive(&mut self, msg: &[u8], now: u64) -> Vec<Action> {
        let Some(r) = Reply::parse(msg, self.xid, &self.mac) else { return Vec::new() };
        match (&self.state, r.kind) {
            (State::Selecting, OFFER) => {
                let Some(server) = r.server else { return Vec::new() };
                if r.yiaddr == [0; 4] {
                    return Vec::new();
                }
                self.state = State::Requesting { address: r.yiaddr, server, tries: 0 };
                self.next = now;
                self.backoff = 1000;
                self.poll(now)
            }
            (State::Requesting { server, .. }, ACK) => {
                let server = r.server.unwrap_or(*server);
                match r.lease(server) {
                    Some(lease) => {
                        self.state = State::Bound { lease: lease.clone(), since: now };
                        vec![Action::Configure(lease)]
                    }
                    None => Vec::new(),
                }
            }
            (State::Renewing { lease, .. }, ACK) => {
                let old = lease.clone();
                let Some(new) = r.lease(r.server.unwrap_or(old.server)) else { return Vec::new() };
                self.state = State::Bound { lease: new.clone(), since: now };
                let same = (new.address, new.prefix, new.router, &new.dns) == (old.address, old.prefix, old.router, &old.dns);
                if same { Vec::new() } else { vec![Action::Configure(new)] }
            }
            (State::Requesting { .. }, NAK) => {
                self.restart(now);
                self.next = now + 1000;
                Vec::new()
            }
            (State::Renewing { .. }, NAK) => {
                self.restart(now);
                self.next = now + 1000;
                vec![Action::Deconfigure]
            }
            _ => Vec::new(),
        }
    }

    fn message(&self, kind: u8, now: u64, ciaddr: [u8; 4], requested: Option<[u8; 4]>, server: Option<[u8; 4]>) -> Vec<u8> {
        let mut m = vec![0u8; 236];
        m[0] = 1; // request
        m[1] = 1; // Ethernet
        m[2] = 6;
        m[4..8].copy_from_slice(&self.xid.to_be_bytes());
        m[8..10].copy_from_slice(&(now.saturating_sub(self.started) / 1000).min(0xFFFF).to_be_bytes()[6..]);
        if ciaddr == [0; 4] {
            // Without an address we cannot receive unicast: ask for broadcast replies.
            m[10] = 0x80;
        }
        m[12..16].copy_from_slice(&ciaddr);
        m[28..34].copy_from_slice(&self.mac);
        m.extend_from_slice(&MAGIC);
        let opt = |m: &mut Vec<u8>, code: u8, data: &[u8]| {
            m.push(code);
            m.push(data.len() as u8);
            m.extend_from_slice(data);
        };
        opt(&mut m, 53, &[kind]);
        let mut id = [1u8; 7];
        id[1..].copy_from_slice(&self.mac);
        opt(&mut m, 61, &id);
        if let Some(a) = requested {
            opt(&mut m, 50, &a);
        }
        if let Some(s) = server {
            opt(&mut m, 54, &s);
        }
        opt(&mut m, 57, &1472u16.to_be_bytes());
        // Subnet mask, router, DNS, lease, renewal and rebinding times.
        opt(&mut m, 55, &[1, 3, 6, 51, 58, 59]);
        m.push(255);
        m.resize(m.len().max(300), 0); // some servers ignore shorter BOOTP messages
        m
    }
}

fn secs_ms(secs: u32) -> u64 {
    if secs == u32::MAX { u64::MAX / 2 } else { secs as u64 * 1000 }
}

struct Reply {
    kind: u8,
    yiaddr: [u8; 4],
    server: Option<[u8; 4]>,
    mask: Option<[u8; 4]>,
    router: Option<[u8; 4]>,
    dns: Vec<[u8; 4]>,
    lease: Option<u32>,
    renew: Option<u32>,
    rebind: Option<u32>,
}

fn ip(d: &[u8]) -> Option<[u8; 4]> {
    d.get(..4).map(|b| [b[0], b[1], b[2], b[3]])
}

fn secs(d: &[u8]) -> Option<u32> {
    ip(d).map(u32::from_be_bytes)
}

impl Reply {
    fn parse(m: &[u8], xid: u32, mac: &[u8; 6]) -> Option<Reply> {
        if m.len() < 240 || m[0] != 2 || m[4..8] != xid.to_be_bytes() || m[28..34] != *mac || m[236..240] != MAGIC {
            return None;
        }
        let mut r = Reply { kind: 0, yiaddr: ip(&m[16..])?, server: None, mask: None, router: None, dns: Vec::new(), lease: None, renew: None, rebind: None };
        let mut at = 240;
        while let Some(&code) = m.get(at) {
            match code {
                0 => at += 1,
                255 => break,
                _ => {
                    let len = *m.get(at + 1)? as usize;
                    let d = m.get(at + 2..at + 2 + len)?;
                    match code {
                        1 => r.mask = ip(d),
                        3 => r.router = ip(d),
                        6 => r.dns = d.chunks_exact(4).filter_map(ip).collect(),
                        51 => r.lease = secs(d),
                        53 => r.kind = *d.first()?,
                        54 => r.server = ip(d),
                        58 => r.renew = secs(d),
                        59 => r.rebind = secs(d),
                        _ => {}
                    }
                    at += 2 + len;
                }
            }
        }
        Some(r)
    }

    fn lease(&self, server: [u8; 4]) -> Option<Lease> {
        if self.yiaddr == [0; 4] {
            return None;
        }
        let prefix = match self.mask {
            Some(m) => u32::from_be_bytes(m).leading_ones() as u8,
            None => 24,
        };
        let lease_secs = self.lease.unwrap_or(3600).max(30);
        // Defaults of RFC 2131: renew at half the lease, rebind at 7/8; nonsense is replaced.
        let renew_secs = self.renew.filter(|&t| t > 0 && t < lease_secs).unwrap_or(lease_secs / 2);
        let rebind_secs = self.rebind.filter(|&t| t >= renew_secs && t < lease_secs).unwrap_or(lease_secs / 8 * 7).max(renew_secs);
        Some(Lease { address: self.yiaddr, prefix, router: self.router, dns: self.dns.clone(), server, lease_secs, renew_secs, rebind_secs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const SERVER: [u8; 4] = [10, 0, 2, 2];
    const OURS: [u8; 4] = [10, 0, 2, 15];

    fn reply(to: &[u8], kind: u8, extra: &[(u8, &[u8])]) -> Vec<u8> {
        let mut m = to[..240].to_vec();
        m[0] = 2;
        m[16..20].copy_from_slice(&OURS);
        m.extend_from_slice(&[53, 1, kind, 54, 4]);
        m.extend_from_slice(&SERVER);
        for (code, data) in extra {
            m.push(*code);
            m.push(data.len() as u8);
            m.extend_from_slice(data);
        }
        m.push(255);
        m
    }

    fn sent(a: &[Action]) -> (&[u8], [u8; 4]) {
        match a {
            [.., Action::Send { to, packet }] => (packet, *to),
            _ => panic!("expected a send: {a:?}"),
        }
    }

    fn option(m: &[u8], code: u8) -> Option<&[u8]> {
        let mut at = 240;
        while m[at] != 255 {
            let len = m[at + 1] as usize;
            if m[at] == code {
                return Some(&m[at + 2..at + 2 + len]);
            }
            at += 2 + len;
        }
        None
    }

    fn bound(lease_secs: u32) -> Client {
        let mut c = Client::new(MAC, 7, 0);
        let discover = c.poll(0);
        let (d, to) = sent(&discover);
        assert_eq!((to, option(d, 53), d[10]), ([255; 4], Some(&[DISCOVER][..]), 0x80));
        let request = c.receive(&reply(d, OFFER, &[]), 10);
        let (r, _) = sent(&request);
        assert_eq!(option(r, 50), Some(&OURS[..]));
        assert_eq!(option(r, 54), Some(&SERVER[..]));
        let t = lease_secs.to_be_bytes();
        let done = c.receive(&reply(r, ACK, &[(1, &[255, 255, 255, 0]), (3, &SERVER), (6, &[10, 0, 2, 3]), (51, &t)]), 20);
        match &done[..] {
            [Action::Configure(l)] => assert_eq!((l.address, l.prefix, l.router, &l.dns[..]), (OURS, 24, Some(SERVER), &[[10, 0, 2, 3]][..])),
            other => panic!("{other:?}"),
        }
        c
    }

    #[test]
    fn obtains_a_lease_and_renews_it_from_the_server() {
        let mut c = bound(100);
        assert_eq!(c.deadline(), 20 + 50_000);
        assert!(c.poll(40_000).is_empty());
        let renew = c.poll(50_020);
        let (r, to) = sent(&renew);
        assert_eq!((to, &r[12..16], r[10], option(r, 50), option(r, 54)), (SERVER, &OURS[..], 0, None, None));
        // Unchanged lease: nothing to reconfigure, and the timer starts over.
        let t = 100u32.to_be_bytes();
        assert!(c.receive(&reply(r, ACK, &[(1, &[255, 255, 255, 0]), (3, &SERVER), (6, &[10, 0, 2, 3]), (51, &t)]), 51_000).is_empty());
        assert_eq!(c.deadline(), 51_000 + 50_000);
    }

    #[test]
    fn rebinds_by_broadcast_and_expires() {
        let mut c = bound(100);
        sent(&c.poll(50_020));
        let (_, to) = {
            let a = c.poll(90_000);
            let (p, to) = sent(&a);
            (p.to_vec(), to)
        };
        assert_eq!(to, [255; 4]);
        let gone = c.poll(100_020);
        assert_eq!(gone[0], Action::Deconfigure);
        assert_eq!(option(sent(&gone).0, 53), Some(&[DISCOVER][..]));
        assert!(c.lease().is_none());
    }

    #[test]
    fn retries_with_backoff_and_ignores_strangers() {
        let mut c = Client::new(MAC, 1, 0);
        let first = c.poll(0);
        let (d, _) = sent(&first);
        assert!(c.poll(999).is_empty());
        assert_eq!(c.deadline(), 1000);
        sent(&c.poll(1000));
        assert_eq!(c.deadline(), 3000);
        let mut other = reply(d, OFFER, &[]);
        other[4] ^= 1;
        assert!(c.receive(&other, 1100).is_empty());
        assert!(c.receive(&reply(d, ACK, &[]), 1100).is_empty(), "an ACK nobody asked for");
        assert!(c.receive(&[0; 10], 1100).is_empty());
    }

    #[test]
    fn nak_starts_over() {
        let mut c = bound(100);
        let renew = c.poll(50_020);
        let (r, _) = sent(&renew);
        assert_eq!(c.receive(&reply(r, NAK, &[]), 51_000), [Action::Deconfigure]);
        assert_eq!(option(sent(&c.poll(52_000)).0, 53), Some(&[DISCOVER][..]));
    }
}
