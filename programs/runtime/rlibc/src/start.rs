//! Process start-up for C programs: `crt/crt1.S` supplies `_start`, which calls
//! `__libc_start(main, argc, argv, envp, info)`.
use crate::sys;
use abi::StartInfo;
use core::ffi::{c_char, c_int};

type Main = unsafe extern "C" fn(c_int, *mut *mut c_char, *mut *mut c_char) -> c_int;

/// Static programs (no interpreter) must relocate themselves and build their own TLS block;
/// with `ld-rustos.so` both are already done.
///
/// # Safety
/// Called once by `_start` with the kernel's registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __libc_start(main: Main, argc: usize, argv: *mut *mut c_char, envp: *mut *mut c_char, info: *const StartInfo) -> ! {
    // SAFETY: the kernel passes a valid StartInfo.
    unsafe {
        let info = &*info;
        if info.interp_base == 0 {
            if dynlink::relocate_self(info.load_base, info.dynamic).is_err() {
                sys::exit(127);
            }
            install_tls(info);
        }
        crate::thread::save_template(info);
        crate::stdlib::environ = envp;
        // Run the program's own constructors (the interpreter leaves them to us).
        if info.dynamic != 0 {
            let d = dynlink::Dynamic::from_ptr(info.dynamic as *const u64);
            if d.init != 0 {
                let f: extern "C" fn() = core::mem::transmute(info.load_base + d.init);
                f();
            }
            for i in 0..(d.init_arraysz / 8) as usize {
                let f: extern "C" fn() = core::mem::transmute(((info.load_base + d.init_array) as *const u64).add(i).read());
                f();
            }
        }
        crate::stdlib::exit(main(argc as c_int, argv, envp))
    }
}

unsafe fn install_tls(info: &StartInfo) {
    let align = info.tls_align.max(1);
    let blk = info.tls_memsz.next_multiple_of(align);
    let tp_align = align.max(8);
    let size = (blk + tp_align + 16).next_multiple_of(4096) as usize;
    let base = sys::map(size);
    if base.is_null() {
        sys::exit(127);
    }
    let tp = (base as u64 + blk).next_multiple_of(tp_align);
    // SAFETY: inside the fresh, zeroed mapping.
    unsafe {
        if info.tls_filesz > 0 {
            core::ptr::copy_nonoverlapping(info.tls_addr as *const u8, (tp - blk) as *mut u8, info.tls_filesz as usize);
        }
        (tp as *mut u64).write(tp);
        sys::syscall(abi::sys::SET_FS_BASE, [tp, 0, 0, 0, 0, 0]);
    }
}
