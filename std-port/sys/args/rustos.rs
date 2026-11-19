pub use super::common::Args;
use crate::ffi::{CStr, OsString};
use crate::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

static ARGC: AtomicUsize = AtomicUsize::new(0);
static ARGV: AtomicPtr<*const u8> = AtomicPtr::new(crate::ptr::null_mut());

/// # Safety
/// `argv` must hold `argc` valid NUL-terminated strings that outlive the program.
pub unsafe fn init(argc: isize, argv: *const *const u8) {
    ARGC.store(argc as usize, Ordering::Relaxed);
    ARGV.store(argv as *mut _, Ordering::Relaxed);
}

pub fn args() -> Args {
    let argc = ARGC.load(Ordering::Relaxed);
    let argv = ARGV.load(Ordering::Relaxed);
    let mut v = Vec::with_capacity(argc);
    for i in 0..argc {
        // SAFETY: stored from the kernel-provided argv in `init`.
        let s = unsafe { CStr::from_ptr(*argv.add(i) as *const _) };
        // SAFETY: the bytes are an OS string by definition (rustos paths/args are UTF-8).
        v.push(unsafe { OsString::from_encoded_bytes_unchecked(s.to_bytes().to_vec()) });
    }
    Args::new(v)
}
