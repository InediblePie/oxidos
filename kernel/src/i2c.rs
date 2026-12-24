//! Intel LPSS I2C controllers (Synopsys DesignWare, PCI functions 8086:9d60 and friends), as a
//! polled master: one transfer at a time, 7-bit addresses, no interrupts. Used by `i2chid` for
//! touchpads. Nothing is touched until a device is wanted; `noi2c` on the command line keeps it so.

use crate::pci;

const IC_CON: u64 = 0x00;
const IC_TAR: u64 = 0x04;
const IC_DATA_CMD: u64 = 0x10;
const IC_SS_SCL_HCNT: u64 = 0x14;
const IC_SS_SCL_LCNT: u64 = 0x18;
const IC_FS_SCL_HCNT: u64 = 0x1C;
const IC_FS_SCL_LCNT: u64 = 0x20;
const IC_INTR_MASK: u64 = 0x30;
const IC_RAW_INTR_STAT: u64 = 0x34;
const IC_RX_TL: u64 = 0x38;
const IC_TX_TL: u64 = 0x3C;
const IC_CLR_INTR: u64 = 0x40;
const IC_CLR_TX_ABRT: u64 = 0x54;
const IC_ENABLE: u64 = 0x6C;
const IC_STATUS: u64 = 0x70;
const IC_TXFLR: u64 = 0x74;
const IC_RXFLR: u64 = 0x78;
const IC_SDA_HOLD: u64 = 0x7C;
const IC_TX_ABRT_SOURCE: u64 = 0x80;
const IC_ENABLE_STATUS: u64 = 0x9C;
const IC_COMP_PARAM_1: u64 = 0xF4;
const IC_COMP_VERSION: u64 = 0xF8;
const IC_COMP_TYPE: u64 = 0xFC;
/// "DW" in the component type register.
const DW_TYPE: u32 = 0x4457_0140;
/// The LPSS wrapper around the DesignWare block: its reset register.
const LPSS_PRIV_RESETS: u64 = 0x200 + 0x04;

const DATA_READ: u32 = 0x100;
const DATA_STOP: u32 = 0x200;
const DATA_RESTART: u32 = 0x400;
const RAW_TX_ABRT: u32 = 1 << 6;
const STATUS_TFE: u32 = 1 << 2;
const STATUS_MST_ACTIVITY: u32 = 1 << 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Nobody answered at the address (or refused a byte); the abort source register.
    Nack(u32),
    Timeout,
}

#[derive(Clone)]
pub struct Bus {
    base: u64,
    pub pci: pci::Address,
    pub device: u16,
    pub version: u32,
    fifo: usize,
    /// Bytes the receive FIFO holds: more reads than that in flight overflow it.
    rx_depth: usize,
}

fn timed_out(start: u64, ms: u64) -> bool {
    crate::time::monotonic_ns().wrapping_sub(start) > ms * 1_000_000
}

impl Bus {
    fn rd(&self, reg: u64) -> u32 {
        // SAFETY: inside the controller's mapped register window (`open` mapped 4 KiB).
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }

    fn wr(&self, reg: u64, value: u32) {
        // SAFETY: as in `rd`.
        unsafe { ((self.base + reg) as *mut u32).write_volatile(value) }
    }

    /// Bring a controller out of reset and set it up as a 400 kHz-class master. `None` if the
    /// function is not a DesignWare I2C block.
    pub fn open(dev: &pci::Device) -> Option<Bus> {
        let bar = dev.bar_mem(0)?;
        // Memory decoding on; the function awake (D0).
        let cmd = dev.addr.read32(0x04) & 0xFFFF;
        dev.addr.write32(0x04, cmd | 0x2);
        if let Some((pm, _)) = dev.capabilities().into_iter().find(|c| c.1 == 0x01) {
            let csr = dev.addr.read32(pm + 4);
            if csr & 3 != 0 {
                dev.addr.write32(pm + 4, csr & !3 & 0xFFFF);
                crate::time::sleep_ms(10);
            }
        }
        crate::vmm::ensure_mapped(bar, 4096, crate::vmm::MMIO);
        let base = crate::mem::phys_to_virt(bar);
        let bus = Bus { base, pci: dev.addr, device: dev.device, version: 0, fifo: 8, rx_depth: 8 };
        // The wrapper keeps the block in reset until told otherwise (what Linux does at probe).
        bus.wr(LPSS_PRIV_RESETS, 0x7);
        if bus.rd(IC_COMP_TYPE) != DW_TYPE {
            return None;
        }
        let version = bus.rd(IC_COMP_VERSION);
        let param = bus.rd(IC_COMP_PARAM_1);
        let tx_depth = ((param >> 16) & 0xFF) as usize + 1;
        let rx_depth = ((param >> 8) & 0xFF) as usize + 1;
        let bus = Bus { version, fifo: tx_depth.clamp(2, 16), rx_depth: rx_depth.clamp(2, 64), ..bus };
        bus.configure();
        Some(bus)
    }

