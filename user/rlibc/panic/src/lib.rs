//! The C library's Rust panic handler, in a crate of its own on purpose.
//!
//! `libc.a` is a Rust `staticlib`, so it carries its own `core`, which needs a panic handler.
//! A Rust `std` program that links `libc.a` (rustc and cargo do, for LLVM and other C code)
//! already has std's. Each crate becomes separate archive members, and a linker only pulls a
//! member in for a symbol that is still undefined: kept apart from everything else, this
//! handler is used by C programs and simply never loaded next to std, without any duplicate
//! definitions to paper over.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    const MSG: &[u8] = b"rlibc: internal panic\n";
    // SAFETY: write(2) of a static buffer, then exit; neither returns an error we could handle.
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") abi::sys::WRITE => _, in("rdi") 2u64, in("rsi") MSG.as_ptr(), in("rdx") MSG.len(),
            lateout("rcx") _, lateout("r11") _, options(nostack));
        core::arch::asm!("syscall", in("rax") abi::sys::EXIT, in("rdi") 134u64, options(noreturn, nostack));
    }
}
