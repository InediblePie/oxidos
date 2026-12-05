//! `dl_iterate_phdr` and `dladdr`. When an interpreter (`ld-rustos.so`) loaded the program it
//! knows every object, so both go to it (`dynlink::iterate_phdr`/`interp_symbol`); a static
//! program is the only object. Works whoever ran the start-up code (`thread::start_info`).
use crate::thread::start_info;
use core::ffi::{c_int, c_void};

fn view() -> dynlink::abi_view::StartView {
    let si = start_info();
    dynlink::abi_view::StartView {
        load_base: si.load_base,
        phdr: si.phdr,
        phnum: si.phnum,
        interp_base: si.interp_base,
        interp_phdr: si.interp_phdr,
        interp_phnum: si.interp_phnum,
    }
}

/// # Safety
/// `cb` must be a valid callback; `data` is passed through.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dl_iterate_phdr(cb: dynlink::DlIterateCallback, data: *mut c_void) -> c_int {
    // SAFETY: forwarded; the view describes this process.
    unsafe { dynlink::iterate_phdr(&view(), cb, data as *mut u8) }
}

/// `dladdr`: needs the interpreter's object list and symbol tables; static programs get 0.
///
/// # Safety
/// `info` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dladdr(addr: *const c_void, info: *mut dynlink::DlInfo) -> c_int {
    // SAFETY: the interpreter stays mapped; the arguments are forwarded unchanged.
    unsafe {
        match dynlink::interp_symbol(&view(), b"dladdr") {
            Some(f) => {
                let f: unsafe extern "C" fn(*const c_void, *mut dynlink::DlInfo) -> c_int = core::mem::transmute(f);
                f(addr, info)
            }
            None => 0,
        }
    }
}

// ---- dlopen & co. ---------------------------------------------------------------------------
// The interpreter (`ld-rustos.so`) implements dynamic loading. A program it loaded may get these
// from the C library (libc.a linked into a dynamic program, or libc.so): they forward to the
// interpreter. A static program cannot load objects: `dlopen` fails and says why.

const NO_LOADER: &core::ffi::CStr = c"dynamic loading is not available in a statically linked program";
static NO_LOADER_PENDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn interp(name: &[u8]) -> Option<u64> {
    // SAFETY: the view describes this process; the interpreter stays mapped.
    unsafe { dynlink::interp_symbol(&view(), name) }
}

/// # Safety
/// `path` must be NULL or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlopen(path: *const core::ffi::c_char, flags: c_int) -> *mut c_void {
    match interp(b"dlopen") {
        // SAFETY: the interpreter's `dlopen` has this signature.
        Some(f) => unsafe { core::mem::transmute::<u64, unsafe extern "C" fn(*const core::ffi::c_char, c_int) -> *mut c_void>(f)(path, flags) },
        None => {
            NO_LOADER_PENDING.store(true, core::sync::atomic::Ordering::Relaxed);
            core::ptr::null_mut()
        }
    }
}

/// # Safety
/// `name` must be a C string; `handle` NULL or from `dlopen`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlsym(handle: *mut c_void, name: *const core::ffi::c_char) -> *mut c_void {
    match interp(b"dlsym") {
        // SAFETY: the interpreter's `dlsym` has this signature.
        Some(f) => unsafe { core::mem::transmute::<u64, unsafe extern "C" fn(*mut c_void, *const core::ffi::c_char) -> *mut c_void>(f)(handle, name) },
        None => {
            NO_LOADER_PENDING.store(true, core::sync::atomic::Ordering::Relaxed);
            core::ptr::null_mut()
        }
    }
}

/// # Safety
/// `handle` must come from `dlopen`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlclose(handle: *mut c_void) -> c_int {
    match interp(b"dlclose") {
        // SAFETY: the interpreter's `dlclose` has this signature.
        Some(f) => unsafe { core::mem::transmute::<u64, unsafe extern "C" fn(*mut c_void) -> c_int>(f)(handle) },
        None => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dlerror() -> *const core::ffi::c_char {
    match interp(b"dlerror") {
        // SAFETY: the interpreter's `dlerror` has this signature.
        Some(f) => unsafe { core::mem::transmute::<u64, unsafe extern "C" fn() -> *const core::ffi::c_char>(f)() },
        None if NO_LOADER_PENDING.swap(false, core::sync::atomic::Ordering::Relaxed) => NO_LOADER.as_ptr(),
        None => core::ptr::null(),
    }
}
