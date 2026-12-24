//! Legacy PIC shutdown, Local APIC (xAPIC MMIO or x2APIC MSR mode) and IO-APIC.
//!
//! x2APIC is used when the firmware already switched the CPU into it (the MMIO window is then
//! dead), when a CPU has an APIC id above 254, or with the `x2apic` kernel flag; `nox2apic`
//! forbids switching.

use crate::acpi;
use crate::arch::{inb, outb};
use crate::mem::phys_to_virt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use x86_64::registers::model_specific::Msr;

static LAPIC_BASE: AtomicU64 = AtomicU64::new(0);
static X2APIC: AtomicBool = AtomicBool::new(false);

/// True when the Local APIC is accessed through MSRs.
pub fn is_x2apic() -> bool {
    X2APIC.load(Ordering::Relaxed)
}

const LAPIC_ID: u32 = 0x20;
const LAPIC_EOI: u32 = 0xB0;
const LAPIC_SVR: u32 = 0xF0;
pub const LAPIC_LVT_TIMER: u32 = 0x320;
pub const LAPIC_TIMER_INIT: u32 = 0x380;
pub const LAPIC_TIMER_CURRENT: u32 = 0x390;
pub const LAPIC_TIMER_DIVIDE: u32 = 0x3E0;

/// Remap the 8259 PICs away from the exception vectors, then mask everything.
pub fn disable_pic() {
    // SAFETY: standard 8259 initialization sequence on ports 0x20/0x21/0xA0/0xA1.
    unsafe {
        outb(0x20, 0x11);
        outb(0xA0, 0x11);
        outb(0x21, 0x20); // master vector offset
        outb(0xA1, 0x28); // slave vector offset
        outb(0x21, 4);
        outb(0xA1, 2);
        outb(0x21, 0x01);
        outb(0xA1, 0x01);
        outb(0x21, 0xFF); // mask all
        outb(0xA1, 0xFF);
    }
}

/// MSR number of an xAPIC register offset in x2APIC mode.
fn x2_msr(reg: u32) -> u32 {
    0x800 + (reg >> 4)
}

pub fn lapic_read(reg: u32) -> u32 {
    if is_x2apic() {
        // SAFETY: x2APIC register MSRs exist once x2APIC mode is enabled.
        return unsafe { Msr::new(x2_msr(reg)).read() as u32 };
    }
    let base = LAPIC_BASE.load(Ordering::Relaxed);
    // SAFETY: LAPIC MMIO registers are 32-bit aligned; base set in `init`.
    unsafe { ((base + reg as u64) as *const u32).read_volatile() }
}

pub fn lapic_write(reg: u32, value: u32) {
    if is_x2apic() {
        // SAFETY: as in `lapic_read`.
        return unsafe { Msr::new(x2_msr(reg)).write(value as u64) };
    }
    let base = LAPIC_BASE.load(Ordering::Relaxed);
    // SAFETY: as above.
    unsafe { ((base + reg as u64) as *mut u32).write_volatile(value) }
}

pub fn lapic_id() -> u32 {
    if is_x2apic() { lapic_read(LAPIC_ID) } else { lapic_read(LAPIC_ID) >> 24 }
}

/// Write the whole ICR. xAPIC: high half first (the low write sends). x2APIC: one 64-bit MSR.
fn icr_send(dest: u32, lo: u32) {
    if is_x2apic() {
        // SAFETY: ICR MSR (0x830) in x2APIC mode; destination is the full 32-bit id.
        unsafe { Msr::new(0x830).write((dest as u64) << 32 | lo as u64) };
    } else {
        icr_wait();
        lapic_write(LAPIC_ICR_HI, dest << 24);
        lapic_write(LAPIC_ICR_LO, lo);
    }
}

const LAPIC_ICR_LO: u32 = 0x300;
const LAPIC_ICR_HI: u32 = 0x310;
const ICR_PENDING: u32 = 1 << 12;
const ICR_ASSERT: u32 = 1 << 14;

fn icr_wait() {
    while lapic_read(LAPIC_ICR_LO) & ICR_PENDING != 0 {
        core::hint::spin_loop();
    }
}

/// Send a fixed-delivery IPI with `vector` to the CPU with LAPIC id `dest`.
pub fn send_ipi(dest: u32, vector: u8) {
    // The ICR is a hi/lo register pair: an interrupt handler sending its own IPI in between would corrupt it.
    let _irq = crate::sync::IrqGuard::new();
    icr_send(dest, vector as u32 | ICR_ASSERT);
}

/// Interrupt one CPU even if it has interrupts off (see `watchdog`).
pub fn send_nmi(dest: u32) {
    let _irq = crate::sync::IrqGuard::new();
    icr_send(dest, (0b100 << 8) | ICR_ASSERT);
}

/// Send an NMI to every CPU except the caller (used to stop the machine on panic).
pub fn nmi_all_others() {
    let _irq = crate::sync::IrqGuard::new();
    // delivery mode NMI (0b100), destination shorthand "all excluding self" (0b11)
    icr_send(0, (0b100 << 8) | ICR_ASSERT | (0b11 << 18));
}

pub fn eoi() {
    lapic_write(LAPIC_EOI, 0);
}

