//! User-space runtime for the pre-`std` era: raw syscalls, entry point, panic handler, printing.
#![no_std]
extern crate alloc;

pub mod io;
pub mod heap;

pub use abi;
use abi::{Errno, SysResult, sys};
use core::arch::asm;

/// # Safety
/// The syscall must be valid for the given arguments (pointers must be valid, etc.).
#[inline(always)]
pub unsafe fn syscall6(n: u64, a: [u64; 6]) -> i64 {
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

pub fn raw(n: u64, a: [u64; 6]) -> SysResult {
    // SAFETY: callers in this crate pass pointers derived from live references.
    abi::decode(unsafe { syscall6(n, a) })
}

pub fn exit(code: i32) -> ! {
    let _ = raw(sys::EXIT, [code as u64, 0, 0, 0, 0, 0]);
    loop {}
}

pub fn yield_now() {
    let _ = raw(sys::YIELD, [0; 6]);
}

pub fn getpid() -> u64 {
    raw(sys::GETPID, [0; 6]).unwrap_or(0)
}

pub fn write(fd: u32, buf: &[u8]) -> Result<usize, Errno> {
    raw(sys::WRITE, [fd as u64, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0]).map(|n| n as usize)
}

/// `core::fmt` sink that writes to a handle.
pub struct Out(pub u32);

impl core::fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let mut b = s.as_bytes();
        while !b.is_empty() {
            match write(self.0, b) {
                Ok(0) | Err(_) => return Err(core::fmt::Error),
                Ok(n) => b = &b[n..],
            }
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{ use core::fmt::Write; let _ = write!($crate::Out(1), $($arg)*); }};
}
#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {{ use core::fmt::Write; let _ = writeln!($crate::Out(1), $($arg)*); }};
}
#[macro_export]
macro_rules! eprintln {
    ($($arg:tt)*) => {{ use core::fmt::Write; let _ = writeln!($crate::Out(2), $($arg)*); }};
}

/// Command-line arguments as passed by the kernel (`argc`, NUL-terminated `argv`).
#[derive(Clone, Copy)]
pub struct Args {
    argc: usize,
    argv: *const *const u8,
}

impl Args {
    pub fn len(&self) -> usize {
        self.argc
    }
    pub fn is_empty(&self) -> bool {
        self.argc == 0
    }
    pub fn get(&self, i: usize) -> Option<&'static str> {
        if i >= self.argc {
            return None;
        }
        // SAFETY: the kernel built argv with `argc` valid NUL-terminated strings that live for the whole run.
        unsafe {
            let p = *self.argv.add(i);
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            core::str::from_utf8(core::slice::from_raw_parts(p, n)).ok()
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &'static str> + '_ {
        (0..self.argc).filter_map(|i| self.get(i))
    }
}

static ENVP: core::sync::atomic::AtomicPtr<*const u8> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// The environment the program was started with, as `NAME=value` strings.
pub fn env() -> impl Iterator<Item = &'static str> {
    let envp = ENVP.load(core::sync::atomic::Ordering::Relaxed) as *const *const u8;
    let mut i = 0;
    core::iter::from_fn(move || {
        if envp.is_null() {
            return None;
        }
        loop {
            // SAFETY: the kernel built envp as a NULL-terminated array of NUL-terminated
            // strings that live for the whole run.
            unsafe {
                let p = *envp.add(i);
                if p.is_null() {
                    return None;
                }
                i += 1;
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                if let Ok(s) = core::str::from_utf8(core::slice::from_raw_parts(p, n)) {
                    return Some(s);
                }
            }
        }
    })
}

/// Value of the environment variable `name`.
pub fn getenv(name: &str) -> Option<&'static str> {
    env().find_map(|e| e.strip_prefix(name)?.strip_prefix('='))
}

static LOAD_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Load bias of this program (0 for a fixed-address executable).
pub fn load_base() -> u64 {
    LOAD_BASE.load(core::sync::atomic::Ordering::Relaxed)
}

unsafe extern "Rust" {
    fn __user_main(args: Args) -> i32;
}

#[unsafe(no_mangle)]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8, info: *const abi::StartInfo) -> ! {
    // A position-independent program must patch its own pointers before anything reads them.
    // SAFETY: the kernel passes a valid StartInfo; `dynamic` is the program's own section (0 if static).
    unsafe {
        let info = &*info;
        LOAD_BASE.store(info.load_base, core::sync::atomic::Ordering::Relaxed);
        if info.interp_base == 0 && dynlink::relocate_self(info.load_base, info.dynamic).is_err() {
            exit(127);
        }
    }
    ENVP.store(envp as *mut *const u8, core::sync::atomic::Ordering::Relaxed);
    // SAFETY: `__user_main` is defined by the `entry!` macro of the program crate.
    let code = unsafe { __user_main(Args { argc, argv }) };
    exit(code)
}

/// Declare the program entry point: `entry!(main)` with `fn main(args: Args) -> i32`.
#[macro_export]
macro_rules! entry {
    ($f:path) => {
        #[unsafe(no_mangle)]
        pub fn __user_main(args: $crate::Args) -> i32 {
            $f(args)
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    eprintln!("panic: {info}");
    exit(101)
}
