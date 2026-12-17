//! PCI configuration space access (legacy I/O ports 0xCF8/0xCFC) and bus enumeration.

use crate::arch::{inl, outl};
use alloc::vec::Vec;
use crate::sync::SpinLock as Mutex;

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

/// Config-space accesses are an address-write/data-access pair; serialise them.
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

impl Address {
    fn cfg_addr(&self, offset: u16) -> u32 {
        0x8000_0000 | (self.bus as u32) << 16 | (self.dev as u32) << 11 | (self.func as u32) << 8 | (offset as u32 & 0xFC)
    }

    pub fn read32(&self, offset: u16) -> u32 {
        let _g = CONFIG_LOCK.lock();
        // SAFETY: 0xCF8/0xCFC are the standard PCI configuration mechanism #1 ports.
        unsafe {
            outl(CONFIG_ADDRESS, self.cfg_addr(offset));
            inl(CONFIG_DATA)
        }
    }

    pub fn write32(&self, offset: u16, value: u32) {
        let _g = CONFIG_LOCK.lock();
        // SAFETY: as in `read32`.
        unsafe {
            outl(CONFIG_ADDRESS, self.cfg_addr(offset));
            outl(CONFIG_DATA, value);
        }
    }

    pub fn read16(&self, offset: u16) -> u16 {
        (self.read32(offset) >> ((offset & 2) * 8)) as u16
    }

    pub fn read8(&self, offset: u16) -> u8 {
        (self.read32(offset) >> ((offset & 3) * 8)) as u8
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // `prog_if` / `header_type` are decoded for completeness
pub struct Device {
    pub addr: Address,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
}

impl Device {
    /// Physical base of memory BAR `n` (handles 64-bit BARs). `None` for I/O or unimplemented BARs.
    pub fn bar_mem(&self, n: u8) -> Option<u64> {
        let off = 0x10 + n as u16 * 4;
        let lo = self.addr.read32(off);
        if lo & 1 != 0 || lo == 0 {
            return None;
        }
        let mut base = (lo & !0xF) as u64;
        if (lo >> 1) & 3 == 2 {
            base |= (self.addr.read32(off + 4) as u64) << 32;
        }
        Some(base)
    }

    /// Enable memory-space decoding and bus mastering (DMA).
    pub fn enable_mem_and_dma(&self) {
        let cmd = self.addr.read32(0x04);
        self.addr.write32(0x04, cmd | 0x2 | 0x4);
    }

    /// The bridges between the root and this function, nearest first. Its DMA passes through
    /// them, so each needs bus mastering too; the firmware only sets that up for devices it
    /// boots from.
    pub fn bridges(&self) -> Vec<Device> {
        const BRIDGE: u8 = 1;
        let all = enumerate();
        let mut bus = self.addr.bus;
        let mut out = Vec::new();
        while bus != 0 && out.len() < 8 {
            let Some(b) = all.iter().find(|b| b.header_type == BRIDGE && b.addr.read8(0x19) == bus) else { break };
            out.push(*b);
            bus = b.addr.bus;
        }
        out
    }

    /// Send the function's interrupt as a message (MSI, edge triggered) to `vector` on the CPU
    /// with local APIC id `dest`, and switch the legacy interrupt line off. False without the
    /// capability, or for an APIC id that a message cannot name without interrupt remapping.
    pub fn enable_msi(&self, dest: u32, vector: u8) -> bool {
        const MSI: u8 = 0x05;
        let Some((cap, _)) = self.capabilities().into_iter().find(|c| c.1 == MSI) else { return false };
        if dest >= 0xFF {
            return false;
        }
        let header = self.addr.read32(cap);
        let control = (header >> 16) as u16;
        self.addr.write32(cap + 4, 0xFEE0_0000 | dest << 12);
        let data_at = if control & (1 << 7) != 0 {
            self.addr.write32(cap + 8, 0); // upper half of a 64-bit message address
            cap + 12
        } else {
            cap + 8
        };
        let data = self.addr.read32(data_at);
        self.addr.write32(data_at, data & 0xFFFF_0000 | u32::from(vector));
        if control & (1 << 8) != 0 {
            self.addr.write32(data_at + 4, 0); // per-message mask bits
        }
        // The status half of this register is write-one-to-clear: write zeroes there.
        let command = self.addr.read32(0x04) & 0xFFFF;
        self.addr.write32(0x04, command | 1 << 10); // interrupt disable (INTx)
        let control = control & !(7 << 4) | 1; // one message, enabled
        self.addr.write32(cap, header & 0xFFFF | u32::from(control) << 16);
        true
    }

    /// Iterate the capability list: `(capability offset, capability id)`.
    pub fn capabilities(&self) -> Vec<(u16, u8)> {
        let mut out = Vec::new();
        if self.addr.read16(0x06) & (1 << 4) == 0 {
            return out; // no capability list
        }
        let mut ptr = self.addr.read8(0x34) as u16 & !3;
        // A malformed list could loop; a config space has at most 48 capabilities.
        while ptr != 0 && out.len() < 48 {
            out.push((ptr, self.addr.read8(ptr)));
            ptr = self.addr.read8(ptr + 1) as u16 & !3;
        }
        out
    }
}

/// Scan every bus and return all functions present.
pub fn enumerate() -> Vec<Device> {
    let mut out = Vec::new();
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let first = Address { bus, dev, func: 0 };
            if first.read16(0) == 0xFFFF {
                continue;
            }
            let multi = first.read8(0x0E) & 0x80 != 0;
            for func in 0..if multi { 8 } else { 1 } {
                let addr = Address { bus, dev, func };
                let vendor = addr.read16(0);
                if vendor == 0xFFFF {
                    continue;
                }
                let class_reg = addr.read32(0x08);
                out.push(Device {
                    addr,
                    vendor,
                    device: addr.read16(2),
                    class: (class_reg >> 24) as u8,
                    subclass: (class_reg >> 16) as u8,
                    prog_if: (class_reg >> 8) as u8,
                    header_type: addr.read8(0x0E) & 0x7F,
                });
            }
        }
    }
    out
}

