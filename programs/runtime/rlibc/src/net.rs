//! Sockets and name lookup: `sys/socket.h`, `netinet/in.h`, `arpa/inet.h` and `netdb.h` over the
//! kernel's socket calls (ADR 0019). IPv4 TCP and UDP. The constants in the headers are the
//! Linux ones; this module translates addresses, flags and option numbers.
use crate::alloc::{free, malloc};
use crate::sys::{call, errno, set_errno};
use abi::{SockAddr, sock, sys as nr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

type socklen_t = u32;
type ssize_t = isize;

const AF_UNSPEC: c_int = 0;
const AF_INET: c_int = 2;

const SOCK_STREAM: c_int = 1;
const SOCK_DGRAM: c_int = 2;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2000000;

const IPPROTO_IP: c_int = 0;
const IPPROTO_TCP: c_int = 6;
const IPPROTO_UDP: c_int = 17;

const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const SO_ERROR: c_int = 4;
const SO_BROADCAST: c_int = 6;
const SO_SNDBUF: c_int = 7;
const SO_RCVBUF: c_int = 8;
const SO_KEEPALIVE: c_int = 9;
const SO_LINGER: c_int = 13;
const SO_REUSEPORT: c_int = 15;
const SO_RCVTIMEO: c_int = 20;
const SO_SNDTIMEO: c_int = 21;
const TCP_NODELAY: c_int = 1;
const IP_TTL: c_int = 2;

const MSG_PEEK: c_int = 0x2;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_WAITALL: c_int = 0x100;
const MSG_NOSIGNAL: c_int = 0x4000;

const EINVAL: c_int = 22;
const EDOM: c_int = 33;
const ENOSPC: c_int = 28;
const EFAULT: c_int = 14;
const ENOPROTOOPT: c_int = 92;
const EPROTONOSUPPORT: c_int = 93;
const EOPNOTSUPP: c_int = 95;
const EAFNOSUPPORT: c_int = 97;
const AF_INET6: c_int = 10;

fn fail(e: c_int) -> c_int {
    set_errno(e);
    -1
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sockaddr_in {
    family: u16,
    /// Network byte order.
    port: u16,
    addr: [u8; 4],
    zero: [u8; 8],
}

const SOCKADDR_LEN: socklen_t = size_of::<sockaddr_in>() as socklen_t;

fn to_c(a: SockAddr) -> sockaddr_in {
    sockaddr_in { family: AF_INET as u16, port: a.port.to_be(), addr: a.addr, zero: [0; 8] }
}

/// The caller's address as the kernel wants it.
unsafe fn address(p: *const c_void, len: socklen_t) -> Result<SockAddr, c_int> {
    if p.is_null() {
        return Err(EFAULT);
    }
    if len < SOCKADDR_LEN {
        return Err(EINVAL);
    }
    // SAFETY: `len` bytes of a `struct sockaddr`; it need not be aligned.
    let a = unsafe { ptr::read_unaligned(p as *const sockaddr_in) };
    if a.family != AF_INET as u16 {
        return Err(EAFNOSUPPORT);
    }
    Ok(SockAddr { addr: a.addr, port: u16::from_be(a.port), family: sock::AF_INET })
}

/// Give an address back the way `accept` and friends do: cut to the room there is, with the
/// real length in `*len`.
unsafe fn give_address(a: SockAddr, out: *mut c_void, len: *mut socklen_t) {
    if out.is_null() || len.is_null() {
        return;
    }
    let c = to_c(a);
    // SAFETY: the caller's buffer of `*len` bytes.
    unsafe {
        ptr::copy_nonoverlapping(&c as *const sockaddr_in as *const u8, out as *mut u8, (*len).min(SOCKADDR_LEN) as usize);
        *len = SOCKADDR_LEN;
    }
}

fn handle_flags(c: c_int) -> u64 {
    let mut f = 0;
    if c & SOCK_NONBLOCK != 0 {
        f |= abi::open::NONBLOCK as u64;
    }
    if c & SOCK_CLOEXEC != 0 {
        f |= sock::CLOEXEC as u64;
    }
    f
}

#[unsafe(no_mangle)]
pub extern "C" fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int {
    if domain != AF_INET {
        return fail(EAFNOSUPPORT);
    }
    let abi_kind = match (kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC), protocol) {
        (SOCK_STREAM, 0 | IPPROTO_TCP) => sock::STREAM,
        (SOCK_DGRAM, 0 | IPPROTO_UDP) => sock::DGRAM,
        (SOCK_STREAM | SOCK_DGRAM, _) => return fail(EPROTONOSUPPORT),
        _ => return fail(EINVAL),
    };
    call(nr::SOCKET, [abi_kind, handle_flags(kind), 0, 0, 0, 0]) as c_int
}

unsafe fn with_address(num: u64, fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    // SAFETY: the caller's address.
    match unsafe { address(addr, len) } {
        Ok(a) => call(num, [fd as u64, &a as *const SockAddr as u64, 0, 0, 0, 0]) as c_int,
        Err(e) => fail(e),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind(fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { with_address(nr::BIND, fd, addr, len) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn connect(fd: c_int, addr: *const c_void, len: socklen_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { with_address(nr::CONNECT, fd, addr, len) }
}

#[unsafe(no_mangle)]
pub extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    call(nr::LISTEN, [fd as u64, backlog.max(0) as u64, 0, 0, 0, 0]) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn accept4(fd: c_int, addr: *mut c_void, len: *mut socklen_t, flags: c_int) -> c_int {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return fail(EINVAL);
    }
    let mut a = SockAddr::default();
    let r = call(nr::ACCEPT, [fd as u64, &mut a as *mut SockAddr as u64, handle_flags(flags), 0, 0, 0]) as c_int;
    if r >= 0 {
        // SAFETY: the caller's out-pointers.
        unsafe { give_address(a, addr, len) };
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn accept(fd: c_int, addr: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { accept4(fd, addr, len, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sendto(fd: c_int, buf: *const c_void, n: usize, flags: c_int, to: *const c_void, len: socklen_t) -> ssize_t {
    if flags & !(MSG_DONTWAIT | MSG_NOSIGNAL) != 0 {
        return fail(EOPNOTSUPP) as ssize_t;
    }
    let to = if to.is_null() {
        None
    } else {
        // SAFETY: the caller's address.
        match unsafe { address(to, len) } {
            Ok(a) => Some(a),
            Err(e) => return fail(e) as ssize_t,
        }
    };
    let to = to.as_ref().map_or(0, |a| a as *const SockAddr as u64);
    let dontwait = if flags & MSG_DONTWAIT != 0 { sock::MSG_DONTWAIT } else { 0 };
    call(nr::SENDTO, [fd as u64, buf as u64, n as u64, to, dontwait, 0]) as ssize_t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn send(fd: c_int, buf: *const c_void, n: usize, flags: c_int) -> ssize_t {
    // SAFETY: forwarded.
    unsafe { sendto(fd, buf, n, flags, ptr::null(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn recvfrom(fd: c_int, buf: *mut c_void, n: usize, flags: c_int, from: *mut c_void, len: *mut socklen_t) -> ssize_t {
    if flags & !(MSG_PEEK | MSG_DONTWAIT | MSG_NOSIGNAL | MSG_WAITALL) != 0 {
        return fail(EOPNOTSUPP) as ssize_t;
    }
    let mut abi_flags = 0;
    if flags & MSG_PEEK != 0 {
        abi_flags |= sock::MSG_PEEK;
    }
    if flags & MSG_DONTWAIT != 0 {
        abi_flags |= sock::MSG_DONTWAIT;
    }
    let all = flags & MSG_WAITALL != 0 && flags & (MSG_PEEK | MSG_DONTWAIT) == 0;
    let mut a = SockAddr::default();
    let mut got = 0;
    loop {
        let r = call(nr::RECVFROM, [fd as u64, buf as u64 + got as u64, (n - got) as u64, &mut a as *mut SockAddr as u64, abi_flags, 0]);
        if r < 0 && got == 0 {
            return -1;
        }
        got += r.max(0) as usize;
        if !all || r <= 0 || got >= n {
            break;
        }
    }
    // SAFETY: the caller's out-pointers.
    unsafe { give_address(a, from, len) };
    got as ssize_t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn recv(fd: c_int, buf: *mut c_void, n: usize, flags: c_int) -> ssize_t {
    // SAFETY: forwarded.
    unsafe { recvfrom(fd, buf, n, flags, ptr::null_mut(), ptr::null_mut()) }
}

/// `SHUT_*` have the kernel's values.
#[unsafe(no_mangle)]
pub extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    call(nr::SHUTDOWN, [fd as u64, how as u64, 0, 0, 0, 0]) as c_int
}

unsafe fn name(fd: c_int, which: u64, out: *mut c_void, len: *mut socklen_t) -> c_int {
    let mut a = SockAddr::default();
    let r = call(nr::SOCKNAME, [fd as u64, which, &mut a as *mut SockAddr as u64, 0, 0, 0]) as c_int;
    if r >= 0 {
        // SAFETY: the caller's out-pointers.
        unsafe { give_address(a, out, len) };
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getsockname(fd: c_int, out: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { name(fd, sock::NAME_LOCAL, out, len) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getpeername(fd: c_int, out: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: forwarded.
    unsafe { name(fd, sock::NAME_PEER, out, len) }
}

/// Succeeds without doing anything, but only on a socket.
fn ignored(fd: c_int) -> c_int {
    let mut a = SockAddr::default();
    call(nr::SOCKNAME, [fd as u64, sock::NAME_LOCAL, &mut a as *mut SockAddr as u64, 0, 0, 0]) as c_int
}

fn set(fd: c_int, option: u64, value: u64) -> c_int {
    call(nr::SETSOCKOPT, [fd as u64, option, value, 0, 0, 0]) as c_int
}

#[repr(C)]
#[derive(Clone, Copy)]
struct timeval {
    sec: i64,
    usec: i64,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setsockopt(fd: c_int, level: c_int, option: c_int, value: *const c_void, len: socklen_t) -> c_int {
    if value.is_null() {
        return fail(EFAULT);
    }
    let int = || -> Result<c_int, c_int> {
        // SAFETY: at least an int, as checked.
        if len < 4 { Err(EINVAL) } else { Ok(unsafe { ptr::read_unaligned(value as *const c_int) }) }
    };
    let apply = |v: Result<c_int, c_int>, f: &dyn Fn(c_int) -> c_int| match v {
        Ok(v) => f(v),
        Err(e) => fail(e),
    };
    match (level, option) {
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => {
            if (len as usize) < size_of::<timeval>() {
                return fail(EINVAL);
            }
            // SAFETY: a `struct timeval`, as checked.
            let t = unsafe { ptr::read_unaligned(value as *const timeval) };
            if t.sec < 0 || !(0..1_000_000).contains(&t.usec) {
                return fail(EDOM);
            }
            let ms = (t.sec as u64).saturating_mul(1000).saturating_add((t.usec as u64).div_ceil(1000));
            set(fd, if option == SO_RCVTIMEO { sock::OPT_RCVTIMEO_MS } else { sock::OPT_SNDTIMEO_MS }, ms)
        }
        (SOL_SOCKET, SO_BROADCAST) => apply(int(), &|v| set(fd, sock::OPT_BROADCAST, (v != 0) as u64)),
        // A closed socket frees its port at once, and buffer sizes are the kernel's choice.
        (SOL_SOCKET, SO_REUSEADDR | SO_REUSEPORT | SO_SNDBUF | SO_RCVBUF) => apply(int(), &|_| ignored(fd)),
        // Only asking for what is already so.
        (SOL_SOCKET, SO_KEEPALIVE) => apply(int(), &|v| if v == 0 { ignored(fd) } else { fail(ENOPROTOOPT) }),
        // `struct linger { int l_onoff, l_linger; }`
        (SOL_SOCKET, SO_LINGER) => apply(int(), &|on| if on == 0 { ignored(fd) } else { fail(ENOPROTOOPT) }),
        (IPPROTO_TCP, TCP_NODELAY) => apply(int(), &|v| set(fd, sock::OPT_NODELAY, (v != 0) as u64)),
        (IPPROTO_IP, IP_TTL) => apply(int(), &|v| set(fd, sock::OPT_TTL, v as u64)),
        _ => fail(ENOPROTOOPT),
    }
}

unsafe fn give_value<T: Copy>(v: T, out: *mut c_void, len: *mut socklen_t) -> c_int {
    // SAFETY: the caller's buffer of `*len` bytes.
    unsafe {
        let n = (*len as usize).min(size_of::<T>());
        ptr::copy_nonoverlapping(&v as *const T as *const u8, out as *mut u8, n);
        *len = n as socklen_t;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getsockopt(fd: c_int, level: c_int, option: c_int, out: *mut c_void, len: *mut socklen_t) -> c_int {
    if out.is_null() || len.is_null() {
        return fail(EFAULT);
    }
    let abi_option = match (level, option) {
        (SOL_SOCKET, SO_ERROR) => sock::OPT_ERROR,
        (SOL_SOCKET, SO_BROADCAST) => sock::OPT_BROADCAST,
        (SOL_SOCKET, SO_RCVTIMEO) => sock::OPT_RCVTIMEO_MS,
        (SOL_SOCKET, SO_SNDTIMEO) => sock::OPT_SNDTIMEO_MS,
        (IPPROTO_TCP, TCP_NODELAY) => sock::OPT_NODELAY,
        (IPPROTO_IP, IP_TTL) => sock::OPT_TTL,
        _ => return fail(ENOPROTOOPT),
    };
    let v = call(nr::GETSOCKOPT, [fd as u64, abi_option, 0, 0, 0, 0]);
    if v < 0 {
        return -1;
    }
    // SAFETY: checked non-null above.
    unsafe {
        if matches!(option, SO_RCVTIMEO | SO_SNDTIMEO) && level == SOL_SOCKET {
            give_value(timeval { sec: v / 1000, usec: v % 1000 * 1000 }, out, len)
        } else {
            give_value(v as c_int, out, len)
        }
    }
}

// ---- arpa/inet.h -------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn htonl(v: u32) -> u32 {
    v.to_be()
}
#[unsafe(no_mangle)]
pub extern "C" fn htons(v: u16) -> u16 {
    v.to_be()
}
#[unsafe(no_mangle)]
pub extern "C" fn ntohl(v: u32) -> u32 {
    u32::from_be(v)
}
#[unsafe(no_mangle)]
pub extern "C" fn ntohs(v: u16) -> u16 {
    u16::from_be(v)
}

/// The numbers-and-dots forms `inet_aton` takes: `a`, `a.b`, `a.b.c`, `a.b.c.d`, each part
/// decimal, octal (`0...`) or hexadecimal (`0x...`); the last fills the remaining bytes.
fn aton(text: &str) -> Option<[u8; 4]> {
    let mut parts = [0u32; 4];
    let mut n = 0;
    for part in text.split('.') {
        let (digits, radix) = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (hex, 16)
        } else if part.len() > 1 && part.starts_with('0') {
            (&part[1..], 8)
        } else {
            (part, 10)
        };
        if n == 4 || digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(radix)) {
            return None;
        }
        parts[n] = u32::from_str_radix(digits, radix).ok()?;
        n += 1;
    }
    if n == 0 || parts[..n - 1].iter().any(|&p| p > 255) {
        return None;
    }
    let last_bytes = 5 - n;
    if last_bytes < 4 && parts[n - 1] >> (8 * last_bytes) != 0 {
        return None;
    }
    let mut value = parts[n - 1];
    for (i, &p) in parts[..n - 1].iter().enumerate() {
        value |= p << (24 - 8 * i);
    }
    Some(value.to_be_bytes())
}

/// A C string as text (empty if it is not UTF-8, which no address or name here accepts).
unsafe fn text<'a>(p: *const c_char) -> &'a str {
    // SAFETY: NUL-terminated string from the caller.
    unsafe {
        let n = crate::string::strlen(p);
        core::str::from_utf8(core::slice::from_raw_parts(p as *const u8, n)).unwrap_or("")
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn inet_aton(p: *const c_char, out: *mut [u8; 4]) -> c_int {
    // SAFETY: C string and optional out-pointer.
    unsafe {
        match aton(text(p)) {
            Some(a) => {
                if !out.is_null() {
                    *out = a;
                }
                1
            }
            None => 0,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn inet_addr(p: *const c_char) -> u32 {
    // SAFETY: C string.
    aton(unsafe { text(p) }).map_or(u32::MAX, u32::from_ne_bytes)
}

/// Write `a.b.c.d` and a NUL; returns the length without the NUL.
fn dotted(a: [u8; 4], out: &mut [u8; 16]) -> usize {
    let mut n = 0;
    for (i, mut b) in a.into_iter().enumerate() {
        if i > 0 {
            out[n] = b'.';
            n += 1;
        }
        let digits = if b >= 100 { 3 } else if b >= 10 { 2 } else { 1 };
        for d in (0..digits).rev() {
            out[n + d] = b'0' + b % 10;
            b /= 10;
        }
        n += digits;
    }
    out[n] = 0;
    n
}

#[thread_local]
static mut NTOA: [u8; 16] = [0; 16];

/// `struct in_addr` by value is a 32-bit integer in network order.
#[unsafe(no_mangle)]
pub extern "C" fn inet_ntoa(a: u32) -> *mut c_char {
    // SAFETY: thread-local buffer; only this function writes it.
    unsafe {
        let buffer = &raw mut NTOA;
        dotted(a.to_ne_bytes(), &mut *buffer);
        buffer as *mut c_char
    }
}

/// The text forms of both families. (There are no IPv6 sockets, but programs parse addresses to
/// judge them, and take any answer but 0 and 1 for success.)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn inet_pton(family: c_int, p: *const c_char, out: *mut u8) -> c_int {
    if family != AF_INET && family != AF_INET6 {
        return fail(EAFNOSUPPORT);
    }
    // SAFETY: C string and the caller's `in_addr` (4 bytes) or `in6_addr` (16).
    unsafe {
        let text = text(p);
        if family == AF_INET {
            let Some(a) = dns::parse_ipv4(text) else { return 0 };
            ptr::copy_nonoverlapping(a.as_ptr(), out, 4);
        } else {
            let Ok(a) = text.parse::<core::net::Ipv6Addr>() else { return 0 };
            ptr::copy_nonoverlapping(a.octets().as_ptr(), out, 16);
        }
    }
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn inet_ntop(family: c_int, src: *const u8, out: *mut c_char, size: socklen_t) -> *const c_char {
    let mut buffer = Text::default();
    match family {
        // SAFETY: the caller's `in_addr`.
        AF_INET => buffer.len = dotted(unsafe { *src.cast::<[u8; 4]>() }, (&mut buffer.bytes[..16]).try_into().unwrap()),
        AF_INET6 => {
            // SAFETY: the caller's `in6_addr`.
            let a = core::net::Ipv6Addr::from(unsafe { *src.cast::<[u8; 16]>() });
            let _ = core::fmt::Write::write_fmt(&mut buffer, format_args!("{a}"));
        }
        _ => {
            set_errno(EAFNOSUPPORT);
            return ptr::null();
        }
    }
    let n = buffer.len;
    if n >= size as usize {
        set_errno(ENOSPC);
        return ptr::null();
    }
    // SAFETY: `size` bytes at `out`, and `n + 1` fit.
    unsafe {
        ptr::copy_nonoverlapping(buffer.bytes.as_ptr(), out as *mut u8, n);
        *out.add(n) = 0;
    }
    out
}

/// Room for the longest address as text.
struct Text {
    bytes: [u8; 46],
    len: usize,
}

impl Default for Text {
    fn default() -> Text {
        Text { bytes: [0; 46], len: 0 }
    }
}

impl core::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        self.bytes.get_mut(self.len..end).ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

// ---- netdb.h -----------------------------------------------------------------------------------

const AI_PASSIVE: c_int = 1;
const AI_CANONNAME: c_int = 2;
const AI_NUMERICHOST: c_int = 4;
const AI_V4MAPPED: c_int = 8;
const AI_ALL: c_int = 0x10;
const AI_ADDRCONFIG: c_int = 0x20;
const AI_NUMERICSERV: c_int = 0x400;

const EAI_BADFLAGS: c_int = -1;
const EAI_NONAME: c_int = -2;
const EAI_OVERFLOW: c_int = -12;
const EAI_AGAIN: c_int = -3;
const EAI_FAIL: c_int = -4;
const EAI_FAMILY: c_int = -6;
const EAI_SOCKTYPE: c_int = -7;
const EAI_SERVICE: c_int = -8;
const EAI_MEMORY: c_int = -10;

#[repr(C)]
pub struct addrinfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: socklen_t,
    addr: *mut sockaddr_in,
    canonname: *mut c_char,
    next: *mut addrinfo,
}

/// One list entry and what it points to, in one allocation.
#[repr(C)]
struct Entry {
    info: addrinfo,
    addr: sockaddr_in,
    // The canonical name, if any, follows.
}

/// The contents of a small file (cut at the buffer's size), or empty.
fn read_file<'a>(path: &str, buffer: &'a mut [u8]) -> &'a str {
    let fd = call(nr::OPEN, [path.as_ptr() as u64, path.len() as u64, abi::open::READ as u64, 0, 0, 0]);
    if fd < 0 {
        return "";
    }
    let mut n = 0;
    while n < buffer.len() {
        let r = call(nr::READ, [fd as u64, buffer[n..].as_mut_ptr() as u64, (buffer.len() - n) as u64, 0, 0, 0]);
        if r <= 0 {
            break;
        }
        n += r as usize;
    }
    call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
    core::str::from_utf8(&buffer[..n]).unwrap_or("")
}

struct Addresses {
    list: [[u8; 4]; dns::MAX_ADDRS],
    n: usize,
}

impl Addresses {
    fn one(a: [u8; 4]) -> Addresses {
        let mut list = [[0; 4]; dns::MAX_ADDRS];
        list[0] = a;
        Addresses { list, n: 1 }
    }
}

/// One query to one server; `None` if no usable answer came.
fn ask(server: [u8; 4], host: &str) -> Option<Result<Addresses, dns::Error>> {
    let mut id = [0u8; 2];
    let mut random = [0u8; 2];
    let path = "/dev/random";
    let fd = call(nr::OPEN, [path.as_ptr() as u64, path.len() as u64, abi::open::READ as u64, 0, 0, 0]);
    if fd >= 0 {
        if call(nr::READ, [fd as u64, random.as_mut_ptr() as u64, 2, 0, 0, 0]) == 2 {
            id = random;
        }
        call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
    }
    let mut query = [0u8; dns::MAX_PACKET];
    let len = match dns::build_query(u16::from_be_bytes(id), host, &mut query) {
        Ok(len) => len,
        Err(e) => return Some(Err(e)),
    };
    let s = call(nr::SOCKET, [sock::DGRAM, sock::CLOEXEC as u64, 0, 0, 0, 0]);
    if s < 0 {
        return None;
    }
    let s = s as u64;
    let to = SockAddr { addr: server, port: dns::PORT, family: sock::AF_INET };
    let mut answer = None;
    let sent = call(nr::CONNECT, [s, &to as *const SockAddr as u64, 0, 0, 0, 0]) >= 0
        && call(nr::SETSOCKOPT, [s, sock::OPT_RCVTIMEO_MS, 2000, 0, 0, 0]) >= 0
        && call(nr::SENDTO, [s, query.as_ptr() as u64, len as u64, 0, 0, 0]) >= 0;
    while sent {
        let mut reply = [0u8; sock::MAX_DATAGRAM];
        let n = call(nr::RECVFROM, [s, reply.as_mut_ptr() as u64, reply.len() as u64, 0, 0, 0]);
        if n < 0 {
            break;
        }
        let mut found = Addresses { list: [[0; 4]; dns::MAX_ADDRS], n: 0 };
        match dns::parse_response(&reply[..n as usize], &query[..len], &mut found.list) {
            Ok(count) => {
                found.n = count;
                answer = Some(Ok(found));
                break;
            }
            Err(dns::Error::NotOurs) => {}
            Err(e) => {
                answer = Some(Err(e));
                break;
            }
        }
    }
    call(nr::CLOSE, [s, 0, 0, 0, 0, 0]);
    answer
}

/// `/etc/hosts`, `localhost`, then the servers of `/etc/resolv.conf`, as `std` does it.
fn resolve(host: &str) -> Result<Addresses, c_int> {
    let mut buffer = [0u8; 4096];
    if let Some(a) = dns::hosts_lookup(read_file("/etc/hosts", &mut buffer), host) {
        return Ok(Addresses::one(a));
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(Addresses::one([127, 0, 0, 1]));
    }
    let mut buffer = [0u8; 1024];
    let conf = read_file("/etc/resolv.conf", &mut buffer);
    // Two rounds over the servers: a datagram may simply be lost.
    for _ in 0..2 {
        let mut n = 0;
        while let Some(server) = dns::resolv_server(conf, n) {
            n += 1;
            match ask(server, host) {
                Some(Ok(found)) if found.n > 0 => return Ok(found),
                Some(Ok(_)) | Some(Err(dns::Error::NoSuchName | dns::Error::BadName)) => return Err(EAI_NONAME),
                _ => {} // no answer, or a useless one: the next server
            }
        }
        if n == 0 {
            break;
        }
    }
    Err(EAI_AGAIN)
}

/// The service names known here (there is no `/etc/services`), all over TCP except `domain`,
/// which is UDP too.
const SERVICES: [(&CStr, u16); 7] = [(c"domain", 53), (c"ftp", 21), (c"http", 80), (c"https", 443), (c"smtp", 25), (c"ssh", 22), (c"telnet", 23)];

/// A port number, or one of the well-known service names.
fn port_of(service: &str, numeric_only: bool) -> Option<u16> {
    if !service.is_empty() && service.bytes().all(|b| b.is_ascii_digit()) {
        return service.parse().ok();
    }
    if numeric_only {
        return None;
    }
    SERVICES.into_iter().find(|(name, _)| name.to_bytes() == service.as_bytes()).map(|(_, port)| port)
}

#[repr(C)]
pub struct servent {
    name: *const c_char,
    aliases: *mut *mut c_char,
    /// Network byte order.
    port: c_int,
    proto: *const c_char,
}

#[thread_local]
static mut NO_ALIASES: [*mut c_char; 1] = [ptr::null_mut()];
#[thread_local]
static mut SERVENT: servent = servent { name: ptr::null(), aliases: ptr::null_mut(), port: 0, proto: ptr::null() };

/// The `SERVICES` entry as a `servent`, if it is offered over `proto` (`NULL`: any).
unsafe fn service_entry(name: &'static CStr, port: u16, proto: *const c_char) -> *mut servent {
    // SAFETY: an optional C string.
    let proto = (!proto.is_null()).then(|| unsafe { text(proto) });
    let proto = match proto {
        None | Some("tcp") => c"tcp",
        Some("udp") if port == 53 => c"udp",
        Some(_) => return ptr::null_mut(),
    };
    // SAFETY: thread-local results, valid until the next call on this thread.
    unsafe {
        let entry = &raw mut SERVENT;
        entry.write(servent { name: name.as_ptr(), aliases: &raw mut NO_ALIASES as *mut *mut c_char, port: c_int::from(port.to_be()), proto: proto.as_ptr() });
        entry
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getservbyname(name: *const c_char, proto: *const c_char) -> *mut servent {
    // SAFETY: C strings.
    unsafe {
        let name = text(name);
        match SERVICES.into_iter().find(|(n, _)| n.to_bytes() == name.as_bytes()) {
            Some((n, port)) => service_entry(n, port, proto),
            None => ptr::null_mut(),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getservbyport(port: c_int, proto: *const c_char) -> *mut servent {
    let port = u16::from_be(port as u16);
    match SERVICES.into_iter().find(|(_, p)| *p == port) {
        // SAFETY: an optional C string.
        Some((n, port)) => unsafe { service_entry(n, port, proto) },
        None => ptr::null_mut(),
    }
}

#[repr(C)]
pub struct hostent {
    name: *mut c_char,
    aliases: *mut *mut c_char,
    addrtype: c_int,
    length: c_int,
    addr_list: *mut *mut c_char,
}

#[thread_local]
static mut H_ERRNO: c_int = 0;
#[thread_local]
static mut HOSTENT: hostent = hostent { name: ptr::null_mut(), aliases: ptr::null_mut(), addrtype: 0, length: 0, addr_list: ptr::null_mut() };
#[thread_local]
static mut HOST_NAME: [u8; 256] = [0; 256];
#[thread_local]
static mut HOST_ADDRS: [[u8; 4]; dns::MAX_ADDRS] = [[0; 4]; dns::MAX_ADDRS];
#[thread_local]
static mut HOST_LIST: [*mut c_char; dns::MAX_ADDRS + 1] = [ptr::null_mut(); dns::MAX_ADDRS + 1];

const HOST_NOT_FOUND: c_int = 1;
const TRY_AGAIN: c_int = 2;

#[unsafe(no_mangle)]
pub extern "C" fn __h_errno_location() -> *mut c_int {
    &raw mut H_ERRNO
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gethostbyname(name: *const c_char) -> *mut hostent {
    // SAFETY: C string.
    let name = unsafe { text(name) };
    let found = match aton(name) {
        Some(a) => Ok(Addresses::one(a)),
        None if name.is_empty() || name.len() > 255 => Err(EAI_NONAME),
        None => resolve(name),
    };
    // SAFETY: thread-local results, valid until the next call on this thread; `n` is at most
    // `MAX_ADDRS` and the name fits.
    unsafe {
        let found = match found {
            Ok(f) => f,
            Err(e) => {
                H_ERRNO = if e == EAI_AGAIN { TRY_AGAIN } else { HOST_NOT_FOUND };
                return ptr::null_mut();
            }
        };
        let text = &raw mut HOST_NAME as *mut u8;
        ptr::copy_nonoverlapping(name.as_ptr(), text, name.len());
        *text.add(name.len()) = 0;
        let addresses = &raw mut HOST_ADDRS as *mut [u8; 4];
        let list = &raw mut HOST_LIST as *mut *mut c_char;
        for (i, &a) in found.list[..found.n].iter().enumerate() {
            *addresses.add(i) = a;
            *list.add(i) = addresses.add(i) as *mut c_char;
        }
        *list.add(found.n) = ptr::null_mut();
        let entry = &raw mut HOSTENT;
        entry.write(hostent { name: text as *mut c_char, aliases: &raw mut NO_ALIASES as *mut *mut c_char, addrtype: AF_INET, length: 4, addr_list: list });
        entry
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn hstrerror(e: c_int) -> *const c_char {
    match e {
        HOST_NOT_FOUND => c"unknown host",
        TRY_AGAIN => c"host name lookup failure",
        _ => c"unknown name resolution error",
    }
    .as_ptr()
}

const NI_NUMERICSERV: c_int = 0x2;
const NI_NAMEREQD: c_int = 0x8;
const NI_DGRAM: c_int = 0x10;

/// Copy a name and its NUL into a buffer of `size` bytes.
unsafe fn give_name(name: &[u8], out: *mut c_char, size: socklen_t) -> Result<(), c_int> {
    if name.len() >= size as usize {
        return Err(EAI_OVERFLOW);
    }
    // SAFETY: `size` bytes at `out`, and the name and its NUL fit.
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr(), out as *mut u8, name.len());
        *(out as *mut u8).add(name.len()) = 0;
    }
    Ok(())
}

/// There is no reverse lookup: the host is always the dotted address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getnameinfo(sa: *const c_void, salen: socklen_t, host: *mut c_char, hostlen: socklen_t, serv: *mut c_char, servlen: socklen_t, flags: c_int) -> c_int {
    // SAFETY: the caller's address.
    let a = match unsafe { address(sa, salen) } {
        Ok(a) => a,
        Err(_) => return EAI_FAMILY,
    };
    if !host.is_null() && hostlen > 0 {
        if flags & NI_NAMEREQD != 0 {
            return EAI_NONAME;
        }
        let mut buffer = [0u8; 16];
        let n = dotted(a.addr, &mut buffer);
        // SAFETY: the caller's buffer of `hostlen` bytes.
        if let Err(e) = unsafe { give_name(&buffer[..n], host, hostlen) } {
            return e;
        }
    }
    if !serv.is_null() && servlen > 0 {
        let known = SERVICES.into_iter().find(|&(_, p)| p == a.port && flags & NI_NUMERICSERV == 0 && (flags & NI_DGRAM == 0 || p == 53));
        let mut digits = [0u8; 5];
        let name: &[u8] = match known {
            Some((name, _)) => name.to_bytes(),
            None => {
                let mut port = a.port;
                let mut at = digits.len();
                loop {
                    at -= 1;
                    digits[at] = b'0' + (port % 10) as u8;
                    port /= 10;
                    if port == 0 {
                        break;
                    }
                }
                &digits[at..]
            }
        };
        // SAFETY: the caller's buffer of `servlen` bytes.
        if let Err(e) = unsafe { give_name(name, serv, servlen) } {
            return e;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getaddrinfo(node: *const c_char, service: *const c_char, hints: *const addrinfo, result: *mut *mut addrinfo) -> c_int {
    let saved = errno();
    // SAFETY: the caller's strings and hints.
    let (node, service, hints) = unsafe { ((!node.is_null()).then(|| text(node)), (!service.is_null()).then(|| text(service)), hints.as_ref()) };
    let (flags, family, socktype, protocol) = hints.map_or((0, AF_UNSPEC, 0, 0), |h| (h.flags, h.family, h.socktype, h.protocol));
    if flags & !(AI_PASSIVE | AI_CANONNAME | AI_NUMERICHOST | AI_NUMERICSERV | AI_V4MAPPED | AI_ALL | AI_ADDRCONFIG) != 0 {
        return EAI_BADFLAGS;
    }
    if family != AF_UNSPEC && family != AF_INET {
        return EAI_FAMILY;
    }
    // Which (socket type, protocol) pairs to answer with.
    let kinds: &[(c_int, c_int)] = match (socktype, protocol) {
        (0, 0) => &[(SOCK_STREAM, IPPROTO_TCP), (SOCK_DGRAM, IPPROTO_UDP)],
        (SOCK_STREAM, 0 | IPPROTO_TCP) | (0, IPPROTO_TCP) => &[(SOCK_STREAM, IPPROTO_TCP)],
        (SOCK_DGRAM, 0 | IPPROTO_UDP) | (0, IPPROTO_UDP) => &[(SOCK_DGRAM, IPPROTO_UDP)],
        _ => return EAI_SOCKTYPE,
    };
    if node.is_none() && service.is_none() {
        return EAI_NONAME;
    }
    let port = match service {
        None => 0,
        Some(s) => match port_of(s, flags & AI_NUMERICSERV != 0) {
            Some(p) => p,
            None => return EAI_SERVICE,
        },
    };
    let found = match node {
        None => Ok(Addresses::one(if flags & AI_PASSIVE != 0 { [0; 4] } else { [127, 0, 0, 1] })),
        Some(n) => match aton(n) {
            Some(a) => Ok(Addresses::one(a)),
            None if flags & AI_NUMERICHOST != 0 || n.is_empty() => Err(EAI_NONAME),
            None => resolve(n),
        },
    };
    let found = match found {
        Ok(f) => f,
        Err(e) => return e,
    };
    set_errno(saved);
    let canonical = node.filter(|_| flags & AI_CANONNAME != 0);
    let mut head: *mut addrinfo = ptr::null_mut();
    let mut tail: *mut *mut addrinfo = &mut head;
    for &address in &found.list[..found.n] {
        for &(socktype, protocol) in kinds {
            let name = canonical.filter(|_| head.is_null());
            let size = size_of::<Entry>() + name.map_or(0, |n| n.len() + 1);
            // SAFETY: a fresh block of the size just computed; `tail` points into the list.
            unsafe {
                let entry = malloc(size) as *mut Entry;
                if entry.is_null() {
                    freeaddrinfo(head);
                    return EAI_MEMORY;
                }
                let canonname = match name {
                    Some(n) => {
                        let at = (entry as *mut u8).add(size_of::<Entry>());
                        ptr::copy_nonoverlapping(n.as_ptr(), at, n.len());
                        *at.add(n.len()) = 0;
                        at as *mut c_char
                    }
                    None => ptr::null_mut(),
                };
                entry.write(Entry {
                    info: addrinfo { flags, family: AF_INET, socktype, protocol, addrlen: SOCKADDR_LEN, addr: ptr::null_mut(), canonname, next: ptr::null_mut() },
                    addr: to_c(SockAddr { addr: address, port, family: sock::AF_INET }),
                });
                (*entry).info.addr = &raw mut (*entry).addr;
                *tail = &raw mut (*entry).info;
                tail = &raw mut (*entry).info.next;
            }
        }
    }
    if head.is_null() {
        return EAI_FAIL;
    }
    // SAFETY: the caller's out-pointer.
    unsafe { *result = head };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn freeaddrinfo(mut list: *mut addrinfo) {
    while !list.is_null() {
        // SAFETY: each node is the start of one `malloc`ed `Entry`.
        unsafe {
            let next = (*list).next;
            free(list as *mut c_void);
            list = next;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gai_strerror(e: c_int) -> *const c_char {
    match e {
        0 => c"success",
        EAI_BADFLAGS => c"invalid flags",
        EAI_NONAME => c"name or service not known",
        EAI_AGAIN => c"temporary failure in name resolution",
        EAI_FAIL => c"name resolution failed",
        EAI_FAMILY => c"address family not supported",
        EAI_SOCKTYPE => c"socket type not supported",
        EAI_SERVICE => c"service not supported for this socket type",
        EAI_MEMORY => c"out of memory",
        _ => c"unknown name resolution error",
    }
    .as_ptr()
}
