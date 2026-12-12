//! Sockets (ADR 0019): UDP, TCP and ICMP echo over `smoltcp`, as open files.
//!
//! An open socket ([`SocketFile`]) holds only an id and its readiness bits. Everything about the
//! protocol lives in the [`Table`] inside the network stack, behind the stack's sleeping mutex.
//! After the stack has made progress, `refresh_sockets` recomputes every socket's bits and wakes
//! the waiters, so `poll` (which runs with interrupts off) only reads an atomic.

use super::{STACK, Stack};
use crate::sync::{IrqLock, WaitQueue, WaitResult};
use crate::vfs::{FileOps, POLL_WQ};
use abi::{Errno, FileKind, Stat, open, poll, sock};
use alloc::{collections::BTreeMap, collections::VecDeque, sync::Arc, vec, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use smoltcp::iface::{SocketHandle, SocketSet};
use smoltcp::socket::{AnySocket, icmp, tcp, udp};
use smoltcp::time::Duration;
use smoltcp::wire::{Icmpv4Packet, Icmpv4Repr, IpAddress, IpEndpoint, IpListenEndpoint, Ipv4Address};

type Result<T> = core::result::Result<T, Errno>;
/// Address and port.
pub type Endpoint = (Ipv4Address, u16);

const ANY: Ipv4Address = Ipv4Address::UNSPECIFIED;
const LOCALHOST: Ipv4Address = Ipv4Address::LOCALHOST;
/// Protocol sockets (a listener counts once per queued connection). With the buffer sizes below
/// this bounds what sockets can take from the kernel heap to about 12 MiB.
const MAX_SOCKETS: usize = 128;
const TCP_BUFFER: usize = 32 * 1024;
/// Receive and send buffers while [`TCP_EXTRA_BUDGET`] lasts. The receive buffer is the window the
/// peer may have in flight, so it bounds throughput to its size per round trip: large for
/// connections we make (downloads, possibly from far away), smaller for those that listeners
/// take (each listener holds several).
const CONNECT_BUFFERS: (usize, usize) = (256 * 1024, 64 * 1024);
const LISTEN_BUFFERS: (usize, usize) = (64 * 1024, TCP_BUFFER);
/// Heap that all sockets together may use beyond [`TCP_BUFFER`] per direction.
const TCP_EXTRA_BUDGET: usize = 4 << 20;
const MAX_BACKLOG: usize = 8;
const FIRST_EPHEMERAL: u16 = 49152;
const CONNECT_TIMEOUT_MS: u64 = 20_000;
/// A peer that acknowledges nothing for this long is gone.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// A half-open connection in a listener's queue is dropped after this long.
const HALF_OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a closed socket may take to deliver what it still holds.
const LINGER_MS: u64 = 30_000;
/// A datagram that could not be sent for this long (no ARP answer) is discarded, so that it does
/// not hold up the ones behind it.
const STALE_MS: u64 = 3_000;

pub struct Shared {
    ready: AtomicU16,
    wq: WaitQueue,
}

impl Shared {
    fn new() -> Arc<Shared> {
        Arc::new(Shared { ready: AtomicU16::new(0), wq: WaitQueue::new() })
    }
}

#[derive(Default)]
struct Stream {
    handle: Option<SocketHandle>,
    /// Set while `connect` is in progress: when to give up.
    connecting: Option<u64>,
    /// Established, and no reset reported yet.
    connected: bool,
    /// The peer closed its half in order (so `Closed` does not mean "reset").
    fin_seen: bool,
    read_shut: bool,
}

struct Datagram {
    handle: SocketHandle,
    /// When the send queue last became non-empty.
    queued_at: u64,
}

enum Proto {
    /// A TCP socket that is neither listening nor connected.
    Tcp,
    Listen { queue: Vec<SocketHandle>, backlog: usize },
    Stream(Stream),
    Udp(Datagram),
    Ping { d: Datagram, ident: u16, replies: VecDeque<(Endpoint, Vec<u8>)> },
}

struct Entry {
    shared: Arc<Shared>,
    proto: Proto,
    /// The bound address (all zero = any) and port (0 = not bound yet).
    local: Endpoint,
    /// Whether `local.1` is reserved by this socket (accepted connections share their listener's).
    owns_port: bool,
    peer: Option<Endpoint>,
    error: Option<Errno>,
    ttl: Option<u8>,
    nodelay: bool,
    broadcast: bool,
}

impl Entry {
    fn new(shared: Arc<Shared>, proto: Proto) -> Entry {
        Entry { shared, proto, local: (ANY, 0), owns_port: false, peer: None, error: None, ttl: None, nodelay: false, broadcast: false }
    }

    fn is_tcp(&self) -> bool {
        matches!(self.proto, Proto::Tcp | Proto::Listen { .. } | Proto::Stream(_))
    }
}

/// A closed socket that still has something to say (a TCP FIN, a datagram waiting for ARP).
struct Dying {
    handle: SocketHandle,
    tcp: bool,
    port: u16,
    deadline: u64,
}

#[derive(Default)]
pub struct Table {
    entries: BTreeMap<u32, Entry>,
    dying: Vec<Dying>,
    next_port: u16,
    next_ident: u16,
}

/// Sockets whose last handle was closed. Closing may happen under a spin lock, so it cannot take
/// the stack's mutex: the stack collects these on its next step.
static CLOSING: IrqLock<Vec<u32>> = IrqLock::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn now() -> u64 {
    crate::time::uptime_ms()
}

fn v4(a: IpAddress) -> Ipv4Address {
    match a {
        IpAddress::Ipv4(a) => a,
    }
}

fn from_ip(e: IpEndpoint) -> Endpoint {
    (v4(e.addr), e.port)
}

fn listen_endpoint((addr, port): Endpoint) -> IpListenEndpoint {
    IpListenEndpoint { addr: (addr != ANY).then_some(IpAddress::Ipv4(addr)), port }
}

fn tcp_socket(sockets: &SocketSet, (rx, tx): (usize, usize)) -> tcp::Socket<'static> {
    let used: usize = sockets
        .iter()
        .filter_map(|(_, s)| <tcp::Socket as AnySocket>::downcast(s))
        .map(|s| s.recv_capacity().saturating_sub(TCP_BUFFER) + s.send_capacity().saturating_sub(TCP_BUFFER))
        .sum();
    let fits = used + (rx - TCP_BUFFER) + (tx - TCP_BUFFER) <= TCP_EXTRA_BUDGET;
    let (rx, tx) = if fits { (rx, tx) } else { (TCP_BUFFER, TCP_BUFFER) };
    let buffer = |size| tcp::SocketBuffer::new(vec![0u8; size]);
    let mut s = tcp::Socket::new(buffer(rx), buffer(tx));
    s.set_ack_delay(None);
    s
}