pub fn class_name(class: u8, subclass: u8) -> &'static str {
    match (class, subclass) {
        (0x01, 0x00) => "scsi controller",
        (0x01, 0x01) => "ide controller",
        (0x01, 0x06) => "sata controller",
        (0x01, 0x08) => "nvme controller",
        (0x01, _) => "storage controller",
        (0x02, _) => "network controller",
        (0x03, _) => "display controller",
        (0x06, 0x00) => "host bridge",
        (0x06, 0x01) => "isa bridge",
        (0x06, 0x04) => "pci bridge",
        (0x04, 0x01) | (0x04, 0x03) => "audio device",
        (0x06, _) => "bridge",
        (0x0C, 0x03) => "usb controller",
        _ => "other",
    }
}

/// `/sys/pci`: every function with its id, class and first memory BAR.
pub fn report() -> alloc::string::String {
    use core::fmt::Write;
    let mut out = alloc::string::String::new();
    for d in enumerate() {
        let _ = write!(
            out,
            "{:02x}:{:02x}.{} {:04x}:{:04x} class {:02x}{:02x}{:02x}",
            d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device, d.class, d.subclass, d.prog_if
        );
        if let Some(bar) = d.bar_mem(0) {
            let _ = write!(out, " bar0 {bar:#x}");
        }
        let _ = writeln!(out, " {}", class_name(d.class, d.subclass));
    }
    out
}

pub fn init() -> Vec<Device> {
    let devs = enumerate();
    for d in &devs {
        info!(
            "pci {:02x}:{:02x}.{} {:04x}:{:04x} {}",
            d.addr.bus,
            d.addr.dev,
            d.addr.func,
            d.vendor,
            d.device,
            class_name(d.class, d.subclass)
        );
    }
    devs
}
