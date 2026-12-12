//! Register access for Intel Gen9 graphics (Skylake to Comet Lake): the MMIO half of BAR0.

use crate::mem::phys_to_virt;

/// Registers sit in the first 2 MiB of BAR0; the global GTT starts 8 MiB in.
pub const MMIO_BYTES: u64 = 2 * 1024 * 1024;
pub const GGTT_OFFSET: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Regs {
    base: u64,
}

impl Regs {
    /// Map the registers of the device whose BAR0 is at `bar0`.
    pub fn map(bar0: u64) -> Regs {
        crate::vmm::ensure_mapped(bar0, MMIO_BYTES, crate::vmm::MMIO);
        Regs { base: phys_to_virt(bar0) }
    }

    pub fn read(&self, offset: u32) -> u32 {
        assert!(u64::from(offset) < MMIO_BYTES && offset % 4 == 0);
        // SAFETY: inside the mapped register range; a register read.
        unsafe { ((self.base + u64::from(offset)) as *const u32).read_volatile() }
    }

    pub fn write(&self, offset: u32, value: u32) {
        assert!(u64::from(offset) < MMIO_BYTES && offset % 4 == 0);
        // SAFETY: inside the mapped register range; the callers write documented registers.
        unsafe { ((self.base + u64::from(offset)) as *mut u32).write_volatile(value) }
    }

    /// Poll until `reg & mask == want`; false after `timeout_us`.
    pub fn wait(&self, reg: u32, mask: u32, want: u32, timeout_us: u64) -> bool {
        let start = crate::time::monotonic_ns();
        loop {
            if self.read(reg) & mask == want {
                return true;
            }
            if crate::time::monotonic_ns() - start > timeout_us * 1000 {
                return false;
            }
            core::hint::spin_loop();
        }
    }
}

/// Keeps the GT (render and blitter parts) awake while its registers are used; released on drop.
pub struct Forcewake {
    regs: Regs,
}

const FORCEWAKE: [(u32, u32); 2] = [
    (0xA188, 0x13_0044), // blitter: request, acknowledge
    (0xA278, 0x0D84),    // render
];

impl Forcewake {
    pub fn get(regs: Regs) -> Option<Forcewake> {
        let guard = Forcewake { regs };
        for (request, ack) in FORCEWAKE {
            // Masked registers: the high half says which bit is meant.
            regs.write(request, 0x0001_0001);
            if !regs.wait(ack, 1, 1, 50_000) {
                return None;
            }
        }
        Some(guard)
    }
}

impl Drop for Forcewake {
    fn drop(&mut self) {
        for (request, _) in FORCEWAKE {
            self.regs.write(request, 0x0001_0000);
        }
    }
}
