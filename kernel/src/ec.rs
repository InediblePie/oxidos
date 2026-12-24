//! The embedded controller of a Dell laptop, over the ACPI EC protocol on the ports the
//! firmware's tables name (0x930 data, 0x934 command and status). Only used to hand a touchpad
//! over from the controller's PS/2 emulation to the OS (`i2chid`), the way the firmware's own
//! `_STA` method for the pad does it (a write of register 0x20). No interrupts, no queries.

use crate::arch::{inb, outb};

const DATA: u16 = 0x930;
const COMMAND: u16 = 0x934;
const READ: u8 = 0x80;
const WRITE: u8 = 0x81;
const OBF: u8 = 1;
const IBF: u8 = 2;

fn wait(mask: u8, want: u8) -> bool {
    let start = crate::time::monotonic_ns();
    loop {
        // SAFETY: the EC's status port.
        if unsafe { inb(COMMAND) } & mask == want {
            return true;
        }
        if crate::time::monotonic_ns().wrapping_sub(start) > 20_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Is there a controller at the ports (a floating bus reads all ones)?
pub fn present() -> bool {
    // SAFETY: as above.
    let status = unsafe { inb(COMMAND) };
    status != 0xFF
}

fn command(cmd: u8, args: &[u8]) -> bool {
    // Anything the controller left for us (an event byte) is not the answer to this.
    // SAFETY: the EC's ports.
    unsafe {
        if inb(COMMAND) & OBF != 0 {
            inb(DATA);
        }
    }
    if !wait(IBF, 0) {
        return false;
    }
    // SAFETY: as above.
    unsafe { outb(COMMAND, cmd) };
    for &a in args {
        if !wait(IBF, 0) {
            return false;
        }
        // SAFETY: as above.
        unsafe { outb(DATA, a) };
    }
    wait(IBF, 0)
}

/// Read EC register `addr`.
pub fn read(addr: u8) -> Option<u8> {
    if !command(READ, &[addr]) || !wait(OBF, OBF) {
        return None;
    }
    // SAFETY: the EC's data port.
    Some(unsafe { inb(DATA) })
}

/// Write EC register `addr`.
pub fn write(addr: u8, value: u8) -> bool {
    command(WRITE, &[addr, value])
}