impl Stack {
    /// May one more protocol socket be made? Closed ones still draining give way.
    fn make_room(&mut self, wanted: usize) -> Result<()> {
        while self.sockets.iter().count() + wanted > MAX_SOCKETS {
            if self.table.dying.is_empty() {
                return Err(Errno::NoMem);
            }
            let d = self.table.dying.remove(0);
            self.sockets.remove(d.handle);
        }
        Ok(())
    }

    fn add_listener(&mut self, local: Endpoint, ttl: Option<u8>) -> Result<SocketHandle> {
        self.make_room(1)?;
        let mut s = tcp_socket(&self.sockets, LISTEN_BUFFERS);
        s.set_hop_limit(ttl);
        s.set_timeout(Some(HALF_OPEN_TIMEOUT));
        s.listen(listen_endpoint(local)).map_err(|_| Errno::Inval)?;
        Ok(self.sockets.add(s))
    }

    fn insert(&mut self, id: u32, kind: u64, shared: Arc<Shared>) -> Result<()> {
        let proto = match kind {
            sock::STREAM => Proto::Tcp,
            sock::DGRAM => {
                self.make_room(1)?;
                let buffer = |n, bytes| udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; n], vec![0u8; bytes]);
                let handle = self.sockets.add(udp::Socket::new(buffer(32, 32 * 1024), buffer(16, 16 * 1024)));
                Proto::Udp(Datagram { handle, queued_at: 0 })
            }
            sock::PING => {
                self.make_room(1)?;
                let buffer = || icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 8], vec![0u8; 4096]);
                let mut s = icmp::Socket::new(buffer(), buffer());
                // An identifier no other ping socket uses.
                let ident = loop {
                    self.table.next_ident = self.table.next_ident.wrapping_add(1);
                    let i = 0x5254u16.wrapping_add(self.table.next_ident);
                    if !self.table.entries.values().any(|e| matches!(e.proto, Proto::Ping { ident, .. } if ident == i)) {
                        break i;
                    }
                };
                s.bind(icmp::Endpoint::Ident(ident)).map_err(|_| Errno::Inval)?;
                let handle = self.sockets.add(s);
                Proto::Ping { d: Datagram { handle, queued_at: 0 }, ident, replies: VecDeque::new() }
            }
            _ => return Err(Errno::Inval),
        };
        self.table.entries.insert(id, Entry::new(shared, proto));
        self.refresh_sockets();
        Ok(())
    }

    fn entry(&mut self, id: u32) -> Result<&mut Entry> {
        self.table.entries.get_mut(&id).ok_or(Errno::BadF)
    }

    fn is_own(&self, a: Ipv4Address) -> bool {
        a == LOCALHOST || self.config.is_some_and(|c| c.address.address() == a)
    }

    /// Can anything be sent to `dst` at all?
    fn reachable(&self, dst: Ipv4Address) -> bool {
        if dst.is_loopback() {
            return dst == LOCALHOST;
        }
        if dst.is_unspecified() || dst.is_multicast() {
            return false;
        }
        dst.is_broadcast() || self.config.is_some_and(|c| c.address.contains_addr(&dst) || c.gateway.is_some())
    }

    fn port_taken(&self, tcp: bool, port: u16, addr: Ipv4Address) -> bool {
        self.table.entries.values().any(|e| {
            let same_proto = if tcp { e.is_tcp() } else { matches!(e.proto, Proto::Udp(_)) };
            same_proto && e.owns_port && e.local.1 == port && (e.local.0 == ANY || addr == ANY || e.local.0 == addr)
        })
    }

    fn ephemeral(&mut self, tcp: bool) -> Result<u16> {
        let span = u16::MAX - FIRST_EPHEMERAL;
        if self.table.next_port == 0 {
            self.table.next_port = (crate::entropy::u64() % span as u64) as u16;
        }
        for _ in 0..span {
            self.table.next_port = (self.table.next_port + 1) % span;
            let port = FIRST_EPHEMERAL + self.table.next_port;
            if !self.port_taken(tcp, port, ANY) {
                return Ok(port);
            }
        }
        Err(Errno::AddrInUse)
    }

    fn bind(&mut self, id: u32, mut at: Endpoint) -> Result<()> {
        let e = self.entry(id)?;
        let tcp = e.is_tcp();
        if e.local.1 != 0 || matches!(e.proto, Proto::Ping { .. } | Proto::Listen { .. } | Proto::Stream(_)) {
            return Err(Errno::Inval);
        }
        if at.0 != ANY && !self.is_own(at.0) {
            return Err(Errno::AddrNotAvail);
        }
        if at.1 == 0 {
            at.1 = self.ephemeral(tcp)?;
        } else if self.port_taken(tcp, at.1, at.0) {
            return Err(Errno::AddrInUse);
        }
        // A socket still draining on this port would swallow what arrives for the new one.
        if !tcp {
            let sockets = &mut self.sockets;
            self.table.dying.retain(|d| {
                let stale = !d.tcp && d.port == at.1;
                if stale {
                    sockets.remove(d.handle);
                }
                !stale
            });
        }
        let e = self.entry(id)?;
        e.local = at;
        e.owns_port = true;
        if let Proto::Udp(d) = &e.proto {
            let handle = d.handle;
            self.sockets.get_mut::<udp::Socket>(handle).bind(listen_endpoint(at)).map_err(|_| Errno::Inval)?;
        }
        Ok(())
    }

    /// Give the socket a local port if it has none.
    fn bind_default(&mut self, id: u32) -> Result<()> {
        let e = self.entry(id)?;
        if e.local.1 == 0 && !matches!(e.proto, Proto::Ping { .. }) {
            let addr = e.local.0;
            return self.bind(id, (addr, 0));
        }
        Ok(())
    }

    /// Start connecting (TCP), or set the default destination (UDP, ping).
    fn connect(&mut self, id: u32, to: Endpoint) -> Result<()> {
        let e = self.entry(id)?;
        match &e.proto {
            Proto::Listen { .. } => return Err(Errno::OpNotSupp),
            Proto::Stream(s) => return Err(if s.connecting.is_some() { Errno::Already } else { Errno::IsConn }),
            Proto::Udp(_) | Proto::Ping { .. } => {
                if to.0.is_broadcast() && !e.broadcast {
                    return Err(Errno::Acces);
                }
                if !self.reachable(to.0) {
                    return Err(Errno::NetUnreach);
                }
                self.bind_default(id)?;
                self.entry(id)?.peer = Some(to);
                return Ok(());
            }
            Proto::Tcp => {}
        }
        if to.1 == 0 || to.0.is_broadcast() {
            return Err(Errno::Inval);
        }
        if !self.reachable(to.0) {
            return Err(Errno::NetUnreach);
        }
        self.bind_default(id)?;
        self.make_room(1)?;
        let e = self.entry(id)?;
        let (local, ttl, nodelay) = (e.local, e.ttl, e.nodelay);
        let mut s = tcp_socket(&self.sockets, CONNECT_BUFFERS);
        s.set_hop_limit(ttl);
        s.set_nagle_enabled(!nodelay);
        let remote = IpEndpoint::new(IpAddress::Ipv4(to.0), to.1);
        s.connect(self.iface.context(), remote, listen_endpoint(local)).map_err(|_| Errno::Inval)?;
        let handle = self.sockets.add(s);
        let e = self.entry(id)?;
        e.error = None;
        e.peer = Some(to);
        e.proto = Proto::Stream(Stream { handle: Some(handle), connecting: Some(now() + CONNECT_TIMEOUT_MS), ..Stream::default() });
        Ok(())
    }

    /// `Ok(Some)` once a `connect` has succeeded, `Err` once it has failed.
    fn connected(&mut self, id: u32) -> Result<Option<()>> {
        let e = self.entry(id)?;
        match &e.proto {
            Proto::Stream(s) if s.connecting.is_some() => Ok(None),
            Proto::Stream(s) if s.connected => Ok(Some(())),
            _ => {
                let err = e.error.take().unwrap_or(Errno::ConnAborted);
                // Back to a fresh socket, so the program may try again.
                if let Proto::Stream(Stream { handle: Some(h), .. }) = core::mem::replace(&mut e.proto, Proto::Tcp) {
                    e.peer = None;
                    self.sockets.remove(h);
                }
                Err(err)
            }
        }
    }

    fn listen(&mut self, id: u32, backlog: usize) -> Result<()> {
        let backlog = backlog.clamp(1, MAX_BACKLOG);
        match &mut self.entry(id)?.proto {
            Proto::Listen { backlog: b, .. } => {
                *b = backlog;
                return Ok(());
            }
            Proto::Tcp => {}
            Proto::Stream(_) => return Err(Errno::IsConn),
            _ => return Err(Errno::OpNotSupp),
        }
        self.bind_default(id)?;
        let e = self.entry(id)?;
        let (local, ttl) = (e.local, e.ttl);
        // One now (so an error is reported); `refresh_sockets` keeps the queue full.
        let first = self.add_listener(local, ttl)?;
        self.entry(id)?.proto = Proto::Listen { queue: vec![first], backlog };
        self.refresh_sockets();
        Ok(())
    }

    /// Take a finished connection off a listener's queue, as the socket `new_id`.
    fn accept(&mut self, id: u32, new_id: u32, shared: &Arc<Shared>) -> Result<Option<Endpoint>> {
        let sockets = &mut self.sockets;
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        let (local, nodelay) = (e.local, e.nodelay);
        let Proto::Listen { queue, .. } = &mut e.proto else { return Err(Errno::Inval) };
        let ready = queue.iter().position(|&h| matches!(sockets.get::<tcp::Socket>(h).state(), tcp::State::Established | tcp::State::CloseWait));
        let Some(i) = ready else { return Ok(None) };
        let handle = queue.remove(i);
        let s = sockets.get_mut::<tcp::Socket>(handle);
        s.set_timeout(None);
        s.set_nagle_enabled(!nodelay);
        let peer = s.remote_endpoint().map_or((ANY, 0), from_ip);
        let local = s.local_endpoint().map_or(local, from_ip);
        let stream = Stream { handle: Some(handle), connected: true, ..Stream::default() };
        let mut entry = Entry::new(shared.clone(), Proto::Stream(stream));
        (entry.local, entry.peer, entry.nodelay) = (local, Some(peer), nodelay);
        self.table.entries.insert(new_id, entry);
        self.refresh_sockets();
        Ok(Some(peer))
    }

    /// Send what fits; `Ok(None)` = no room right now.
    fn send(&mut self, id: u32, data: &[u8], to: Option<Endpoint>) -> Result<Option<usize>> {
        let e = self.entry(id)?;
        match &mut e.proto {
            Proto::Listen { .. } => return Err(Errno::NotConn),
            Proto::Tcp => return Err(e.error.take().unwrap_or(Errno::NotConn)),
            Proto::Stream(stream) => {
                if stream.connecting.is_some() {
                    return Ok(None);
                }
                if let Some(err) = e.error.take() {
                    return Err(err);
                }
                let handle = stream.handle.ok_or(Errno::NotConn)?;
                let s = self.sockets.get_mut::<tcp::Socket>(handle);
                if !s.may_send() {
                    return Err(Errno::Pipe);
                }
                let n = s.send_slice(data).map_err(|_| Errno::Pipe)?;
                return Ok((n > 0 || data.is_empty()).then_some(n));
            }
            _ => {}
        }
        let (peer, broadcast, ttl) = (e.peer, e.broadcast, e.ttl);
        let ping = matches!(e.proto, Proto::Ping { .. });
        let mut to = to.or(peer).ok_or(Errno::DestAddrReq)?;
        // A ping's `port` is the sequence number, which is not part of the connected address.
        if ping && to.1 == 0 {
            to.1 = peer.map_or(0, |p| p.1);
        }
        if data.len() > sock::MAX_DATAGRAM {
            return Err(Errno::MsgSize);
        }
        let all_hosts = to.0.is_broadcast() || self.config.is_some_and(|c| c.address.broadcast() == Some(to.0));
        if all_hosts && !broadcast {
            return Err(Errno::Acces);
        }
        if !self.reachable(to.0) {
            return Err(Errno::NetUnreach);
        }
        if !ping && to.1 == 0 {
            return Err(Errno::Inval);
        }
        self.bind_default(id)?;
        // Before an address is configured a broadcast (DHCP) comes from 0.0.0.0.
        let source = to.0.is_broadcast().then(|| self.config.map_or(ANY, |c| c.address.address()));
        let t = now();
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        let local = e.local;
        match &mut e.proto {
            Proto::Udp(d) => {
                let s = self.sockets.get_mut::<udp::Socket>(d.handle);
                if s.send_queue() > 0 && t - d.queued_at > STALE_MS {
                    s.close(); // drops both buffers
                    s.bind(listen_endpoint(local)).map_err(|_| Errno::Inval)?;
                }
                if s.send_queue() == 0 {
                    d.queued_at = t;
                }
                s.set_hop_limit(ttl);
                let mut meta = udp::UdpMetadata::from(IpEndpoint::new(IpAddress::Ipv4(to.0), to.1));
                meta.local_address = source.map(IpAddress::Ipv4);
                match s.send_slice(data, meta) {
                    Ok(()) => Ok(Some(data.len())),
                    Err(udp::SendError::BufferFull) => Ok(None),
                    Err(udp::SendError::Unaddressable) => Err(Errno::NetUnreach),
                }
            }
            Proto::Ping { d, ident, .. } => {
                let request = Icmpv4Repr::EchoRequest { ident: *ident, seq_no: to.1, data };
                let s = self.sockets.get_mut::<icmp::Socket>(d.handle);
                if s.send_queue() > 0 && t - d.queued_at > STALE_MS {
                    *s = {
                        let buffer = || icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 8], vec![0u8; 4096]);
                        let mut fresh = icmp::Socket::new(buffer(), buffer());
                        fresh.bind(icmp::Endpoint::Ident(*ident)).map_err(|_| Errno::Inval)?;
                        fresh
                    };
                }
                if s.send_queue() == 0 {
                    d.queued_at = t;
                }
                s.set_hop_limit(ttl);
                match s.send(request.buffer_len(), IpAddress::Ipv4(to.0)) {
                    Ok(buf) => {
                        request.emit(&mut Icmpv4Packet::new_unchecked(buf), &Default::default());
                        Ok(Some(data.len()))
                    }
                    Err(icmp::SendError::BufferFull) => Ok(None),
                    Err(icmp::SendError::Unaddressable) => Err(Errno::NetUnreach),
                }
            }
            _ => Err(Errno::Inval),
        }
    }

    /// Receive into `out`; `Ok(None)` = nothing there yet.
    fn recv(&mut self, id: u32, out: &mut [u8], peek: bool) -> Result<Option<(usize, Endpoint)>> {
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        let peer = e.peer.unwrap_or((ANY, 0));
        match &mut e.proto {
            Proto::Listen { .. } => Err(Errno::NotConn),
            Proto::Tcp => Err(e.error.take().unwrap_or(Errno::NotConn)),
            Proto::Stream(stream) => {
                if stream.connecting.is_some() {
                    return Ok(None);
                }
                if stream.read_shut || out.is_empty() {
                    return Ok(Some((0, peer)));
                }
                let handle = stream.handle.ok_or(Errno::NotConn)?;
                let s = self.sockets.get_mut::<tcp::Socket>(handle);
                if s.can_recv() {
                    let n = if peek { s.peek_slice(out) } else { s.recv_slice(out) };
                    return n.map(|n| Some((n, peer))).map_err(|_| Errno::ConnReset);
                }
                if let Some(err) = e.error.take() {
                    return Err(err);
                }
                Ok((!s.may_recv()).then_some((0, peer)))
            }
            Proto::Udp(d) => {
                let s = self.sockets.get_mut::<udp::Socket>(d.handle);
                let got = if peek { s.peek().map(|(data, meta)| (data, *meta)) } else { s.recv() };
                Ok(got.ok().map(|(data, meta)| {
                    let n = data.len().min(out.len());
                    out[..n].copy_from_slice(&data[..n]);
                    (n, from_ip(meta.endpoint))
                }))
            }
            Proto::Ping { replies, .. } => {
                let got = replies.front().map(|(from, data)| {
                    let n = data.len().min(out.len());
                    out[..n].copy_from_slice(&data[..n]);
                    (n, *from)
                });
                if !peek && got.is_some() {
                    replies.pop_front();
                }
                Ok(got)
            }
        }
    }

    fn shutdown_socket(&mut self, id: u32, how: u64) -> Result<()> {
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        match &mut e.proto {
            Proto::Stream(stream) => {
                if how != sock::SHUT_WR {
                    stream.read_shut = true;
                }
                if how != sock::SHUT_RD {
                    if let Some(h) = stream.handle {
                        self.sockets.get_mut::<tcp::Socket>(h).close();
                    }
                }
                Ok(())
            }
            Proto::Udp(_) | Proto::Ping { .. } if e.peer.is_some() => Ok(()),
            _ => Err(Errno::NotConn),
        }
    }

    fn name(&mut self, id: u32, which: u64) -> Result<Endpoint> {
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        let (local, peer) = (e.local, e.peer);
        let handle = match &e.proto {
            Proto::Stream(s) => s.handle,
            _ => None,
        };
        let ends = handle.map(|h| {
            let s = self.sockets.get::<tcp::Socket>(h);
            (s.local_endpoint().map(from_ip), s.remote_endpoint().map(from_ip))
        });
        match which {
            sock::NAME_LOCAL => {
                if let Some(Some(l)) = ends.map(|e| e.0) {
                    return Ok(l);
                }
                // A connected datagram socket: report the address it sends from.
                let source = peer.filter(|_| local.0 == ANY).and_then(|p| self.iface.get_source_address_ipv4(&p.0));
                Ok((source.unwrap_or(local.0), local.1))
            }
            sock::NAME_PEER => peer.ok_or(Errno::NotConn),
            _ => Err(Errno::Inval),
        }
    }

    fn set_option(&mut self, id: u32, option: u64, value: u64) -> Result<()> {
        let e = self.table.entries.get_mut(&id).ok_or(Errno::BadF)?;
        let handle = match &e.proto {
            Proto::Stream(s) => s.handle,
            _ => None,
        };
        match option {
            sock::OPT_TTL => {
                let ttl = u8::try_from(value).ok().filter(|&t| t != 0).ok_or(Errno::Inval)?;
                e.ttl = Some(ttl);
                if let Some(h) = handle {
                    self.sockets.get_mut::<tcp::Socket>(h).set_hop_limit(Some(ttl));
                }
            }
            sock::OPT_NODELAY if e.is_tcp() => {
                e.nodelay = value != 0;
                if let Some(h) = handle {
                    self.sockets.get_mut::<tcp::Socket>(h).set_nagle_enabled(value == 0);
                }
            }
            sock::OPT_BROADCAST => e.broadcast = value != 0,
            _ => return Err(Errno::Inval),
        }
        Ok(())
    }

    fn option(&mut self, id: u32, option: u64) -> Result<u64> {
        let e = self.entry(id)?;
        match option {
            sock::OPT_TTL => Ok(e.ttl.unwrap_or(64) as u64),
            sock::OPT_NODELAY => Ok(e.nodelay as u64),
            sock::OPT_BROADCAST => Ok(e.broadcast as u64),
            sock::OPT_ERROR => Ok(e.error.take().map_or(0, |err| err as u64)),
            _ => Err(Errno::Inval),
        }
    }

    /// Release the protocol sockets of files that were closed.
    pub(super) fn close_pending(&mut self) {
        let closed = core::mem::take(&mut *CLOSING.lock());
        for id in closed {
            let Some(e) = self.table.entries.remove(&id) else { continue };
            let deadline = now() + LINGER_MS;
            match e.proto {
                Proto::Tcp => {}
                Proto::Listen { queue, .. } => {
                    for handle in queue {
                        self.sockets.get_mut::<tcp::Socket>(handle).abort();
                        self.table.dying.push(Dying { handle, tcp: true, port: e.local.1, deadline });
                    }
                }
                Proto::Stream(stream) => {
                    let Some(handle) = stream.handle else { continue };
                    let s = self.sockets.get_mut::<tcp::Socket>(handle);
                    // Unread data means the other side's words were lost: say so with a reset.
                    if s.can_recv() || stream.connecting.is_some() {
                        s.abort();
                    } else {
                        s.close();
                        s.set_timeout(Some(HALF_OPEN_TIMEOUT));
                    }
                    self.table.dying.push(Dying { handle, tcp: true, port: e.local.1, deadline });
                }
                Proto::Udp(d) => self.table.dying.push(Dying { handle: d.handle, tcp: false, port: e.local.1, deadline: now() + STALE_MS }),
                Proto::Ping { d, .. } => {
                    self.sockets.remove(d.handle);
                }
            }
        }
    }

    /// Forget closed sockets that have nothing left to send. Called after `iface.poll`, so that a
    /// reset or a final acknowledgement has gone out.
    pub(super) fn reap_sockets(&mut self) {
        let sockets = &mut self.sockets;
        let t = now();
        self.table.dying.retain(|d| {
            let done = t >= d.deadline
                || if d.tcp {
                    matches!(sockets.get::<tcp::Socket>(d.handle).state(), tcp::State::Closed | tcp::State::TimeWait)
                } else {
                    sockets.get::<udp::Socket>(d.handle).send_queue() == 0
                };
            if done {
                sockets.remove(d.handle);
            }
            !done
        });
    }

    /// Recompute every socket's readiness and wake those waiting for what is new.
    pub(super) fn refresh_sockets(&mut self) {
        // Listeners with room in their queue first (that needs the whole stack).
        let short: Vec<(u32, Endpoint, Option<u8>, usize)> = self
            .table
            .entries
            .iter_mut()
            .filter_map(|(&id, e)| match &mut e.proto {
                Proto::Listen { queue, backlog } => {
                    // A connection reset before it was accepted leaves a dead socket behind.
                    queue.retain(|&h| {
                        let open = self.sockets.get::<tcp::Socket>(h).state() != tcp::State::Closed;
                        if !open {
                            self.sockets.remove(h);
                        }
                        open
                    });
                    (queue.len() < *backlog).then(|| (id, e.local, e.ttl, *backlog - queue.len()))
                }
                _ => None,
            })
            .collect();
        for (id, local, ttl, missing) in short {
            for _ in 0..missing {
                let Ok(h) = self.add_listener(local, ttl) else { break };
                if let Some(Proto::Listen { queue, .. }) = self.table.entries.get_mut(&id).map(|e| &mut e.proto) {
                    queue.push(h);
                }
            }
        }

        let sockets = &mut self.sockets;
        let t = now();
        let mut woke = false;
        for e in self.table.entries.values_mut() {
            let peer = e.peer;
            let mut bits = match &mut e.proto {
                Proto::Tcp => poll::OUT | poll::HUP,
                Proto::Listen { queue, .. } => {
                    let mut bits = 0;
                    for &h in queue.iter() {
                        let s = sockets.get_mut::<tcp::Socket>(h);
                        if matches!(s.state(), tcp::State::Established | tcp::State::CloseWait) {
                            // Established: it may now stay idle until accepted.
                            s.set_timeout(None);
                            bits = poll::IN;
                        }
                    }
                    bits
                }
                Proto::Stream(stream) => {
                    let Some(h) = stream.handle else { continue };
                    let s = sockets.get_mut::<tcp::Socket>(h);
                    let state = s.state();
                    use tcp::State::*;
                    stream.fin_seen |= matches!(state, CloseWait | Closing | LastAck | TimeWait);
                    if let Some(deadline) = stream.connecting {
                        match state {
                            SynSent | SynReceived if t < deadline => {}
                            SynSent | SynReceived => {
                                s.abort();
                                e.error = Some(Errno::TimedOut);
                                stream.connecting = None;
                            }
                            Closed => {
                                e.error = Some(Errno::ConnRefused);
                                stream.connecting = None;
                            }
                            _ => {
                                stream.connecting = None;
                                stream.connected = true;
                            }
                        }
                    } else if state == Closed && stream.connected && !stream.fin_seen {
                        e.error = Some(Errno::ConnReset);
                        stream.connected = false;
                    }
                    if stream.connecting.is_some() {
                        0
                    } else {
                        // Give up on a peer only while something is waiting to be acknowledged:
                        // an idle connection may stay open for ever.
                        let stall = (s.send_queue() > 0).then_some(STALL_TIMEOUT);
                        if s.timeout() != stall {
                            s.set_timeout(stall);
                        }
                        let mut bits = 0;
                        if s.can_recv() || !s.may_recv() || stream.read_shut {
                            bits |= poll::IN;
                        }
                        if s.can_send() || !s.may_send() {
                            bits |= poll::OUT;
                        }
                        if state == Closed {
                            bits |= poll::HUP;
                        }
                        bits
                    }
                }
                Proto::Udp(d) => {
                    let s = sockets.get_mut::<udp::Socket>(d.handle);
                    // A connected socket only hears its peer.
                    while let Some(p) = peer {
                        match s.peek() {
                            Ok((_, meta)) if from_ip(meta.endpoint) != p => {
                                let _ = s.recv();
                            }
                            _ => break,
                        }
                    }
                    (if s.can_recv() { poll::IN } else { 0 }) | (if s.can_send() { poll::OUT } else { 0 })
                }
                Proto::Ping { d, replies, .. } => {
                    let s = sockets.get_mut::<icmp::Socket>(d.handle);
                    while let Ok((packet, from)) = s.recv() {
                        let Ok(packet) = Icmpv4Packet::new_checked(packet) else { continue };
                        // Our own request arrives too when we ping ourselves: only replies count.
                        if let Ok(Icmpv4Repr::EchoReply { seq_no, data, .. }) = Icmpv4Repr::parse(&packet, &Default::default()) {
                            let from = v4(from);
                            if replies.len() < 16 && peer.is_none_or(|p| p.0 == from) {
                                replies.push_back(((from, seq_no), data.to_vec()));
                            }
                        }
                    }
                    (if replies.is_empty() { 0 } else { poll::IN }) | (if s.can_send() { poll::OUT } else { 0 })
                }
            };
            if e.error.is_some() {
                bits |= poll::ERR;
            }
            let old = e.shared.ready.swap(bits, Ordering::AcqRel);
            if bits & !old != 0 {
                e.shared.wq.wake_all();
                woke = true;
            }
        }
        if woke {
            POLL_WQ.wake_all();
        }
    }
}