    /// A transfer the controller cannot finish: ask it to abort properly (it ends the byte under
    /// way and sends a stop, which a plain disable does not), and empty its FIFOs.
    fn abort(&self) {
        self.wr(IC_ENABLE, 3);
        let start = crate::time::monotonic_ns();
        while self.rd(IC_ENABLE) & 2 != 0 && !timed_out(start, 20) {
            core::hint::spin_loop();
        }
        self.rd(IC_CLR_INTR);
        while self.rd(IC_RXFLR) > 0 {
            self.rd(IC_DATA_CMD);
        }
    }

    /// Set the controller up again after trouble: reset the block, configure it, and read some
    /// bytes from `addr` so a device left in the middle of a byte finishes it.
    pub fn recover(&self, addr: u8) {
        self.abort();
        let _ = self.enable(false);
        self.wr(LPSS_PRIV_RESETS, 0);
        crate::time::sleep_ms(1);
        self.wr(LPSS_PRIV_RESETS, 0x7);
        self.configure();
        let mut sink = [0u8; 12];
        let _ = self.transfer(addr, &[], &mut sink);
    }

    /// Everything the log needs to see of a wedged controller.
    pub fn diagnose(&self) -> [u32; 8] {
        [
            self.rd(IC_STATUS),
            self.rd(IC_RAW_INTR_STAT),
            self.rd(IC_TX_ABRT_SOURCE),
            self.rd(IC_TXFLR),
            self.rd(IC_RXFLR),
            self.rd(IC_ENABLE_STATUS),
            self.rd(IC_COMP_PARAM_1),
            self.rd(IC_CON),
        ]
    }

    fn configure(&self) {
        let _ = self.enable(false);
        // Fast mode, a little under 400 kHz for a 100 to 133 MHz clock (the LPSS clock of
        // Sunrise Point is 120 MHz); ACPI would give the exact counts, but a touchpad is not picky.
        self.wr(IC_SS_SCL_HCNT, 0x1F0);
        self.wr(IC_SS_SCL_LCNT, 0x250);
        self.wr(IC_FS_SCL_HCNT, 110);
        self.wr(IC_FS_SCL_LCNT, 210);
        self.wr(IC_SDA_HOLD, 28);
        // Master, fast, restarts allowed, no slave.
        self.wr(IC_CON, 1 | 2 << 1 | 1 << 5 | 1 << 6);
        self.wr(IC_TX_TL, 0);
        self.wr(IC_RX_TL, 0);
        self.wr(IC_INTR_MASK, 0);
    }

    fn enable(&self, on: bool) -> Result<(), Error> {
        for _ in 0..2 {
            self.wr(IC_ENABLE, u32::from(on));
            let start = crate::time::monotonic_ns();
            while self.rd(IC_ENABLE_STATUS) & 1 != u32::from(on) {
                if timed_out(start, 20) {
                    break;
                }
                core::hint::spin_loop();
            }
            if self.rd(IC_ENABLE_STATUS) & 1 == u32::from(on) {
                return Ok(());
            }
        }
        Err(Error::Timeout)
    }

    /// Write `out` to the device at `addr` and then, with a repeated start, read `inp.len()`
    /// bytes (either may be empty).
    pub fn transfer(&self, addr: u8, out: &[u8], inp: &mut [u8]) -> Result<(), Error> {
        // With interrupts off: a transfer takes about a millisecond, and being scheduled away in
        // the middle of one lets the receive FIFO overflow.
        x86_64::instructions::interrupts::without_interrupts(|| self.transfer_inner(addr, out, inp))
    }

