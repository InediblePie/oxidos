//! Minimal ACPI: locate the MADT through the RSDP/XSDT and extract the
//! interrupt controller topology. No allocation; fixed-size tables.

use crate::mem::phys_to_virt;
use spin::Once;

pub const MAX_IOAPICS: usize = 8;
pub const MAX_OVERRIDES: usize = 16;
pub const MAX_CPUS: usize = 64;

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct IoApicInfo {
    pub id: u8,
    pub addr: u32,
    pub gsi_base: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct IrqOverride {
    pub source: u8,
    pub gsi: u32,
    pub flags: u16,
}

#[derive(Debug)]
pub struct Madt {
    pub lapic_addr: u64,
    pub cpu_apic_ids: [u32; MAX_CPUS],
    pub cpu_count: usize,
    pub ioapics: [Option<IoApicInfo>; MAX_IOAPICS],
    pub overrides: [Option<IrqOverride>; MAX_OVERRIDES],
}

static MADT: Once<Madt> = Once::new();
static DSDT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn madt() -> &'static Madt {
    MADT.get().expect("ACPI not initialized")
}

unsafe fn read<T: Copy>(phys: u64, offset: u64) -> T {
    crate::vmm::ensure_mapped(phys + offset, core::mem::size_of::<T>() as u64, crate::vmm::NORMAL);
    // SAFETY: caller guarantees the physical range is valid firmware data; it was just mapped.
    unsafe { core::ptr::read_unaligned(phys_to_virt(phys + offset) as *const T) }
}

/// Parse ACPI tables. `rsdp_phys` is the physical address of the RSDP.
pub fn init(rsdp_phys: u64) -> Result<(), &'static str> {
    // SAFETY: the RSDP and tables come from the firmware via the bootloader
    // and live in memory that the HHDM maps.
    unsafe {
        let sig: [u8; 8] = read(rsdp_phys, 0);
        if &sig != b"RSD PTR " {
            return Err("bad RSDP signature");
        }
        let revision: u8 = read(rsdp_phys, 15);
        let (root, entry_size) = if revision >= 2 {
            (read::<u64>(rsdp_phys, 24), 8u64)
        } else {
            (read::<u32>(rsdp_phys, 16) as u64, 4u64)
        };
        let root_len: u32 = read(root, 4);
        let entries = (root_len as u64 - 36) / entry_size;
        for i in 0..entries {
            let table = if entry_size == 8 {
                read::<u64>(root, 36 + i * 8)
            } else {
                read::<u32>(root, 36 + i * 4) as u64
            };
            let sig: [u8; 4] = read(table, 0);
            if &sig == b"APIC" {
                MADT.call_once(|| parse_madt(table));
            } else if &sig == b"FACP" {
                parse_fadt(table);
            } else if &sig == b"HPET" {
                // GAS at offset 40: space id (0 = memory), width, offset, access, 64-bit address.
                let (space, addr): (u8, u64) = (read(table, 40), read(table, 44));
                if space == 0 && addr != 0 {
                    HPET.call_once(|| addr);
                }
            }
        }
    }
    if MADT.get().is_some() { Ok(()) } else { Err("no MADT found") }
}

/// Power-management data from the FADT and the DSDT's `\_S5` object.
#[derive(Clone, Copy, Debug)]
pub struct Power {
    pub fadt: acpitab::Fadt,
    /// `(SLP_TYPa, SLP_TYPb)` for S5 (soft off), if the DSDT has `\_S5`.
    pub s5: Option<(u8, u8)>,
}

static POWER: Once<Power> = Once::new();
static HPET: Once<u64> = Once::new();

/// Physical base of the HPET register block, if the firmware describes one.
pub fn hpet_base() -> Option<u64> {
    HPET.get().copied()
}

/// FADT/`_S5` info, if the firmware has a FADT.
pub fn power() -> Option<&'static Power> {
    POWER.get()
}

/// A table as a byte slice. `phys` must be a valid table; its length comes from its header.
unsafe fn table_bytes(phys: u64) -> &'static [u8] {
    // SAFETY: see `init`; `read` maps the header, then the whole table is mapped before slicing.
    unsafe {
        let len: u32 = read(phys, 4);
        let len = (len as u64).clamp(36, 16 << 20);
        crate::vmm::ensure_mapped(phys, len, crate::vmm::NORMAL);
        core::slice::from_raw_parts(phys_to_virt(phys) as *const u8, len as usize)
    }
}

