//! Local communication (ADR 0027): `socketpair`, `sendmsg`/`recvmsg` with `SCM_RIGHTS`,
//! `memfd_create` and anonymous `shm_open`, `eventfd`, and `readv`/`writev`.
use crate::alloc::{free, malloc};
use crate::sys::{call, errno, set_errno};
use abi::{IoVec, MsgHdr, sock, sys as nr};
use core::ffi::{c_char, c_int, c_uint, c_void};
use core::ptr;

type ssize_t = isize;
type socklen_t = u32;

const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
const SOCK_DGRAM: c_int = 2;
const SOCK_SEQPACKET: c_int = 5;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2000000;
const SOL_SOCKET: c_int = 1;
const SCM_RIGHTS: c_int = 1;
const MSG_PEEK: c_int = 0x2;
const MSG_CTRUNC: c_int = 0x8;
const MSG_TRUNC: c_int = 0x20;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
const MSG_CMSG_CLOEXEC: c_int = 0x4000_0000;

const EBADF: c_int = 9;
const ENOMEM: c_int = 12;
const EINVAL: c_int = 22;
const ENOSYS: c_int = 38;
const EPROTONOSUPPORT: c_int = 93;
const EOPNOTSUPP: c_int = 95;
const EAFNOSUPPORT: c_int = 97;

fn fail(e: c_int) -> c_int {
    set_errno(e);
    -1
}

/// `struct msghdr` (the Linux layout).
#[repr(C)]
pub struct msghdr {
    msg_name: *mut c_void,
    msg_namelen: socklen_t,
    msg_iov: *mut IoVec,
    msg_iovlen: usize,
    msg_control: *mut u8,
    msg_controllen: usize,
    msg_flags: c_int,
}

/// `struct cmsghdr`; the data follows it.
#[repr(C)]
struct cmsghdr {
    cmsg_len: usize,
    cmsg_level: c_int,
    cmsg_type: c_int,
}

const HEADER: usize = size_of::<cmsghdr>();

const fn align(n: usize) -> usize {
    n.next_multiple_of(size_of::<usize>())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn socketpair(domain: c_int, kind: c_int, protocol: c_int, out: *mut [c_int; 2]) -> c_int {
    if domain != AF_UNIX {
        return fail(EAFNOSUPPORT);
    }
    if protocol != 0 {
        return fail(EPROTONOSUPPORT);
    }
    let kind_abi = match kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC) {
        SOCK_STREAM => sock::STREAM,
        // A connected datagram pair differs from a packet pair in nothing programs rely on.
        SOCK_SEQPACKET | SOCK_DGRAM => sock::SEQPACKET,
        _ => return fail(EINVAL),
    };
    let mut flags = 0u64;
    if kind & SOCK_NONBLOCK != 0 {
        flags |= abi::open::NONBLOCK as u64;
    }
    if kind & SOCK_CLOEXEC != 0 {
        flags |= sock::CLOEXEC as u64;
    }
    call(nr::SOCKETPAIR, [kind_abi, flags, out as u64, 0, 0, 0]) as c_int
}

