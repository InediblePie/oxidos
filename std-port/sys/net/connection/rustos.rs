//! TCP, UDP and name lookup over rustos sockets (ADR 0019). IPv4 only.
use crate::fmt;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, ToSocketAddrs};
use super::each_addr;
use crate::sys::pal::abi::{self, Errno, SockAddr, sock, sys};
use crate::sys::pal::handle::Handle;
use crate::sys::pal::{call, dns};
use crate::sys::unsupported;
use crate::time::Duration;

/// Connections a listener holds until they are accepted (the kernel's limit).
const BACKLOG: u64 = 8;

fn to_abi(addr: &SocketAddr) -> io::Result<SockAddr> {
    match addr {
        SocketAddr::V4(a) => Ok(SockAddr { addr: a.ip().octets(), port: a.port(), family: sock::AF_INET }),
        SocketAddr::V6(_) => Err(io::const_error!(io::ErrorKind::Unsupported, "IPv6 is not supported")),
    }
}

fn from_abi(a: SockAddr) -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(a.addr), a.port))
}

/// An open socket of any type.
pub struct Socket(Handle);

impl Socket {
    pub fn new(kind: u64) -> io::Result<Socket> {
        call::raw(sys::SOCKET, [kind, sock::CLOEXEC as u64, 0, 0, 0, 0]).map(|h| Socket(Handle::from_raw(h as u32)))
    }

    pub fn handle(&self) -> &Handle {
        &self.0
    }

    fn call(&self, num: u64, a: u64, b: u64, c: u64, d: u64) -> io::Result<u64> {
        call::raw(num, [self.0.raw() as u64, a, b, c, d, 0])
    }

    fn with_addr(&self, num: u64, addr: &SocketAddr) -> io::Result<()> {
        let a = to_abi(addr)?;
        self.call(num, &a as *const _ as u64, 0, 0, 0).map(|_| ())
    }

    pub fn bind(&self, addr: &SocketAddr) -> io::Result<()> {
        self.with_addr(sys::BIND, addr)
    }

    pub fn connect(&self, addr: &SocketAddr) -> io::Result<()> {
        self.with_addr(sys::CONNECT, addr)
    }

    fn name(&self, which: u64) -> io::Result<SocketAddr> {
        let mut a = SockAddr::default();
        self.call(sys::SOCKNAME, which, &mut a as *mut _ as u64, 0, 0)?;
        Ok(from_abi(a))
    }

    pub fn recv_from(&self, buf: &mut [u8], flags: u64) -> io::Result<(usize, SocketAddr)> {
        let mut a = SockAddr::default();
        let n = self.call(sys::RECVFROM, buf.as_mut_ptr() as u64, buf.len() as u64, &mut a as *mut _ as u64, flags)?;
        Ok((n as usize, from_abi(a)))
    }

    pub fn send_to(&self, buf: &[u8], to: Option<&SocketAddr>) -> io::Result<usize> {
        let a = to.map(to_abi).transpose()?;
        let ptr = a.as_ref().map_or(0, |a| a as *const _ as u64);
        self.call(sys::SENDTO, buf.as_ptr() as u64, buf.len() as u64, ptr, 0).map(|n| n as usize)
    }

    pub fn set_option(&self, option: u64, value: u64) -> io::Result<()> {
        self.call(sys::SETSOCKOPT, option, value, 0, 0).map(|_| ())
    }

    pub fn option(&self, option: u64) -> io::Result<u64> {
        self.call(sys::GETSOCKOPT, option, 0, 0, 0)
    }

    pub fn set_timeout(&self, option: u64, timeout: Option<Duration>) -> io::Result<()> {
        let ms = match timeout {
            Some(d) if d.is_zero() => return Err(io::Error::ZERO_TIMEOUT),
            Some(d) => u64::try_from(d.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX),
            None => 0,
        };
        self.set_option(option, ms)
    }

    fn timeout(&self, option: u64) -> io::Result<Option<Duration>> {
        Ok(match self.option(option)? {
            0 => None,
            ms => Some(Duration::from_millis(ms)),
        })
    }

