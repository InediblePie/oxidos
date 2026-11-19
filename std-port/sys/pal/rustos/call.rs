//! Raw system calls and thin typed wrappers.
use super::abi::{self, sys};
use crate::arch::asm;
use crate::io;

/// # Safety
/// The syscall must be valid for the given arguments (pointers must be valid, etc.).
#[inline(always)]
pub unsafe fn syscall(n: u64, a: [u64; 6]) -> i64 {
    let ret: i64;
    // SAFETY: forwarded to the caller; rcx/r11 are clobbered by `syscall`.
    unsafe {
        asm!("syscall",
            inlateout("rax") n as i64 => ret,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
            in("r10") a[3], in("r8") a[4], in("r9") a[5],
            lateout("rcx") _, lateout("r11") _,
            options(nostack));
    }
    ret
}

/// Convert a raw result into an `io::Result` (errors become OS errors carrying the errno).
#[inline]
pub fn cvt(raw: i64) -> io::Result<u64> {
    if raw >= 0 { Ok(raw as u64) } else { Err(io::Error::from_raw_os_error((-raw) as i32)) }
}

/// Call a syscall whose arguments are plain values or pointers derived from live references.
#[inline]
pub fn raw(n: u64, a: [u64; 6]) -> io::Result<u64> {
    // SAFETY: callers pass pointers derived from live references / valid buffers.
    cvt(unsafe { syscall(n, a) })
}

pub fn exit(code: i32) -> ! {
    // SAFETY: `exit` takes no pointers.
    unsafe { syscall(sys::EXIT, [code as u64, 0, 0, 0, 0, 0]) };
    // The kernel never returns from exit.
    loop {
        core::hint::spin_loop();
    }
}

pub fn thread_exit(stack: u64, len: u64) -> ! {
    // SAFETY: the kernel unmaps the range and ends the thread.
    unsafe { syscall(sys::THREAD_EXIT, [stack, len, 0, 0, 0, 0]) };
    loop {
        core::hint::spin_loop();
    }
}

pub fn yield_now() {
    let _ = raw(sys::YIELD, [0; 6]);
}

pub fn getpid() -> u64 {
    raw(sys::GETPID, [0; 6]).unwrap_or(0)
}

pub fn sleep_ms(ms: u64) {
    let _ = raw(sys::SLEEP_MS, [ms, 0, 0, 0, 0, 0]);
}

pub fn uptime_ms() -> u64 {
    raw(sys::UPTIME_MS, [0; 6]).unwrap_or(0)
}

/// Wall-clock milliseconds since the Unix epoch (`Err(NoSys)` if the machine has no valid RTC).
pub fn realtime_ms() -> io::Result<u64> {
    raw(sys::REALTIME_MS, [0; 6])
}

/// Nanoseconds on a kernel clock (`abi::clock::*`).
pub fn clock_ns(clock: u64) -> io::Result<u64> {
    raw(sys::CLOCK_NS, [clock, 0, 0, 0, 0, 0])
}

pub fn nanosleep(ns: u64) {
    let _ = raw(sys::NANOSLEEP, [ns, 0, 0, 0, 0, 0]);
}

pub fn map(len: usize) -> io::Result<*mut u8> {
    raw(sys::MAP, [len as u64, (abi::prot::READ | abi::prot::WRITE) as u64, 0, 0, 0, 0]).map(|a| a as *mut u8)
}

pub fn protect(addr: *mut u8, len: usize, prot: u32) {
    let _ = raw(sys::MPROTECT, [addr as u64, len as u64, prot as u64, 0, 0, 0]);
}

pub fn unmap(addr: *mut u8, len: usize) {
    let _ = raw(sys::UNMAP, [addr as u64, len as u64, 0, 0, 0, 0]);
}

/// Sleep while `*futex == expected`. `timeout_ms == FUTEX_NO_TIMEOUT` waits forever.
/// Returns `Err(TimedOut)` on timeout; other results (woken, value changed, interrupted) are `Ok`.
pub fn futex_wait(futex: *const u32, expected: u32, timeout_ms: u64) -> io::Result<()> {
    match raw(sys::FUTEX_WAIT, [futex as u64, expected as u64, timeout_ms, 0, 0, 0]) {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(abi::Errno::Again as i32) => Ok(()),
        Err(e) if e.raw_os_error() == Some(abi::Errno::Intr as i32) => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn futex_wake(futex: *const u32, count: u64) -> u64 {
    raw(sys::FUTEX_WAKE, [futex as u64, count, 0, 0, 0, 0]).unwrap_or(0)
}

pub fn read(fd: u32, buf: &mut [u8]) -> io::Result<usize> {
    raw(sys::READ, [fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]).map(|n| n as usize)
}

pub fn write(fd: u32, buf: &[u8]) -> io::Result<usize> {
    raw(sys::WRITE, [fd as u64, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0]).map(|n| n as usize)
}

pub fn close(fd: u32) {
    let _ = raw(sys::CLOSE, [fd as u64, 0, 0, 0, 0, 0]);
}

pub fn fstat(fd: u32) -> io::Result<abi::Stat> {
    let mut st = abi::Stat::default();
    raw(sys::FSTAT, [fd as u64, &mut st as *mut _ as u64, 0, 0, 0, 0])?;
    Ok(st)
}

/// The `StartInfo` of the running program, from the kernel (`START_INFO`), fetched once. Unlike
/// the copy `_start` receives this also works where std's start-up code did not run (a std
/// `cdylib` loaded into another program).
pub fn start_info() -> abi::StartInfo {
    use crate::sync::atomic::{AtomicU8, Ordering};
    // SAFETY: `StartInfo` is plain integers; all-zero is a valid value.
    static mut INFO: abi::StartInfo = unsafe { crate::mem::zeroed() };
    static STATE: AtomicU8 = AtomicU8::new(0); // 0 empty, 1 being written, 2 ready
    loop {
        match STATE.compare_exchange(0, 1, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => {
                let mut si: abi::StartInfo = Default::default();
                // SAFETY: `si` is a valid out-buffer of the given size.
                let _ = unsafe { syscall(sys::START_INFO, [&raw mut si as u64, crate::mem::size_of::<abi::StartInfo>() as u64, 0, 0, 0, 0]) };
                // SAFETY: only the thread that won the exchange writes, before publishing 2.
                unsafe { *(&raw mut INFO) = si };
                STATE.store(2, Ordering::Release);
                return si;
            }
            // SAFETY: published with Release above and never written again.
            Err(2) => return unsafe { *(&raw const INFO) },
            Err(_) => crate::hint::spin_loop(),
        }
    }
}

/// The fields `dynlink` (embedded as `super::dynlink`) needs.
pub fn start_view() -> super::dynlink::abi_view::StartView {
    let si = start_info();
    super::dynlink::abi_view::StartView {
        load_base: si.load_base,
        phdr: si.phdr,
        phnum: si.phnum,
        interp_base: si.interp_base,
        interp_phdr: si.interp_phdr,
        interp_phnum: si.interp_phnum,
    }
}
