//! rustos networking that `std::net` has no names for: ICMP echo ("ping") sockets and the
//! configuration of the wired interface.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::io;
use crate::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use crate::sys::abi::{self, sock, sys};
use crate::sys::call;
use crate::sys::net::Socket;
use crate::time::Duration;

/// An ICMP echo socket. Replies to requests sent through other sockets are not seen.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub struct PingSocket(Socket);

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl PingSocket {
    /// Any user may ping.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn new() -> io::Result<PingSocket> {
        Socket::new(sock::PING).map(PingSocket)
    }

    /// Send one echo request carrying `data`, numbered `sequence`.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn send_to(&self, data: &[u8], sequence: u16, to: Ipv4Addr) -> io::Result<usize> {
        self.0.send_to(data, Some(&SocketAddr::V4(SocketAddrV4::new(to, sequence))))
    }

    /// Wait for a reply: the length of its data, who sent it and its sequence number.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, Ipv4Addr, u16)> {
        let (n, from) = self.0.recv_from(buf, 0)?;
        match from {
            SocketAddr::V4(a) => Ok((n, *a.ip(), a.port())),
            SocketAddr::V6(_) => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_RCVTIMEO_MS, timeout)
    }

    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.0.set_timeout(sock::OPT_SNDTIMEO_MS, timeout)
    }

    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_ttl(&self, ttl: u32) -> io::Result<()> {
        self.0.set_option(sock::OPT_TTL, ttl as u64)
    }
}

/// The wired network interface.
#[stable(feature = "rustos_ext", since = "1.100.0")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    /// Link speed in Mbit/s; 0 = no link.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub link_mbps: u32,
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub mac: [u8; 6],
    /// Address and prefix length.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub address: Option<(Ipv4Addr, u8)>,
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub gateway: Option<Ipv4Addr>,
}

/// The wired interface, or `None` without a supported Ethernet controller.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn interface() -> io::Result<Option<Interface>> {
    let mut info = abi::NetInfo::default();
    call::raw(sys::NETIF_INFO, [&mut info as *mut _ as u64, 0, 0, 0, 0, 0])?;
    let some = |a: [u8; 4]| (a != [0; 4]).then(|| Ipv4Addr::from(a));
    Ok((info.present != 0).then(|| Interface {
        link_mbps: info.link_mbps,
        mac: info.mac,
        address: some(info.addr).map(|a| (a, info.prefix)),
        gateway: some(info.gateway),
    }))
}

/// Set (or with `None`, remove) the interface's address and default route. Root only.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn configure(address: Option<(Ipv4Addr, u8)>, gateway: Option<Ipv4Addr>) -> io::Result<()> {
    let config = abi::NetConfig {
        addr: address.map_or([0; 4], |a| a.0.octets()),
        prefix: address.map_or(0, |a| a.1),
        gateway: gateway.map_or([0; 4], |g| g.octets()),
        _pad: [0; 3],
    };
    call::raw(sys::NETIF_CONFIG, [&config as *const _ as u64, 0, 0, 0, 0, 0]).map(|_| ())
}