    fn take_error(&self) -> io::Result<Option<io::Error>> {
        Ok(match self.option(sock::OPT_ERROR)? {
            0 => None,
            code => Some(io::Error::from_raw_os_error(code as i32)),
        })
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        let flags = self.call(sys::FCNTL, abi::fcntl::GETFL, 0, 0, 0)? as u32;
        let flags = if on { flags | abi::open::NONBLOCK } else { flags & !abi::open::NONBLOCK };
        self.call(sys::FCNTL, abi::fcntl::SETFL, flags as u64, 0, 0).map(|_| ())
    }

    fn duplicate(&self) -> io::Result<Socket> {
        self.0.duplicate().map(Socket)
    }

    fn read_buf(&self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let n = self.0.read(cursor.ensure_init())?;
        // SAFETY: `ensure_init` initialised the whole buffer and `read` filled `n` bytes of it.
        unsafe { cursor.advance(n) };
        Ok(())
    }

    fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match bufs.iter_mut().find(|b| !b.is_empty()) {
            Some(b) => self.0.read(b),
            None => Ok(0),
        }
    }

    fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|b| !b.is_empty()) {
            Some(b) => self.0.write(b),
            None => Ok(0),
        }
    }

    fn debug(&self, name: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct(name);
        if let Ok(a) = self.name(sock::NAME_LOCAL) {
            d.field("addr", &a);
        }
        if let Ok(a) = self.name(sock::NAME_PEER) {
            d.field("peer", &a);
        }
        d.field("handle", &self.0.raw()).finish()
    }
}

pub struct TcpStream(Socket);

impl TcpStream {
    pub fn handle(&self) -> &Handle {
        self.0.handle()
    }

    pub fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<TcpStream> {
        each_addr(addr, |a| {
            let s = Socket::new(sock::STREAM)?;
            s.connect(a)?;
            Ok(TcpStream(s))
        })
    }

    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
        if timeout.is_zero() {
            return Err(io::Error::ZERO_TIMEOUT);
        }
        let s = Socket::new(sock::STREAM)?;
        s.set_nonblocking(true)?;
        match s.connect(addr) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(Errno::InProgress as i32) => {
                let mut fd = abi::PollFd { handle: s.0.raw() as i32, events: abi::poll::OUT, revents: 0 };
                let ms = u64::try_from(timeout.as_millis().max(1)).unwrap_or(i64::MAX as u64).min(i64::MAX as u64);
                if call::raw(sys::POLL, [&mut fd as *mut _ as u64, 1, ms, 0, 0, 0])? == 0 {
                    return Err(io::const_error!(io::ErrorKind::TimedOut, "connection timed out"));
                }
                if let Some(e) = s.take_error()? {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
        s.set_nonblocking(false)?;
        Ok(TcpStream(s))
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_RCVTIMEO_MS, t)
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_SNDTIMEO_MS, t)
    }

    pub fn read_timeout(&self) -> io::Result<Option<Duration>> {
        self.0.timeout(sock::OPT_RCVTIMEO_MS)
    }

    pub fn write_timeout(&self) -> io::Result<Option<Duration>> {
        self.0.timeout(sock::OPT_SNDTIMEO_MS)
    }

    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv_from(buf, sock::MSG_PEEK).map(|r| r.0)
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.0.read(buf)
    }

    pub fn read_buf(&self, cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        self.0.read_buf(cursor)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        self.0.read_vectored(bufs)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.0.write(buf)
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.0.write_vectored(bufs)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.name(sock::NAME_PEER)
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.name(sock::NAME_LOCAL)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let how = match how {
            Shutdown::Read => sock::SHUT_RD,
            Shutdown::Write => sock::SHUT_WR,
            Shutdown::Both => sock::SHUT_RDWR,
        };
        self.0.call(sys::SHUTDOWN, how, 0, 0, 0).map(|_| ())
    }

    pub fn duplicate(&self) -> io::Result<TcpStream> {
        self.0.duplicate().map(TcpStream)
    }

    pub fn set_linger(&self, _: Option<Duration>) -> io::Result<()> {
        unsupported()
    }

    pub fn linger(&self) -> io::Result<Option<Duration>> {
        unsupported()
    }

    pub fn set_keepalive(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn keepalive(&self) -> io::Result<bool> {
        unsupported()
    }

    pub fn set_nodelay(&self, on: bool) -> io::Result<()> {
        self.0.set_option(sock::OPT_NODELAY, on as u64)
    }

    pub fn nodelay(&self) -> io::Result<bool> {
        self.0.option(sock::OPT_NODELAY).map(|v| v != 0)
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_option(sock::OPT_TTL, ttl as u64)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        self.0.option(sock::OPT_TTL).map(|v| v as u32)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.0.take_error()
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.0.set_nonblocking(on)
    }
}

