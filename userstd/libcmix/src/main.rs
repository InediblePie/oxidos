//! A std program linked with the C library (`libc.a`), the configuration rustc and cargo run in.
//! std's start-up code runs, not the C library's, so everything the C library needs at run time
//! (its environment, the TLS template for `pthread_create`, `dl_iterate_phdr` for the unwinder)
//! must come from the kernel (`START_INFO`), not from `__libc_start`.
use std::ffi::{CStr, c_char, c_int, c_void};

unsafe extern "C" {
    fn getenv(name: *const c_char) -> *const c_char;
    fn pthread_create(t: *mut usize, attr: *const c_void, f: extern "C" fn(*mut c_void) -> *mut c_void, arg: *mut c_void) -> c_int;
    fn pthread_join(t: usize, ret: *mut *mut c_void) -> c_int;
    fn dl_iterate_phdr(cb: extern "C" fn(*mut c_void, usize, *mut c_void) -> c_int, data: *mut c_void) -> c_int;
}

thread_local! {
    static TLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0x5eed) };
}

extern "C" fn in_c_thread(arg: *mut c_void) -> *mut c_void {
    // A thread started by the C library: its TLS block must be a fresh copy of the template.
    let v = TLS.with(|t| {
        let v = t.get();
        t.set(99);
        v
    });
    (v + arg as u64) as *mut c_void
}

extern "C" fn count(_info: *mut c_void, _size: usize, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the counter passed below.
    unsafe { *(data as *mut u32) += 1 };
    0
}

#[inline(never)]
fn fails(x: u32) -> u32 {
    if std::hint::black_box(x) > 1 {
        panic!("deliberate");
    }
    x
}

fn main() {
    // 1. Unwinding (rustc reports compile errors this way): libc.a's dl_iterate_phdr wins over
    //    std's and must still report this program.
    let mut n = 0u32;
    assert_eq!(unsafe { dl_iterate_phdr(count, &mut n as *mut u32 as *mut c_void) }, 0);
    assert_eq!(n, 1, "a static program is one object");
    std::panic::set_hook(Box::new(|_| {}));
    let r = std::panic::catch_unwind(|| fails(2));
    assert_eq!(r.unwrap_err().downcast_ref::<&str>(), Some(&"deliberate"));
    let _ = std::panic::take_hook();

    // 2. The C library's environment.
    let v = unsafe { getenv(c"LIBCMIX".as_ptr()) };
    assert!(!v.is_null(), "C getenv sees no environment");
    assert_eq!(unsafe { CStr::from_ptr(v) }.to_str().unwrap(), "from-the-kernel");

    // 3. pthread_create needs the TLS template.
    TLS.with(|t| t.set(1));
    let mut t = 0usize;
    assert_eq!(unsafe { pthread_create(&mut t, std::ptr::null(), in_c_thread, 5 as *mut c_void) }, 0);
    let mut ret = std::ptr::null_mut();
    assert_eq!(unsafe { pthread_join(t, &mut ret) }, 0);
    assert_eq!(ret as u64, 0x5eed + 5, "the C thread did not get a fresh TLS block");
    assert_eq!(TLS.with(|t| t.get()), 1);

    // 4. The kernel knows where this program came from.
    let exe = std::env::current_exe().unwrap();
    assert!(exe.is_absolute() && exe.ends_with("libcmix") && exe.is_file(), "current_exe = {}", exe.display());
    if let Some(want) = std::env::args().nth(1) {
        assert_eq!(exe, std::path::Path::new(&want));
    }
    println!("libcmix ok");
}
