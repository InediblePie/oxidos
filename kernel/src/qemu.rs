//! QEMU `isa-debug-exit` device (iobase 0xf4). QEMU's process exit status is
//! `(code << 1) | 1`, so Success -> 33 and Failed -> 35.

#[derive(Clone, Copy)]
#[repr(u8)]
#[allow(dead_code)]
pub enum ExitCode {
    Success = 0x10,
    Failed = 0x11,
}

#[allow(dead_code)]
pub fn exit(code: ExitCode) -> ! {
    // SAFETY: port 0xf4 is the isa-debug-exit device when present; otherwise a no-op.
    unsafe { crate::arch::outb(0xf4, code as u8) };
    crate::arch::halt_forever()
}