impl fmt::Debug for TcpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.debug("TcpStream", f)
    }
}

pub struct TcpListener(Socket);

impl TcpListener {
    pub fn handle(&self) -> &Handle {
        self.0.handle()
    }

    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener> {
        each_addr(addr, |a| {
            let s = Socket::new(sock::STREAM)?;
            s.bind(a)?;
            s.call(sys::LISTEN, BACKLOG, 0, 0, 0)?;
            Ok(TcpListener(s))
        })
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.name(sock::NAME_LOCAL)
    }

    pub fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let mut a = SockAddr::default();
        let h = self.0.call(sys::ACCEPT, &mut a as *mut _ as u64, sock::CLOEXEC as u64, 0, 0)?;
        Ok((TcpStream(Socket(Handle::from_raw(h as u32))), from_abi(a)))
    }

    pub fn duplicate(&self) -> io::Result<TcpListener> {
        self.0.duplicate().map(TcpListener)
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_option(sock::OPT_TTL, ttl as u64)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        self.0.option(sock::OPT_TTL).map(|v| v as u32)
    }

    pub fn set_only_v6(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn only_v6(&self) -> io::Result<bool> {
        unsupported()
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.0.take_error()
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.0.set_nonblocking(on)
    }
}

impl fmt::Debug for TcpListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.debug("TcpListener", f)
    }
}

pub struct UdpSocket(Socket);

impl UdpSocket {
    pub fn handle(&self) -> &Handle {
        self.0.handle()
    }

    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<UdpSocket> {
        each_addr(addr, |a| {
            let s = Socket::new(sock::DGRAM)?;
            s.bind(a)?;
            Ok(UdpSocket(s))
        })
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.name(sock::NAME_PEER)
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        self.0.name(sock::NAME_LOCAL)
    }

    pub fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.0.recv_from(buf, 0)
    }

    pub fn peek_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.0.recv_from(buf, sock::MSG_PEEK)
    }

    pub fn send_to(&self, buf: &[u8], addr: &SocketAddr) -> io::Result<usize> {
        self.0.send_to(buf, Some(addr))
    }

    pub fn duplicate(&self) -> io::Result<UdpSocket> {
        self.0.duplicate().map(UdpSocket)
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_RCVTIMEO_MS, t)
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_SNDTIMEO_MS, t)
    }

    pub fn read_timeout(&self) -> io::Result<Option<Duration>> {
        self.0.timeout(sock::OPT_RCVTIMEO_MS)
    }

    pub fn write_timeout(&self) -> io::Result<Option<Duration>> {
        self.0.timeout(sock::OPT_SNDTIMEO_MS)
    }

    pub fn set_broadcast(&self, on: bool) -> io::Result<()> {
        self.0.set_option(sock::OPT_BROADCAST, on as u64)
    }

    pub fn broadcast(&self) -> io::Result<bool> {
        self.0.option(sock::OPT_BROADCAST).map(|v| v != 0)
    }

    pub fn set_multicast_loop_v4(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn multicast_loop_v4(&self) -> io::Result<bool> {
        unsupported()
    }

    pub fn set_multicast_ttl_v4(&self, _: u32) -> io::Result<()> {
        unsupported()
    }

    pub fn multicast_ttl_v4(&self) -> io::Result<u32> {
        unsupported()
    }

    pub fn set_multicast_loop_v6(&self, _: bool) -> io::Result<()> {
        unsupported()
    }

    pub fn multicast_loop_v6(&self) -> io::Result<bool> {
        unsupported()
    }

    pub fn join_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> {
        unsupported()
    }

    pub fn join_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> {
        unsupported()
    }

    pub fn leave_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> {
        unsupported()
    }

    pub fn leave_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> {
        unsupported()
    }

    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_option(sock::OPT_TTL, ttl as u64)
    }

    pub fn ttl(&self) -> io::Result<u32> {
        self.0.option(sock::OPT_TTL).map(|v| v as u32)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.0.take_error()
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        self.0.set_nonblocking(on)
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv_from(buf, 0).map(|r| r.0)
    }

    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv_from(buf, sock::MSG_PEEK).map(|r| r.0)
    }

    pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.send_to(buf, None)
    }

    pub fn connect<A: ToSocketAddrs>(&self, addr: A) -> io::Result<()> {
        each_addr(addr, |a| self.0.connect(a))
    }
}

