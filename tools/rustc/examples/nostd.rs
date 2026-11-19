#![no_std]
#![no_main]

use core::arch::asm;

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    // exit(42): syscall 0 (docs/ABI.md)
    unsafe { asm!("syscall", in("rax") 0u64, in("rdi") 42u64, options(noreturn)) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
