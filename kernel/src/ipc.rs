//! The syscalls of local communication (`abi::sys` 103 to 107, ADR 0027): socket pairs with
//! handle passing, anonymous shared memory and event counters. Also what the socket calls of
//! `net/syscalls.rs` do for a local socket.

use crate::proc::Process;
use crate::usercopy;
use crate::vfs::{self, FileOps, unix};
use abi::{Errno, IoVec, MsgHdr, SockAddr, SysResult, open, sock, sys};
use alloc::{sync::Arc, vec, vec::Vec};

/// Buffers one message call may use.
const MAX_IOV: u32 = 64;

fn install(me: &Process, file: Arc<dyn FileOps>, cloexec: bool) -> Result<u32, Errno> {
    let mut handles = me.handles.lock();
    let h = handles.alloc(file)?;
    if cloexec {
        handles.set_flags(h, abi::fcntl::CLOEXEC as u32)?;
    }
    Ok(h)
}

/// `open::NONBLOCK` and `sock::CLOEXEC`, plus whatever else `also` allows.
fn flags(value: u64, also: u64) -> Result<(bool, bool), Errno> {
    if value & !(open::NONBLOCK as u64 | sock::CLOEXEC as u64 | also) != 0 {
        return Err(Errno::Inval);
    }
    Ok((value & open::NONBLOCK as u64 != 0, value & sock::CLOEXEC as u64 != 0))
}

pub fn dispatch(me: &Process, num: u64, a: [u64; 6]) -> SysResult {
    match num {
        sys::SOCKETPAIR => {
            let seqpacket = match a[0] {
                sock::STREAM => false,
                sock::SEQPACKET => true,
                _ => return Err(Errno::Inval),
            };
            let (nonblock, cloexec) = flags(a[1], 0)?;
            let (x, y) = unix::pair(seqpacket, nonblock);
            let first = install(me, x, cloexec)?;
            let second = match install(me, y, cloexec) {
                Ok(h) => h,
                Err(e) => {
                    let spent = me.handles.lock().close(first);
                    drop(spent);
                    return Err(e);
                }
            };
            usercopy::write_struct(a[2], &[first, second]).map(|_| 0)
        }
        sys::MEMFD => {
            let (nonblock, cloexec) = flags(a[0], 0)?;
            if nonblock {
                return Err(Errno::Inval);
            }
            let owner = *me.cred.lock();
            let file = vfs::open_inode(vfs::tmpfs::anonymous(owner), open::READ | open::WRITE);
            Ok(install(me, file, cloexec)? as u64)
        }
        sys::EVENTFD => {
            let (nonblock, cloexec) = flags(a[1], abi::eventfd::SEMAPHORE)?;
            let file = vfs::eventfd::create(a[0], a[1] & abi::eventfd::SEMAPHORE != 0, nonblock);
            Ok(install(me, file, cloexec)? as u64)
        }
        sys::SENDMSG => send_msg(me, a[0], a[1], a[2]),
        sys::RECVMSG => recv_msg(me, a[0], a[1], a[2]),
        _ => Err(Errno::NoSys),
    }
}

/// The file behind `handle`, which must be a local socket.
fn local(me: &Process, handle: u64) -> Result<Arc<dyn FileOps>, Errno> {
    let file = me.handles.lock().get(u32::try_from(handle).map_err(|_| Errno::BadF)?)?;
    if file.unix().is_some() {
        Ok(file)
    } else if file.socket().is_some() {
        Err(Errno::OpNotSupp)
    } else {
        Err(Errno::NotSock)
    }
}

/// The caller's buffer list and the bytes it adds up to.
fn buffers(msg: &MsgHdr) -> Result<(Vec<IoVec>, u64), Errno> {
    if msg.iovlen > MAX_IOV {
        return Err(Errno::MsgSize);
    }
    let size = core::mem::size_of::<IoVec>() as u64;
    let mut list = Vec::with_capacity(msg.iovlen as usize);
    let mut total = 0u64;
    for i in 0..msg.iovlen as u64 {
        let v: IoVec = usercopy::read_struct(msg.iov + i * size)?;
        total = total.checked_add(v.len).ok_or(Errno::Inval)?;
        list.push(v);
    }
    Ok((list, total))
}