impl fmt::Debug for UdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.debug("UdpSocket", f)
    }
}

pub struct LookupHost(crate::vec::IntoIter<SocketAddr>);

impl Iterator for LookupHost {
    type Item = SocketAddr;
    fn next(&mut self) -> Option<SocketAddr> {
        self.0.next()
    }
}

/// `/etc/hosts`, then the servers of `/etc/resolv.conf` (written by the DHCP client).
pub fn lookup_host(host: &str, port: u16) -> io::Result<LookupHost> {
    let addrs = resolve(host)?;
    let addrs: Vec<SocketAddr> = addrs.into_iter().map(|a| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(a), port))).collect();
    Ok(LookupHost(addrs.into_iter()))
}

fn lookup_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Uncategorized, message)
}

fn resolve(host: &str) -> io::Result<Vec<[u8; 4]>> {
    if let Some(a) = dns::parse_ipv4(host) {
        return Ok(crate::vec![a]);
    }
    let hosts = crate::fs::read_to_string("/etc/hosts").unwrap_or_default();
    if let Some(a) = dns::hosts_lookup(&hosts, host) {
        return Ok(crate::vec![a]);
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(crate::vec![[127, 0, 0, 1]]);
    }
    let conf = crate::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    // Two rounds over the servers: a datagram may simply be lost.
    for _ in 0..2 {
        let mut n = 0;
        while let Some(server) = dns::resolv_server(&conf, n) {
            n += 1;
            match ask(server, host) {
                Ok(Ok(addrs)) if addrs.is_empty() => return Err(lookup_error("the name has no IPv4 address")),
                Ok(Ok(addrs)) => return Ok(addrs),
                Ok(Err(dns::Error::NoSuchName)) => return Err(lookup_error("name or service not known")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                _ => {} // no answer, or a useless one: the next server
            }
        }
        if n == 0 {
            return Err(lookup_error("no name server configured (/etc/resolv.conf)"));
        }
    }
    Err(lookup_error("temporary failure in name resolution"))
}

/// One query to one server.
fn ask(server: [u8; 4], host: &str) -> io::Result<Result<Vec<[u8; 4]>, dns::Error>> {
    let mut id = [0u8; 2];
    crate::sys::random::fill_bytes(&mut id);
    let mut query = [0u8; dns::MAX_PACKET];
    let len = match dns::build_query(u16::from_be_bytes(id), host, &mut query) {
        Ok(len) => len,
        Err(_) => return Err(io::const_error!(io::ErrorKind::InvalidInput, "invalid host name")),
    };
    let s = Socket::new(sock::DGRAM)?;
    s.connect(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(server), dns::PORT)))?;
    s.set_timeout(sock::OPT_RCVTIMEO_MS, Some(Duration::from_secs(2)))?;
    s.send_to(&query[..len], None)?;
    let mut reply = [0u8; sock::MAX_DATAGRAM];
    let mut addrs = [[0u8; 4]; dns::MAX_ADDRS];
    loop {
        let (n, _) = s.recv_from(&mut reply, 0)?;
        match dns::parse_response(&reply[..n], &query[..len], &mut addrs) {
            Ok(count) => return Ok(Ok(addrs[..count].to_vec())),
            Err(dns::Error::NotOurs) => {}
            Err(e) => return Ok(Err(e)),
        }
    }
}
