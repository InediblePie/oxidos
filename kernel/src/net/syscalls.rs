//! The socket and network-interface syscalls (`abi::sys` 90 to 102).

use super::socket::{Endpoint, SocketFile};
use crate::proc::Process;
use crate::usercopy;
use crate::vfs::FileOps;
use abi::{Errno, SockAddr, SysResult, open, sock, sys};
use alloc::{sync::Arc, vec};
use smoltcp::wire::Ipv4Address;

/// Bytes one `sendto`/`recvfrom` call moves at most.
const CHUNK: u64 = 64 * 1024;
/// Binding a port below this takes root.
const PRIVILEGED_PORTS: u16 = 1024;

fn read_addr(ptr: u64) -> Result<Endpoint, Errno> {
    let a: SockAddr = usercopy::read_struct(ptr)?;
    if a.family != sock::AF_INET {
        return Err(Errno::Inval);
    }
    Ok((Ipv4Address::from(a.addr), a.port))
}

fn write_addr(ptr: u64, (addr, port): Endpoint) -> Result<(), Errno> {
    if ptr == 0 {
        return Ok(());
    }
    usercopy::write_struct(ptr, &SockAddr { addr: addr.octets(), port, family: sock::AF_INET })
}

fn install(me: &Process, file: Arc<SocketFile>, flags: u32) -> SysResult {
    let mut handles = me.handles.lock();
    let h = handles.alloc(file as Arc<dyn FileOps>)?;
    if flags & sock::CLOEXEC != 0 {
        handles.set_flags(h, abi::fcntl::CLOEXEC as u32)?;
    }
    Ok(h as u64)
}

pub fn dispatch(me: &Process, num: u64, a: [u64; 6]) -> SysResult {
    match num {
        sys::SOCKET => {
            let flags = u32::try_from(a[1]).map_err(|_| Errno::Inval)?;
            if flags & !(open::NONBLOCK | sock::CLOEXEC) != 0 {
                return Err(Errno::Inval);
            }
            return install(me, SocketFile::new(a[0], flags)?, flags);
        }
        sys::NETIF_INFO => return usercopy::write_struct(a[0], &super::info()).map(|_| 0),
        sys::NETIF_CONFIG => {
            if !me.cred.lock().is_root() {
                return Err(Errno::Perm);
            }
            let config: abi::NetConfig = usercopy::read_struct(a[0])?;
            return super::configure(config).map(|_| 0);
        }
        _ => {}
    }
    // The rest act on an open socket.
    let file = me.handles.lock().get(u32::try_from(a[0]).map_err(|_| Errno::BadF)?)?;
    if let Some(local) = file.unix() {
        return crate::ipc::socket_call(local, num, a);
    }
    let socket = file.socket().ok_or(Errno::NotSock)?;
    match num {
        sys::BIND => {
            let at = read_addr(a[1])?;
            if at.1 != 0 && at.1 < PRIVILEGED_PORTS && !me.cred.lock().is_root() {
                return Err(Errno::Acces);
            }
            socket.bind(at).map(|_| 0)
        }
        sys::CONNECT => socket.connect(read_addr(a[1])?).map(|_| 0),
        sys::LISTEN => socket.listen(a[1] as usize).map(|_| 0),
        sys::ACCEPT => {
            let flags = u32::try_from(a[2]).map_err(|_| Errno::Inval)?;
            if flags & !(open::NONBLOCK | sock::CLOEXEC) != 0 {
                return Err(Errno::Inval);
            }
            let (conn, peer) = socket.accept(flags)?;
            write_addr(a[1], peer)?;
            install(me, conn, flags)
        }
        sys::SENDTO => {
            let to = if a[3] == 0 { None } else { Some(read_addr(a[3])?) };
            // A longer buffer is sent in part (streams) or refused as too long (datagrams).
            let mut data = vec![0u8; a[2].min(CHUNK) as usize];
            usercopy::copy_from_user(a[1], &mut data)?;
            socket.send_to(&data, to, a[4] & sock::MSG_DONTWAIT != 0).map(|n| n as u64)
        }
        sys::RECVFROM => {
            let mut data = vec![0u8; a[2].min(CHUNK) as usize];
            let (n, from) = socket.recv_from(&mut data, a[4])?;
            usercopy::copy_to_user(a[1], &data[..n])?;
            write_addr(a[3], from)?;
            Ok(n as u64)
        }
        sys::SHUTDOWN => socket.shutdown(a[1]).map(|_| 0),
        sys::SOCKNAME => {
            let name = socket.name(a[1])?;
            write_addr(a[2], name).map(|_| 0)
        }
        sys::SETSOCKOPT => socket.set_option(a[1], a[2]).map(|_| 0),
        sys::GETSOCKOPT => socket.option(a[1]),
        _ => Err(Errno::NoSys),
    }
}
