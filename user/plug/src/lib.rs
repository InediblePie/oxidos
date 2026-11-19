//! `libplug.so`: shared-library test fixture (data, code, init array, relative relocations,
//! thread-local storage).
#![no_std]
#![feature(thread_local)]

use core::sync::atomic::{AtomicU64, Ordering};

#[unsafe(no_mangle)]
pub static PLUG_COUNTER: AtomicU64 = AtomicU64::new(41);
static INITED: AtomicU64 = AtomicU64::new(0);

#[thread_local]
static mut TL_VALUE: u64 = 100;

// Absolute addresses in data: needs R_X86_64_RELATIVE when the library is loaded.
static TABLE: [fn(i64) -> i64; 2] = [neg, twice];
fn neg(x: i64) -> i64 {
    -x
}
fn twice(x: i64) -> i64 {
    x * 2
}

#[unsafe(no_mangle)]
pub extern "C" fn plug_add(a: i64, b: i64) -> i64 {
    a + b
}

#[unsafe(no_mangle)]
pub extern "C" fn plug_bump() -> u64 {
    PLUG_COUNTER.fetch_add(1, Ordering::SeqCst) + 1
}

#[unsafe(no_mangle)]
pub extern "C" fn plug_table(i: usize, x: i64) -> i64 {
    TABLE[i](x)
}

#[unsafe(no_mangle)]
pub extern "C" fn plug_tls_inc() -> u64 {
    // SAFETY: thread-local, so no other thread aliases it.
    unsafe {
        TL_VALUE += 1;
        TL_VALUE
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn plug_inited() -> u64 {
    INITED.load(Ordering::SeqCst)
}

extern "C" fn init() {
    INITED.store(1, Ordering::SeqCst);
}

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = init;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
