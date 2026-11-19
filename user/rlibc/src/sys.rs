//! Raw syscalls and `errno`.
use abi::sys;
use core::arch::asm;
use core::ffi::c_int;

pub unsafe fn syscall(n: u64, a: [u64; 6]) -> i64 {
    let ret: i64;
    // SAFETY: forwarded to the caller, who passes valid pointers for the call.
    unsafe {
        asm!("syscall", inlateout("rax") n as i64 => ret,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("r10") a[3], in("r8") a[4], in("r9") a[5],
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    ret
}

#[thread_local]
static mut ERRNO: c_int = 0;

#[unsafe(no_mangle)]
pub extern "C" fn __errno_location() -> *mut c_int {
    // SAFETY: thread-local storage; only the address escapes.
    &raw mut ERRNO
}

pub fn set_errno(e: c_int) {
    // SAFETY: thread-local.
    unsafe { ERRNO = e };
}

pub fn errno() -> c_int {
    // SAFETY: thread-local.
    unsafe { ERRNO }
}

/// Run a syscall; on failure set `errno` (the kernel's codes are the POSIX numbers) and return -1.
pub fn call(n: u64, a: [u64; 6]) -> i64 {
    // SAFETY: callers pass pointers derived from live buffers.
    let r = unsafe { syscall(n, a) };
    if r < 0 {
        set_errno((-r) as c_int);
        -1
    } else {
        r
    }
}

pub fn write_all(fd: u32, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let n = call(sys::WRITE, [fd as u64, b.as_ptr() as u64, b.len() as u64, 0, 0, 0]);
        if n <= 0 {
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

pub fn exit(code: i32) -> ! {
    // SAFETY: exit takes no pointers.
    unsafe { syscall(sys::EXIT, [code as u64, 0, 0, 0, 0, 0]) };
    loop {}
}

/// Anonymous read/write memory.
pub fn map(len: usize) -> *mut u8 {
    let r = call(sys::MAP, [len as u64, (abi::prot::READ | abi::prot::WRITE) as u64, 0, 0, 0, 0]);
    if r < 0 { core::ptr::null_mut() } else { r as *mut u8 }
}

pub fn unmap(p: *mut u8, len: usize) {
    call(sys::UNMAP, [p as u64, len as u64, 0, 0, 0, 0]);
}

/// A tiny spin lock for the library's global state.
pub struct Spin(core::sync::atomic::AtomicBool);

impl Spin {
    pub const fn new() -> Spin {
        Spin(core::sync::atomic::AtomicBool::new(false))
    }
    pub fn lock(&self) {
        use core::sync::atomic::Ordering::*;
        while self.0.compare_exchange_weak(false, true, Acquire, Relaxed).is_err() {
            core::hint::spin_loop();
        }
    }
    pub fn unlock(&self) {
        self.0.store(false, core::sync::atomic::Ordering::Release);
    }
}
