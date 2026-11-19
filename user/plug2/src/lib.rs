//! `libplug2.so`: loaded with `dlopen`; depends on `libplug.so`.
#![no_std]

unsafe extern "C" {
    fn plug_add(a: i64, b: i64) -> i64;
}

#[unsafe(no_mangle)]
pub extern "C" fn plug2_answer() -> i64 {
    // SAFETY: resolved against libplug.so by the dynamic linker.
    unsafe { plug_add(40, 2) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
