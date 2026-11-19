//! Thin wrappers around x86_64 instructions. Keep `unsafe` confined here.

use core::arch::asm;

/// Write a byte to an I/O port.
///
/// # Safety
/// Port writes can have arbitrary hardware side effects.
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
             options(nomem, nostack, preserves_flags));
    }
}

/// Read a byte from an I/O port.
///
/// # Safety
/// Port reads can have hardware side effects.
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("in al, dx", out("al") value, in("dx") port,
             options(nomem, nostack, preserves_flags));
    }
    value
}

/// Disable interrupts and halt the CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` has no memory effects and we never need to wake.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Write a 32-bit value to an I/O port.
///
/// # Safety
/// Port writes can have arbitrary hardware side effects.
pub unsafe fn outl(port: u16, value: u32) {
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value,
             options(nomem, nostack, preserves_flags));
    }
}

/// Read a 32-bit value from an I/O port.
///
/// # Safety
/// Port reads can have hardware side effects.
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("in eax, dx", out("eax") value, in("dx") port,
             options(nomem, nostack, preserves_flags));
    }
    value
}

/// Write a 16-bit value to an I/O port.
///
/// # Safety
/// Port writes can have arbitrary hardware side effects.
pub unsafe fn outw(port: u16, value: u16) {
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value,
             options(nomem, nostack, preserves_flags));
    }
}

/// Read a 16-bit value from an I/O port.
///
/// # Safety
/// Port reads can have hardware side effects.
pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("in ax, dx", out("ax") value, in("dx") port,
             options(nomem, nostack, preserves_flags));
    }
    value
}
