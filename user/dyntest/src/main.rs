//! Dynamically linked test program (M17): `PT_INTERP=/lib/ld-rustos.so`, `DT_NEEDED=libplug.so`.
#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};
use libsys::{Args, println};

unsafe extern "C" {
    fn plug_add(a: i64, b: i64) -> i64;
    fn plug_bump() -> u64;
    fn plug_table(i: usize, x: i64) -> i64;
    fn plug_tls_inc() -> u64;
    fn plug_inited() -> u64;
    static PLUG_COUNTER: core::sync::atomic::AtomicU64;
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

macro_rules! check {
    ($c:expr) => {
        if !$c {
            println!("FAILED: {}", stringify!($c));
            return 1;
        }
    };
}

fn main(_args: Args) -> i32 {
    // SAFETY: calls into libplug.so / the interpreter, resolved at load time.
    unsafe {
        check!(plug_add(2, 3) == 5);
        check!(plug_inited() == 1); // init_array ran before main
        check!(plug_bump() == 42);
        check!(PLUG_COUNTER.load(core::sync::atomic::Ordering::SeqCst) == 42); // GLOB_DAT data access
        check!(plug_table(0, 5) == -5 && plug_table(1, 5) == 10); // RELATIVE relocs inside the library
        check!(plug_tls_inc() == 101 && plug_tls_inc() == 102); // general-dynamic TLS

        let f = dlsym(core::ptr::null_mut(), c"plug_add".as_ptr());
        check!(f as usize == plug_add as *const () as usize);
        check!(dlsym(core::ptr::null_mut(), c"no_such_symbol".as_ptr()).is_null());
        check!(!dlerror().is_null());
        check!(dlerror().is_null()); // cleared by the previous call

        let h = dlopen(c"libplug2.so".as_ptr(), 0);
        check!(!h.is_null());
        let answer = dlsym(h, c"plug2_answer".as_ptr());
        check!(!answer.is_null());
        let answer: extern "C" fn() -> i64 = core::mem::transmute(answer);
        check!(answer() == 42);
        check!(dlclose(h) == 0);

        check!(dlopen(c"libnothing.so".as_ptr(), 0).is_null());
        check!(!dlerror().is_null());
    }
    println!("dyntest ok base={:#x}", libsys::load_base());
    9
}

libsys::entry!(main);