unsafe fn parse_fadt(table: u64) {
    // SAFETY: see `init`.
    unsafe {
        let Some(fadt) = acpitab::Fadt::parse(table_bytes(table)) else { return };
        let mut s5 = None;
        if fadt.dsdt != 0 {
            DSDT.store(fadt.dsdt, core::sync::atomic::Ordering::Relaxed);
            let sig: [u8; 4] = read(fadt.dsdt, 0);
            if &sig == b"DSDT" {
                let aml = table_bytes(fadt.dsdt);
                s5 = acpitab::parse_s5(aml.get(36..).unwrap_or(&[]));
            }
        }
        POWER.call_once(|| Power { fadt, s5 });
    }
}

unsafe fn parse_madt(table: u64) -> Madt {
    // SAFETY: see `init`.
    unsafe {
        let len: u32 = read(table, 4);
        let mut m = Madt {
            lapic_addr: read::<u32>(table, 36) as u64,
            cpu_apic_ids: [0; MAX_CPUS],
            cpu_count: 0,
            ioapics: [None; MAX_IOAPICS],
            overrides: [None; MAX_OVERRIDES],
        };
        let (mut n_io, mut n_ov) = (0, 0);
        let mut off = 44u64;
        while off + 2 <= len as u64 {
            let kind: u8 = read(table, off);
            let elen: u8 = read(table, off + 1);
            if elen < 2 {
                break;
            }
            match kind {
                0 => {
                    let apic_id: u8 = read(table, off + 3);
                    let flags: u32 = read(table, off + 4);
                    if flags & 0b11 != 0 && m.cpu_count < MAX_CPUS {
                        m.cpu_apic_ids[m.cpu_count] = apic_id as u32;
                        m.cpu_count += 1;
                    }
                }
                1 if n_io < MAX_IOAPICS => {
                    m.ioapics[n_io] = Some(IoApicInfo {
                        id: read(table, off + 2),
                        addr: read(table, off + 4),
                        gsi_base: read(table, off + 8),
                    });
                    n_io += 1;
                }
                2 if n_ov < MAX_OVERRIDES => {
                    m.overrides[n_ov] = Some(IrqOverride {
                        source: read(table, off + 3),
                        gsi: read(table, off + 4),
                        flags: read(table, off + 8),
                    });
                    n_ov += 1;
                }
                9 => {
                    // Processor Local x2APIC: 32-bit id at +4, flags at +8.
                    let apic_id: u32 = read(table, off + 4);
                    let flags: u32 = read(table, off + 8);
                    if flags & 0b11 != 0 && m.cpu_count < MAX_CPUS {
                        m.cpu_apic_ids[m.cpu_count] = apic_id;
                        m.cpu_count += 1;
                    }
                }
                5 => m.lapic_addr = read(table, off + 4),
                _ => {}
            }
            off += elen as u64;
        }
        m
    }
}

/// Does the DSDT's OEM id say Dell?
pub fn oem_is_dell() -> bool {
    let dsdt = DSDT.load(core::sync::atomic::Ordering::Relaxed);
    if dsdt == 0 {
        return false;
    }
    // SAFETY: the FADT's DSDT, mapped by `table_bytes`.
    let bytes = unsafe { table_bytes(dsdt) };
    bytes.get(10..16).is_some_and(|oem| oem.starts_with(b"DELL") || oem.starts_with(b"Dell"))
}

/// The address of the `GNVS` operation region the DSDT declares (the firmware's own variables,
/// which its methods read; AML: `OperationRegion (GNVS, SystemMemory, ADDR, LEN)`).
pub fn gnvs_base() -> Option<u64> {
    let dsdt = DSDT.load(core::sync::atomic::Ordering::Relaxed);
    if dsdt == 0 {
        return None;
    }
    // SAFETY: the FADT's DSDT, mapped by `table_bytes`.
    let bytes = unsafe { table_bytes(dsdt) };
    // ExtOpPrefix, OpRegionOp, "GNVS", SystemMemory (0), DWordPrefix, the address.
    let pattern = b"\x5B\x80GNVS\x00\x0C";
    let at = bytes.windows(pattern.len()).position(|w| w == pattern)? + pattern.len();
    let a = bytes.get(at..at + 4)?;
    Some(u64::from(u32::from_le_bytes([a[0], a[1], a[2], a[3]])))
}

/// Whether the DSDT's code contains `name` (a method or object of that name).
pub fn dsdt_mentions(name: &[u8; 4]) -> bool {
    let dsdt = DSDT.load(core::sync::atomic::Ordering::Relaxed);
    if dsdt == 0 {
        return false;
    }
    // SAFETY: the FADT's DSDT, mapped by `table_bytes`.
    let bytes = unsafe { table_bytes(dsdt) };
    bytes.windows(4).any(|w| w == name)
}