    fn transfer_inner(&self, addr: u8, out: &[u8], inp: &mut [u8]) -> Result<(), Error> {
        let total = out.len() + inp.len();
        if total == 0 {
            return Ok(());
        }
        self.enable(false)?;
        self.wr(IC_TAR, u32::from(addr));
        self.enable(true)?;
        self.rd(IC_CLR_INTR);
        let (mut sent, mut got) = (0usize, 0usize);
        let start = crate::time::monotonic_ns();
        let failed = loop {
            if self.rd(IC_RAW_INTR_STAT) & RAW_TX_ABRT != 0 {
                let source = self.rd(IC_TX_ABRT_SOURCE);
                self.rd(IC_CLR_TX_ABRT);
                break Some(Error::Nack(source));
            }
            // Never more reads outstanding than the receive FIFO holds (a late drain would lose
            // bytes), nor more commands than the transmit FIFO.
            while sent < total
                && (self.rd(IC_TXFLR) as usize) < self.fifo - 1
                && sent.saturating_sub(out.len()).saturating_sub(got) < self.rx_depth - 1
            {
                let mut cmd = if sent < out.len() {
                    u32::from(out[sent])
                } else if sent == out.len() && !out.is_empty() {
                    DATA_READ | DATA_RESTART
                } else {
                    DATA_READ
                };
                if sent == total - 1 {
                    cmd |= DATA_STOP;
                }
                self.wr(IC_DATA_CMD, cmd);
                sent += 1;
            }
            while got < inp.len() && self.rd(IC_RXFLR) > 0 {
                inp[got] = self.rd(IC_DATA_CMD) as u8;
                got += 1;
            }
            if sent == total && got == inp.len() {
                break None;
            }
            if timed_out(start, 30) {
                break Some(Error::Timeout);
            }
            core::hint::spin_loop();
        };
        // Let the stop go out before the next transfer (or the abort be seen).
        let idle = crate::time::monotonic_ns();
        let mut aborted = failed;
        while self.rd(IC_STATUS) & STATUS_TFE == 0 || self.rd(IC_STATUS) & STATUS_MST_ACTIVITY != 0 {
            if aborted.is_none() && self.rd(IC_RAW_INTR_STAT) & RAW_TX_ABRT != 0 {
                let source = self.rd(IC_TX_ABRT_SOURCE);
                self.rd(IC_CLR_TX_ABRT);
                aborted = Some(Error::Nack(source));
            }
            if timed_out(idle, 20) {
                break;
            }
            core::hint::spin_loop();
        }
        if aborted.is_none() && self.rd(IC_RAW_INTR_STAT) & RAW_TX_ABRT != 0 {
            let source = self.rd(IC_TX_ABRT_SOURCE);
            self.rd(IC_CLR_TX_ABRT);
            aborted = Some(Error::Nack(source));
        }
        match aborted {
            Some(e) => {
                // Abort the proper way, flush what is left and start the next one clean.
                self.abort();
                let _ = self.enable(false);
                Err(e)
            }
            None => Ok(()),
        }
    }

    /// Does anything answer at `addr`? (A one-byte read.)
    pub fn present(&self, addr: u8) -> bool {
        let mut b = [0u8; 1];
        self.transfer(addr, &[], &mut b).is_ok()
    }
}

/// The LPSS I2C controllers of this machine, in bus order (I2C0, I2C1, ...).
pub fn buses() -> alloc::vec::Vec<Bus> {
    if crate::boot::has_flag("noi2c") {
        return alloc::vec::Vec::new();
    }
    // Only the functions known to be I2C controllers: their neighbours (thermal, DSP) are the
    // same class, and the reset write below must not reach them.
    let known = |id: u16| matches!(id, 0x9d60..=0x9d65 | 0xa160..=0xa163 | 0xa166 | 0xa167);
    let mut devices: alloc::vec::Vec<pci::Device> = pci::enumerate().into_iter().filter(|d| d.vendor == 0x8086 && known(d.device)).collect();
    // The functions come in bus order within one device (00:15.0 = I2C0 ...), then 00:19.x.
    devices.sort_by_key(|d| (d.addr.bus, d.addr.dev, d.addr.func));
    devices.iter().filter_map(Bus::open).collect()
}