/// The handles of the `SCM_RIGHTS` messages in `msg`, into `fds`; their number, or an errno.
unsafe fn rights(msg: &msghdr, fds: &mut [c_int; sock::MAX_PASSED]) -> Result<usize, c_int> {
    let mut n = 0;
    let mut at = 0;
    while !msg.msg_control.is_null() && at + HEADER <= msg.msg_controllen {
        // SAFETY: a header inside the caller's control buffer, read without assuming alignment.
        let h = unsafe { ptr::read_unaligned(msg.msg_control.add(at) as *const cmsghdr) };
        if h.cmsg_len < HEADER || h.cmsg_len > msg.msg_controllen - at {
            return Err(EINVAL);
        }
        if h.cmsg_level != SOL_SOCKET || h.cmsg_type != SCM_RIGHTS {
            return Err(EINVAL);
        }
        let count = (h.cmsg_len - HEADER) / size_of::<c_int>();
        if count > fds.len() - n {
            return Err(EINVAL);
        }
        // SAFETY: `count` ints lie within `cmsg_len`, checked above.
        unsafe { ptr::copy_nonoverlapping(msg.msg_control.add(at + HEADER), fds[n..].as_mut_ptr() as *mut u8, count * size_of::<c_int>()) };
        n += count;
        at += align(h.cmsg_len);
    }
    Ok(n)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sendmsg(fd: c_int, msg: *const msghdr, flags: c_int) -> ssize_t {
    if flags & !(MSG_DONTWAIT | MSG_NOSIGNAL) != 0 {
        return fail(EOPNOTSUPP) as ssize_t;
    }
    // SAFETY: the caller's header.
    let msg = unsafe { &*msg };
    let mut fds = [0; sock::MAX_PASSED];
    // SAFETY: the caller's control buffer.
    let n = match unsafe { rights(msg, &mut fds) } {
        Ok(n) => n,
        Err(e) => return fail(e) as ssize_t,
    };
    let Ok(iovlen) = u32::try_from(msg.msg_iovlen) else { return fail(EINVAL) as ssize_t };
    let header = MsgHdr { iov: msg.msg_iov as u64, iovlen, nfds: n as u32, fds: fds.as_ptr() as u64, flags: 0, _pad: 0 };
    let how = if flags & MSG_DONTWAIT != 0 { sock::MSG_DONTWAIT } else { 0 };
    let r = call(nr::SENDMSG, [fd as u64, &header as *const MsgHdr as u64, how, 0, 0, 0]);
    if r < 0 && errno() == EOPNOTSUPP && n == 0 {
        // An Internet socket: gather the buffers and send them as one.
        // SAFETY: the caller's buffers and address.
        return unsafe { gather_send(fd, msg, flags) };
    }
    r as ssize_t
}

unsafe fn iovecs<'a>(msg: &msghdr) -> &'a [IoVec] {
    // SAFETY: the caller's `msg_iov` array of `msg_iovlen` entries.
    if msg.msg_iovlen == 0 { &[] } else { unsafe { core::slice::from_raw_parts(msg.msg_iov, msg.msg_iovlen) } }
}

unsafe fn gather_send(fd: c_int, msg: &msghdr, flags: c_int) -> ssize_t {
    // SAFETY: the caller's buffers.
    let iov = unsafe { iovecs(msg) };
    let total: usize = iov.iter().map(|v| v.len as usize).sum();
    // SAFETY: freed below.
    let buf = unsafe { malloc(total.max(1)) } as *mut u8;
    if buf.is_null() {
        return fail(ENOMEM) as ssize_t;
    }
    let mut at = 0;
    for v in iov {
        // SAFETY: `buf` holds the sum of the lengths.
        unsafe { ptr::copy_nonoverlapping(v.base as *const u8, buf.add(at), v.len as usize) };
        at += v.len as usize;
    }
    // SAFETY: the buffer just filled and the caller's address.
    let r = unsafe { crate::net::sendto(fd, buf as *const c_void, total, flags, msg.msg_name, msg.msg_namelen) };
    // SAFETY: allocated above.
    unsafe { free(buf as *mut c_void) };
    r
}

unsafe fn scatter_receive(fd: c_int, msg: &mut msghdr, flags: c_int) -> ssize_t {
    // SAFETY: the caller's buffers.
    let iov = unsafe { iovecs(msg) };
    let total: usize = iov.iter().map(|v| v.len as usize).sum();
    // SAFETY: freed below.
    let buf = unsafe { malloc(total.max(1)) } as *mut u8;
    if buf.is_null() {
        return fail(ENOMEM) as ssize_t;
    }
    // SAFETY: a buffer of `total` bytes and the caller's address.
    let r = unsafe { crate::net::recvfrom(fd, buf as *mut c_void, total, flags, msg.msg_name, &mut msg.msg_namelen) };
    let mut at = 0;
    for v in iov {
        let n = (v.len as usize).min((r.max(0) as usize) - at);
        // SAFETY: within both buffers.
        unsafe { ptr::copy_nonoverlapping(buf.add(at), v.base as *mut u8, n) };
        at += n;
    }
    msg.msg_controllen = 0;
    msg.msg_flags = 0;
    // SAFETY: allocated above.
    unsafe { free(buf as *mut c_void) };
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn recvmsg(fd: c_int, msg: *mut msghdr, flags: c_int) -> ssize_t {
    if flags & !(MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL | MSG_CMSG_CLOEXEC) != 0 {
        return fail(EOPNOTSUPP) as ssize_t;
    }
    // SAFETY: the caller's header.
    let msg = unsafe { &mut *msg };
    let Ok(iovlen) = u32::try_from(msg.msg_iovlen) else { return fail(EINVAL) as ssize_t };
    let room = if msg.msg_control.is_null() { 0 } else { msg.msg_controllen.saturating_sub(HEADER) / size_of::<c_int>() };
    let mut fds = [0 as c_int; sock::MAX_PASSED];
    let mut header = MsgHdr { iov: msg.msg_iov as u64, iovlen, nfds: room.min(fds.len()) as u32, fds: fds.as_mut_ptr() as u64, flags: 0, _pad: 0 };
    let mut how = 0;
    if flags & MSG_PEEK != 0 {
        how |= sock::MSG_PEEK;
    }
    if flags & MSG_DONTWAIT != 0 {
        how |= sock::MSG_DONTWAIT;
    }
    if flags & MSG_CMSG_CLOEXEC != 0 {
        how |= sock::MSG_CMSG_CLOEXEC;
    }
    let r = call(nr::RECVMSG, [fd as u64, &mut header as *mut MsgHdr as u64, how, 0, 0, 0]);
    if r < 0 {
        if errno() == EOPNOTSUPP {
            // SAFETY: the caller's header.
            return unsafe { scatter_receive(fd, msg, flags & (MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL)) };
        }
        return -1;
    }
    let n = header.nfds as usize;
    msg.msg_controllen = if n == 0 {
        0
    } else {
        let len = HEADER + n * size_of::<c_int>();
        let h = cmsghdr { cmsg_len: len, cmsg_level: SOL_SOCKET, cmsg_type: SCM_RIGHTS };
        // SAFETY: `n <= room`, so the header and the handles fit in the control buffer.
        unsafe {
            ptr::write_unaligned(msg.msg_control as *mut cmsghdr, h);
            ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, msg.msg_control.add(HEADER), n * size_of::<c_int>());
        }
        align(len).min(msg.msg_controllen)
    };
    msg.msg_namelen = 0;
    msg.msg_flags = 0;
    if header.flags & sock::MSG_TRUNC != 0 {
        msg.msg_flags |= MSG_TRUNC;
    }
    if header.flags & sock::MSG_CTRUNC != 0 {
        msg.msg_flags |= MSG_CTRUNC;
    }
    r as ssize_t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn writev(fd: c_int, iov: *const IoVec, n: c_int) -> ssize_t {
    let Ok(n) = usize::try_from(n) else { return fail(EINVAL) as ssize_t };
    let msg = msghdr { msg_name: ptr::null_mut(), msg_namelen: 0, msg_iov: iov as *mut IoVec, msg_iovlen: n, msg_control: ptr::null_mut(), msg_controllen: 0, msg_flags: 0 };
    let none = [0 as c_int; 0];
    // A local socket takes the buffers as one message.
    let header = MsgHdr { iov: iov as u64, iovlen: n as u32, nfds: 0, fds: none.as_ptr() as u64, flags: 0, _pad: 0 };
    let r = call(nr::SENDMSG, [fd as u64, &header as *const MsgHdr as u64, 0, 0, 0, 0]);
    if r >= 0 || !matches!(errno(), EOPNOTSUPP | 88) {
        return r as ssize_t;
    }
    let mut done = 0;
    // SAFETY: the caller's buffers.
    for v in unsafe { iovecs(&msg) } {
        if v.len == 0 {
            continue;
        }
        let w = call(nr::WRITE, [fd as u64, v.base, v.len, 0, 0, 0]);
        if w < 0 {
            return if done > 0 { done } else { -1 };
        }
        done += w as ssize_t;
        if (w as u64) < v.len {
            break;
        }
    }
    done
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn readv(fd: c_int, iov: *const IoVec, n: c_int) -> ssize_t {
    let Ok(n) = usize::try_from(n) else { return fail(EINVAL) as ssize_t };
    let header = MsgHdr { iov: iov as u64, iovlen: n as u32, ..Default::default() };
    let mut h = header;
    let r = call(nr::RECVMSG, [fd as u64, &mut h as *mut MsgHdr as u64, 0, 0, 0, 0]);
    if r >= 0 || !matches!(errno(), EOPNOTSUPP | 88) {
        return r as ssize_t;
    }
    let msg = msghdr { msg_name: ptr::null_mut(), msg_namelen: 0, msg_iov: iov as *mut IoVec, msg_iovlen: n, msg_control: ptr::null_mut(), msg_controllen: 0, msg_flags: 0 };
    let mut done = 0;
    // SAFETY: the caller's buffers.
    for v in unsafe { iovecs(&msg) } {
        if v.len == 0 {
            continue;
        }
        let got = call(nr::READ, [fd as u64, v.base, v.len, 0, 0, 0]);
        if got < 0 {
            return if done > 0 { done } else { -1 };
        }
        done += got as ssize_t;
        if (got as u64) < v.len {
            break;
        }
    }
    done
}

// ---- select ------------------------------------------------------------------------------

/// `FD_SETSIZE` bits.
type fd_set = [u64; 16];

#[repr(C)]
pub struct timeval {
    sec: i64,
    usec: i64,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn select(n: c_int, read: *mut fd_set, write: *mut fd_set, except: *mut fd_set, timeout: *mut timeval) -> c_int {
    use abi::poll::{ERR, HUP, IN, NVAL, OUT};
    const MAX: usize = 1024;
    let Ok(n) = usize::try_from(n) else { return fail(EINVAL) };
    if n > MAX {
        return fail(EINVAL);
    }
    // SAFETY: each set is null or a caller's `fd_set`.
    let has = |set: *mut fd_set, fd: usize| !set.is_null() && unsafe { (*set)[fd / 64] } & (1 << (fd % 64)) != 0;
    // SAFETY: freed below.
    let list = unsafe { malloc(MAX * size_of::<abi::PollFd>()) } as *mut abi::PollFd;
    if list.is_null() {
        return fail(ENOMEM);
    }
    let mut count = 0;
    for fd in 0..n {
        let events = if has(read, fd) { IN } else { 0 } | if has(write, fd) { OUT } else { 0 };
        if events != 0 || has(except, fd) {
            // SAFETY: at most `n <= MAX` entries.
            unsafe { list.add(count).write(abi::PollFd { handle: fd as i32, events, revents: 0 }) };
            count += 1;
        }
    }
    let ms: i64 = if timeout.is_null() {
        -1
    } else {
        // SAFETY: the caller's timeout.
        let t = unsafe { &*timeout };
        t.sec.saturating_mul(1000).saturating_add((t.usec + 999) / 1000)
    };
    let r = call(nr::POLL, [list as u64, count as u64, ms as u64, 0, 0, 0]);
    let mut ready = 0;
    let mut bad = false;
    if r >= 0 {
        // SAFETY: the entries written above.
        let entries = unsafe { core::slice::from_raw_parts(list, count) };
        bad = entries.iter().any(|e| e.revents & NVAL != 0);
        if !bad {
            for set in [read, write, except] {
                if !set.is_null() {
                    // SAFETY: a caller's `fd_set`.
                    unsafe { *set = [0; 16] };
                }
            }
            for e in entries {
                let fd = e.handle as usize;
                for (set, wanted, mask) in [(read, IN, IN | HUP | ERR), (write, OUT, OUT | ERR)] {
                    if e.events & wanted != 0 && e.revents & mask != 0 {
                        // SAFETY: the bit was set in this set on entry, so it exists.
                        unsafe { (*set)[fd / 64] |= 1 << (fd % 64) };
                        ready += 1;
                    }
                }
            }
        }
    }
    // SAFETY: allocated above.
    unsafe { free(list as *mut c_void) };
    if bad {
        fail(EBADF)
    } else if r < 0 {
        -1
    } else {
        ready
    }
}

// ---- shared memory and event counters ------------------------------------------------------

const MFD_CLOEXEC: c_uint = 1;

#[unsafe(no_mangle)]
pub extern "C" fn memfd_create(_name: *const c_char, flags: c_uint) -> c_int {
    if flags & !MFD_CLOEXEC != 0 {
        return fail(EINVAL);
    }
    let abi = if flags & MFD_CLOEXEC != 0 { sock::CLOEXEC as u64 } else { 0 };
    call(nr::MEMFD, [abi, 0, 0, 0, 0, 0]) as c_int
}

/// `SHM_ANON` of `sys/mman.h`.
const SHM_ANON: usize = 1;

/// Only unnamed objects (`SHM_ANON`): there is no namespace of shared memory.
#[unsafe(no_mangle)]
pub extern "C" fn shm_open(name: *const c_char, _flags: c_int, _mode: c_uint) -> c_int {
    if name as usize != SHM_ANON {
        return fail(ENOSYS);
    }
    memfd_create(ptr::null(), MFD_CLOEXEC)
}

#[unsafe(no_mangle)]
pub extern "C" fn shm_unlink(_name: *const c_char) -> c_int {
    fail(ENOSYS)
}

#[unsafe(no_mangle)]
pub extern "C" fn eventfd(initial: c_uint, flags: c_int) -> c_int {
    if flags & !(1 | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return fail(EINVAL);
    }
    let mut abi_flags = 0;
    if flags & 1 != 0 {
        abi_flags |= abi::eventfd::SEMAPHORE;
    }
    if flags & SOCK_NONBLOCK != 0 {
        abi_flags |= abi::eventfd::NONBLOCK;
    }
    if flags & SOCK_CLOEXEC != 0 {
        abi_flags |= abi::eventfd::CLOEXEC;
    }
    call(nr::EVENTFD, [initial as u64, abi_flags, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn eventfd_read(fd: c_int, value: *mut u64) -> c_int {
    if value.is_null() {
        return fail(EBADF);
    }
    if call(nr::READ, [fd as u64, value as u64, 8, 0, 0, 0]) == 8 { 0 } else { -1 }
}

#[unsafe(no_mangle)]
pub extern "C" fn eventfd_write(fd: c_int, value: u64) -> c_int {
    if call(nr::WRITE, [fd as u64, &value as *const u64 as u64, 8, 0, 0, 0]) == 8 { 0 } else { -1 }
}
