//! A plugin written against `std`, loaded at run time with `std::os::rustos::dl` (M17).
//! It uses the allocator, formatting, collections and thread-local storage.
use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! {
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// Writes "hello <name> #<call>" into `out` and returns its length (or 0 if too small).
///
/// # Safety
/// `name`/`out` must be valid for `name_len`/`out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn stdplug_greet(name: *const u8, name_len: usize, out: *mut u8, out_len: usize) -> usize {
    // SAFETY: per the contract.
    let name = unsafe { std::str::from_utf8(std::slice::from_raw_parts(name, name_len)) }.unwrap_or("?");
    let n = CALLS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    let mut words = BTreeMap::new();
    for w in format!("hello {name} #{n}").split(' ') {
        words.insert(w.len(), w.to_string());
    }
    let s = format!("hello {name} #{n} ({} distinct lengths)", words.len());
    if s.len() > out_len {
        return 0;
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), out, s.len()) };
    s.len()
}

/// Calls `f(x)` and adds one. A panic in `f` unwinds through this frame, so the caller's unwinder
/// must find this library's unwind tables (`dl_iterate_phdr` across objects).
///
/// # Safety
/// `f` must be safe to call.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "C-unwind" fn stdplug_call(f: extern "C-unwind" fn(u32) -> u32, x: u32) -> u32 {
    let r = f(std::hint::black_box(x));
    std::hint::black_box(r) + 1
}
