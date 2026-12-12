//! 16550 UART driver on COM1 (115200 8N1, polled).

use crate::arch::{inb, outb};
use core::fmt;
use crate::sync::SpinLock as Mutex;

const COM1: u16 = 0x3F8;

pub struct Uart {
    base: u16,
}

impl Uart {
    const fn new(base: u16) -> Self {
        Self { base }
    }

    fn init(&mut self) {
        // SAFETY: standard 16550 register programming on the COM1 port block.
        unsafe {
            outb(self.base + 1, 0x00); // disable interrupts
            outb(self.base + 3, 0x80); // enable DLAB
            outb(self.base, 0x01); // divisor low: 115200 baud
            outb(self.base + 1, 0x00); // divisor high
            outb(self.base + 3, 0x03); // 8 bits, no parity, one stop bit
            outb(self.base + 2, 0x07); // enable and clear FIFOs, interrupt on every received byte
            outb(self.base + 4, 0x0B); // DTR, RTS, OUT2
        }
    }

    fn write_byte(&mut self, byte: u8) {
        // SAFETY: reading the line status register and writing the data register.
        unsafe {
            while inb(self.base + 5) & 0x20 == 0 {
                core::hint::spin_loop();
            }
            outb(self.base, byte);
        }
    }
}

impl fmt::Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
        Ok(())
    }
}

static SERIAL: Mutex<Uart> = Mutex::new(Uart::new(COM1));

pub fn init() {
    SERIAL.lock().init();
}

pub fn write_str(s: &str) {
    use fmt::Write;
    let _ = SERIAL.lock().write_str(s);
}

/// Break the lock so the panic handler can always print.
///
/// # Safety
/// Only call from the panic path, when no other code will run again.
pub unsafe fn force_unlock() {
    // SAFETY: forwarded to the caller.
    unsafe { SERIAL.force_unlock() };
}

const RX_VECTOR: u8 = 0x24;

/// Receive interrupt: bytes typed on the serial console feed the same input queue as the keyboard.
pub fn init_rx() -> Result<(), &'static str> {
    crate::idt::register(RX_VECTOR, |_| {
        // SAFETY: COM1 line-status/data ports; no lock is taken (interrupt context).
        unsafe {
            while inb(COM1 + 5) & 1 != 0 {
                let b = inb(COM1);
                crate::keyboard::push_console(b); // the line discipline maps CR to NL (ICRNL)
            }
        }
    });
    // SAFETY: enable the "received data available" interrupt.
    unsafe { outb(COM1 + 1, 0x01) };
    crate::apic::route_isa_irq(4, RX_VECTOR, crate::apic::lapic_id())
}