/// Enable the Local APIC on the current CPU (the first call, on the BSP, picks the mode).
pub fn init_lapic() {
    use core::arch::x86_64::__cpuid;
    const ENABLE: u64 = 1 << 11;
    const EXTD: u64 = 1 << 10;
    let mut apic_base = Msr::new(0x1B);
    // SAFETY: IA32_APIC_BASE; read-modify-write of the enable bits only.
    let cur = unsafe { apic_base.read() };
    if LAPIC_BASE.load(Ordering::Relaxed) == 0 && !is_x2apic() {
        // CPUID leaf 1 is always valid (the intrinsic is safe to call on x86-64).
        let has_x2 = __cpuid(1).ecx & (1 << 21) != 0;
        let big_ids = acpi::madt().cpu_apic_ids[..acpi::madt().cpu_count].iter().any(|&id| id > 254);
        let forced = crate::boot::has_flag("x2apic");
        let forbidden = crate::boot::has_flag("nox2apic");
        if has_x2 && (cur & EXTD != 0 || ((big_ids || forced) && !forbidden)) {
            X2APIC.store(true, Ordering::Relaxed);
        } else if cur & EXTD != 0 {
            panic!("firmware left the APIC in x2APIC mode but the CPU does not report x2APIC");
        }
    }
    if is_x2apic() {
        // SAFETY: switching xAPIC -> x2APIC requires going through "enabled, xAPIC" first only
        // when the APIC is disabled; setting both bits from the enabled state is the documented path.
        unsafe {
            if cur & ENABLE == 0 {
                apic_base.write(cur | ENABLE);
            }
            apic_base.write(apic_base.read() | ENABLE | EXTD);
        }
    } else {
        // SAFETY: as above.
        unsafe { apic_base.write(cur | ENABLE) };
        let lapic = acpi::madt().lapic_addr;
        crate::vmm::ensure_mapped(lapic, 4096, crate::vmm::MMIO);
        LAPIC_BASE.store(phys_to_virt(lapic), Ordering::Relaxed);
    }
    lapic_write(LAPIC_SVR, 0x100 | crate::idt::SPURIOUS_VECTOR as u32);
}

fn ioapic_read(base: u64, reg: u32) -> u32 {
    // SAFETY: IOREGSEL at +0x00, IOWIN at +0x10, both 32-bit MMIO.
    unsafe {
        (base as *mut u32).write_volatile(reg);
        ((base + 0x10) as *const u32).read_volatile()
    }
}

fn ioapic_write(base: u64, reg: u32, value: u32) {
    // SAFETY: as above.
    unsafe {
        (base as *mut u32).write_volatile(reg);
        ((base + 0x10) as *mut u32).write_volatile(value);
    }
}

/// IOREGSEL and IOWIN are one register pair: an access to an entry must not be interleaved.
static IOAPIC: crate::sync::IrqLock<()> = crate::sync::IrqLock::new(());

/// An IO-APIC input of a device that holds its line until served (level triggered).
#[derive(Clone, Copy)]
pub struct Line {
    base: u64,
    pin: u32,
    /// The redirection entry's low word, without the mask bit.
    low: u32,
}

impl Line {
    pub fn set_masked(&self, masked: bool) {
        let _guard = IOAPIC.lock();
        ioapic_write(self.base, 0x10 + self.pin * 2, self.low | u32::from(masked) << 16);
    }
}

/// Route the level-triggered, active-low input `gsi` to `vector` on the CPU with LAPIC id
/// `dest`, masked. The handler masks it before returning, so that it does not fire again
/// until the device has been served.
pub fn route_level_low(gsi: u32, vector: u8, dest: u32) -> Option<Line> {
    for io in acpi::madt().ioapics.iter().flatten() {
        crate::vmm::ensure_mapped(io.addr as u64, 4096, crate::vmm::MMIO);
        let base = phys_to_virt(io.addr as u64);
        let guard = IOAPIC.lock();
        let max_entry = (ioapic_read(base, 1) >> 16) & 0xFF;
        if gsi >= io.gsi_base && gsi <= io.gsi_base + max_entry {
            let line = Line { base, pin: gsi - io.gsi_base, low: u32::from(vector) | 1 << 13 | 1 << 15 };
            ioapic_write(base, 0x10 + line.pin * 2 + 1, dest << 24);
            drop(guard);
            line.set_masked(true);
            return Some(line);
        }
    }
    None
}

/// Route an ISA IRQ to `vector` on the CPU with LAPIC id `dest`, honoring any
/// interrupt source override from the MADT.
pub fn route_isa_irq(irq: u8, vector: u8, dest: u32) -> Result<(), &'static str> {
    let madt = acpi::madt();
    let (mut gsi, mut flags) = (irq as u32, 0u16);
    for o in madt.overrides.iter().flatten() {
        if o.source == irq {
            gsi = o.gsi;
            flags = o.flags;
        }
    }
    for io in madt.ioapics.iter().flatten() {
        crate::vmm::ensure_mapped(io.addr as u64, 4096, crate::vmm::MMIO);
        let base = phys_to_virt(io.addr as u64);
        let max_entry = (ioapic_read(base, 1) >> 16) & 0xFF;
        if gsi >= io.gsi_base && gsi <= io.gsi_base + max_entry {
            let pin = gsi - io.gsi_base;
            // ISA default: active high, edge triggered.
            let active_low = flags & 0b11 == 0b11;
            let level = (flags >> 2) & 0b11 == 0b11;
            let mut low = vector as u32;
            if active_low {
                low |= 1 << 13;
            }
            if level {
                low |= 1 << 15;
            }
            ioapic_write(base, 0x10 + pin * 2 + 1, dest << 24);
            ioapic_write(base, 0x10 + pin * 2, low);
            return Ok(());
        }
    }
    Err("no IO-APIC handles this IRQ")
}

/// Drain stale bytes from the PS/2 controller output buffer.
pub fn flush_ps2() {
    // SAFETY: PS/2 controller status (0x64) and data (0x60) ports.
    unsafe {
        // A floating bus (no i8042, as on some newer machines) reads 0xFF forever: bound the loop.
        for _ in 0..64 {
            let st = inb(0x64);
            if st == 0xFF || st & 1 == 0 {
                break;
            }
            inb(0x60);
        }
    }
}