/// Run `f` on the stack, after letting it make progress; then let it send what `f` queued.
fn with_stack<T>(f: impl FnOnce(&mut Stack) -> Result<T>) -> Result<T> {
    let mut guard = STACK.lock();
    let stack = guard.as_mut().ok_or(Errno::NetUnreach)?;
    stack.step();
    let r = f(stack);
    stack.step();
    r
}

/// An open socket.
pub struct SocketFile {
    id: u32,
    kind: u64,
    shared: Arc<Shared>,
    nonblock: AtomicBool,
    recv_timeout_ms: AtomicU64,
    send_timeout_ms: AtomicU64,
}

impl SocketFile {
    fn wrap(id: u32, kind: u64, shared: Arc<Shared>, flags: u32) -> Arc<SocketFile> {
        Arc::new(SocketFile {
            id,
            kind,
            shared,
            nonblock: AtomicBool::new(flags & open::NONBLOCK != 0),
            recv_timeout_ms: AtomicU64::new(0),
            send_timeout_ms: AtomicU64::new(0),
        })
    }

    /// A new socket of type `abi::sock::{STREAM, DGRAM, PING}`; `flags` may hold `NONBLOCK`.
    pub fn new(kind: u64, flags: u32) -> Result<Arc<SocketFile>> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Shared::new();
        with_stack(|s| s.insert(id, kind, shared.clone()))?;
        Ok(Self::wrap(id, kind, shared, flags))
    }

    fn deadline(timeout_ms: u64) -> u64 {
        if timeout_ms == 0 { u64::MAX } else { crate::time::ticks().saturating_add(timeout_ms.div_ceil(10) + 1) }
    }

    /// Try `op` until it has a result, sleeping while the readiness bits say there is no point.
    fn wait<T>(&self, mask: u16, timeout_ms: u64, nonblock: bool, mut op: impl FnMut(&mut Stack) -> Result<Option<T>>) -> Result<T> {
        let deadline = Self::deadline(timeout_ms);
        loop {
            if let Some(v) = with_stack(&mut op)? {
                return Ok(v);
            }
            if nonblock {
                return Err(Errno::Again);
            }
            match self.shared.wq.wait_until_deadline(|| self.shared.ready.load(Ordering::Acquire) & (mask | poll::ERR) != 0, deadline) {
                WaitResult::Ready => {}
                WaitResult::TimedOut => return Err(Errno::Again),
                WaitResult::Killed => return Err(Errno::Intr),
            }
        }
    }

    fn nonblocking(&self) -> bool {
        self.nonblock.load(Ordering::Relaxed)
    }

    pub fn bind(&self, at: Endpoint) -> Result<()> {
        with_stack(|s| s.bind(self.id, at))
    }

    pub fn connect(&self, to: Endpoint) -> Result<()> {
        with_stack(|s| s.connect(self.id, to))?;
        if self.kind != sock::STREAM {
            return Ok(());
        }
        if self.nonblocking() {
            return Err(Errno::InProgress);
        }
        let timeout = self.send_timeout_ms.load(Ordering::Relaxed);
        self.wait(poll::OUT, timeout, false, |s| s.connected(self.id))
    }

    pub fn listen(&self, backlog: usize) -> Result<()> {
        with_stack(|s| s.listen(self.id, backlog))
    }

    pub fn accept(&self, flags: u32) -> Result<(Arc<SocketFile>, Endpoint)> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Shared::new();
        let timeout = self.recv_timeout_ms.load(Ordering::Relaxed);
        let peer = self.wait(poll::IN, timeout, self.nonblocking(), |s| s.accept(self.id, id, &shared))?;
        Ok((Self::wrap(id, sock::STREAM, shared, flags), peer))
    }

    /// Send `data` (all of it on a blocking stream socket).
    pub fn send_to(&self, data: &[u8], to: Option<Endpoint>, dontwait: bool) -> Result<usize> {
        let nonblock = dontwait || self.nonblocking();
        let timeout = self.send_timeout_ms.load(Ordering::Relaxed);
        let mut done = 0;
        loop {
            match self.wait(poll::OUT, timeout, nonblock, |s| s.send(self.id, &data[done..], to)) {
                Ok(n) => done += n,
                Err(e) if done == 0 => return Err(e),
                Err(_) => return Ok(done),
            }
            if done >= data.len() || self.kind != sock::STREAM {
                return Ok(done);
            }
        }
    }

    pub fn recv_from(&self, out: &mut [u8], flags: u64) -> Result<(usize, Endpoint)> {
        let nonblock = flags & sock::MSG_DONTWAIT != 0 || self.nonblocking();
        let timeout = self.recv_timeout_ms.load(Ordering::Relaxed);
        self.wait(poll::IN, timeout, nonblock, |s| s.recv(self.id, out, flags & sock::MSG_PEEK != 0))
    }

    pub fn shutdown(&self, how: u64) -> Result<()> {
        if how > sock::SHUT_RDWR {
            return Err(Errno::Inval);
        }
        with_stack(|s| s.shutdown_socket(self.id, how))
    }

    pub fn name(&self, which: u64) -> Result<Endpoint> {
        with_stack(|s| s.name(self.id, which))
    }

    pub fn set_option(&self, option: u64, value: u64) -> Result<()> {
        match option {
            sock::OPT_RCVTIMEO_MS => self.recv_timeout_ms.store(value, Ordering::Relaxed),
            sock::OPT_SNDTIMEO_MS => self.send_timeout_ms.store(value, Ordering::Relaxed),
            _ => return with_stack(|s| s.set_option(self.id, option, value)),
        }
        Ok(())
    }

    pub fn option(&self, option: u64) -> Result<u64> {
        match option {
            sock::OPT_RCVTIMEO_MS => Ok(self.recv_timeout_ms.load(Ordering::Relaxed)),
            sock::OPT_SNDTIMEO_MS => Ok(self.send_timeout_ms.load(Ordering::Relaxed)),
            _ => with_stack(|s| s.option(self.id, option)),
        }
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        CLOSING.lock().push(self.id);
    }
}

impl FileOps for SocketFile {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        self.recv_from(buf, 0).map(|r| r.0)
    }

    fn write(&self, buf: &[u8]) -> Result<usize> {
        self.send_to(buf, None, false)
    }

    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Socket as u32, mode: 0o600, nlink: 1, ..Default::default() })
    }

    fn poll(&self, _events: u16) -> u16 {
        self.shared.ready.load(Ordering::Acquire)
    }

    fn status_flags(&self) -> u32 {
        if self.nonblocking() { open::NONBLOCK } else { 0 }
    }

    fn set_status_flags(&self, flags: u32) -> Result<()> {
        self.nonblock.store(flags & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }

    fn socket(&self) -> Option<&SocketFile> {
        Some(self)
    }
}