fn send_msg(me: &Process, handle: u64, msg: u64, how: u64) -> SysResult {
    if how & !sock::MSG_DONTWAIT != 0 {
        return Err(Errno::Inval);
    }
    let msg: MsgHdr = usercopy::read_struct(msg)?;
    let file = local(me, handle)?;
    let socket = file.unix().expect("checked by local");
    if msg.nfds as usize > sock::MAX_PASSED {
        return Err(Errno::Inval);
    }
    let mut files = Vec::with_capacity(msg.nfds as usize);
    for i in 0..msg.nfds as u64 {
        let fd: i32 = usercopy::read_struct(msg.fds + i * 4)?;
        files.push(me.handles.lock().get(u32::try_from(fd).map_err(|_| Errno::BadF)?)?);
    }
    let (list, total) = buffers(&msg)?;
    if socket.seqpacket() && total > unix::CAPACITY as u64 {
        return Err(Errno::MsgSize);
    }
    // A stream takes what fits; the rest is the caller's to send again.
    let mut data = vec![0u8; total.min(unix::CAPACITY as u64) as usize];
    let mut at = 0;
    for v in &list {
        let n = (v.len as usize).min(data.len() - at);
        usercopy::copy_from_user(v.base, &mut data[at..at + n])?;
        at += n;
    }
    socket.send(&data, files, how & sock::MSG_DONTWAIT != 0).map(|n| n as u64)
}

fn recv_msg(me: &Process, handle: u64, msg_ptr: u64, how: u64) -> SysResult {
    if how & !(sock::MSG_DONTWAIT | sock::MSG_PEEK | sock::MSG_CMSG_CLOEXEC) != 0 {
        return Err(Errno::Inval);
    }
    let mut msg: MsgHdr = usercopy::read_struct(msg_ptr)?;
    let file = local(me, handle)?;
    let socket = file.unix().expect("checked by local");
    let (list, total) = buffers(&msg)?;
    let mut data = vec![0u8; total.min(unix::CAPACITY as u64) as usize];
    let got = socket.recv(&mut data, how & sock::MSG_PEEK != 0, how & sock::MSG_DONTWAIT != 0)?;
    let mut at = 0;
    for v in &list {
        let n = (v.len as usize).min(got.len - at);
        usercopy::copy_to_user(v.base, &data[at..at + n])?;
        at += n;
    }
    let mut out = 0u32;
    msg.flags = if got.truncated { sock::MSG_TRUNC } else { 0 };
    for f in got.files {
        if out < msg.nfds {
            if let Ok(h) = install(me, f, how & sock::MSG_CMSG_CLOEXEC != 0) {
                usercopy::write_struct(msg.fds + out as u64 * 4, &(h as i32))?;
                out += 1;
                continue;
            }
        }
        msg.flags |= sock::MSG_CTRUNC; // no room: the file is closed
    }
    msg.nfds = out;
    usercopy::write_struct(msg_ptr, &msg)?;
    Ok(got.len as u64)
}

/// The socket calls (`sys::BIND` to `sys::GETSOCKOPT`) on a local socket.
pub fn socket_call(socket: &unix::UnixSocket, num: u64, a: [u64; 6]) -> SysResult {
    match num {
        sys::SENDTO => {
            if a[3] != 0 {
                return Err(Errno::IsConn);
            }
            if socket.seqpacket() && a[2] > unix::CAPACITY as u64 {
                return Err(Errno::MsgSize);
            }
            let mut data = vec![0u8; a[2].min(unix::CAPACITY as u64) as usize];
            usercopy::copy_from_user(a[1], &mut data)?;
            socket.send(&data, Vec::new(), a[4] & sock::MSG_DONTWAIT != 0).map(|n| n as u64)
        }
        sys::RECVFROM => {
            let mut data = vec![0u8; a[2].min(unix::CAPACITY as u64) as usize];
            let got = socket.recv(&mut data, a[4] & sock::MSG_PEEK != 0, a[4] & sock::MSG_DONTWAIT != 0)?;
            usercopy::copy_to_user(a[1], &data[..got.len])?;
            Ok(got.len as u64)
        }
        sys::SHUTDOWN => socket.shutdown(a[1]).map(|_| 0),
        sys::SOCKNAME => {
            // Local sockets have no names.
            if a[2] != 0 {
                usercopy::write_struct(a[2], &SockAddr::default())?;
            }
            Ok(0)
        }
        sys::SETSOCKOPT => match a[1] {
            sock::OPT_RCVTIMEO_MS | sock::OPT_SNDTIMEO_MS => {
                socket.set_timeout(a[1] == sock::OPT_RCVTIMEO_MS, a[2]);
                Ok(0)
            }
            _ => Err(Errno::OpNotSupp),
        },
        sys::GETSOCKOPT => match a[1] {
            sock::OPT_ERROR => Ok(0),
            sock::OPT_RCVTIMEO_MS | sock::OPT_SNDTIMEO_MS => Ok(socket.timeout(a[1] == sock::OPT_RCVTIMEO_MS)),
            _ => Err(Errno::OpNotSupp),
        },
        _ => Err(Errno::OpNotSupp),
    }
}
