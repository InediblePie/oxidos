//! Per-CPU architectural state setup: SSE/FXSAVE enablement, per-task FPU/SSE state, and the
//! CPU-enforced isolation features (SMEP, SMAP, UMIP).
//!
//! The kernel itself is compiled soft-float and never touches XMM/x87 registers, so only tasks
//! that belong to a user process need their FPU state switched. It is saved/restored eagerly
//! with `fxsave`/`fxrstor` on every switch between such tasks (kernel tasks leave the registers
//! alone, which keeps the previous user task's state intact until it is restored).
//!
//! SMAP needs no `stac`/`clac` windows: `usercopy` never dereferences user virtual addresses, it
//! translates through the process page tables and accesses the frames via the HHDM.

use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU8, Ordering};
use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};

/// 512-byte `fxsave` image; must be 16-byte aligned.
#[repr(C, align(16))]
pub struct FpuArea(UnsafeCell<[u8; 512]>);

// SAFETY: an area is only touched by the CPU currently running its task (or while the task is
// being created), serialised by the scheduler's `on_cpu` handshake.
unsafe impl Sync for FpuArea {}
unsafe impl Send for FpuArea {}

impl FpuArea {
    /// The reset state user code expects: x87 control word 0x037F, MXCSR 0x1F80 (all exceptions
    /// masked, round to nearest).
    pub fn new() -> FpuArea {
        let mut b = [0u8; 512];
        b[0..2].copy_from_slice(&0x037Fu16.to_le_bytes());
        b[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
        b[28..32].copy_from_slice(&0xFFFFu32.to_le_bytes()); // MXCSR_MASK
        FpuArea(UnsafeCell::new(b))
    }

    /// Overwrite the image with the reset state (used by `exec`).
    ///
    /// # Safety
    /// As for `save`.
    pub unsafe fn reset(&self) {
        // SAFETY: exclusivity per the contract.
        unsafe { *self.0.get() = FpuArea::new().0.into_inner() };
    }

    /// Save the live registers into this area.
    ///
    /// # Safety
    /// Interrupts off; the caller owns the task this area belongs to.
    pub unsafe fn save(&self) {
        // SAFETY: the area is 16-byte aligned and 512 bytes; caller guarantees exclusivity.
        unsafe { core::arch::asm!("fxsave [{}]", in(reg) self.0.get(), options(nostack, preserves_flags)) };
    }

    /// Load the registers from this area.
    ///
    /// # Safety
    /// As for `save`; the area holds a valid image (it only ever comes from `new` or `save`).
    pub unsafe fn restore(&self) {
        // SAFETY: as above.
        unsafe { core::arch::asm!("fxrstor [{}]", in(reg) self.0.get(), options(nostack, preserves_flags)) };
    }
}

/// The calling user task's live FPU/SSE registers as an `fxsave` image (kernel code never
/// touches the FPU, so they are still the interrupted user code's).
pub fn save_live() -> [u8; 512] {
    let a = FpuArea::new();
    // SAFETY: a local area; the registers belong to the running task.
    unsafe {
        a.save();
        *a.0.get()
    }
}

/// Load an image coming from user memory. Reserved MXCSR bits are cleared (they would fault).
pub fn restore_live(img: &[u8; 512]) {
    let mut b = *img;
    let mx = u32::from_le_bytes([b[24], b[25], b[26], b[27]]) & 0xFFBF;
    b[24..28].copy_from_slice(&mx.to_le_bytes());
    let a = FpuArea(UnsafeCell::new(b));
    // SAFETY: a local, aligned image with a sanitised MXCSR.
    unsafe { a.restore() };
}

/// Bit set of features that ended up enabled (identical on every CPU we have seen).
static ENABLED: AtomicU8 = AtomicU8::new(0);
const SMEP: u8 = 1;
const SMAP: u8 = 2;
const UMIP: u8 = 4;

/// Enable SSE/FXSAVE and, where the CPU has them, SMEP/SMAP/UMIP. Run on every CPU, early.
pub fn init_cpu() {
    // SAFETY: CPUID leaves 1 and 7 are architectural (leaf 7 is gated on the max leaf).
    let (l1, l7) = unsafe {
        let max = __cpuid(0).eax;
        (__cpuid(1), if max >= 7 { __cpuid_count(7, 0) } else { core::mem::zeroed() })
    };
    assert!(l1.edx & (1 << 24) != 0 && l1.edx & (1 << 25) != 0, "CPU lacks FXSR/SSE");
    // SAFETY: standard control-register bits for FPU/SSE use; hardening bits only tighten access.
    unsafe {
        Cr0::update(|f| {
            f.remove(Cr0Flags::EMULATE_COPROCESSOR);
            f.insert(Cr0Flags::MONITOR_COPROCESSOR);
            f.remove(Cr0Flags::TASK_SWITCHED);
        });
        let mut want = Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE;
        let mut got = 0;
        if l7.ebx & (1 << 7) != 0 {
            want |= Cr4Flags::SUPERVISOR_MODE_EXECUTION_PROTECTION;
            got |= SMEP;
        }
        if l7.ebx & (1 << 20) != 0 {
            want |= Cr4Flags::SUPERVISOR_MODE_ACCESS_PREVENTION;
            got |= SMAP;
        }
        if l7.ecx & (1 << 2) != 0 {
            want |= Cr4Flags::USER_MODE_INSTRUCTION_PREVENTION;
            got |= UMIP;
        }
        Cr4::update(|f| *f |= want);
        ENABLED.fetch_or(got, Ordering::Relaxed);
    }
    // Start from a clean x87/SSE state (the firmware may have left anything in there).
    // SAFETY: `fninit` and `ldmxcsr` are valid once CR0/CR4 are set up above.
    unsafe {
        let mxcsr = 0x1F80u32;
        core::arch::asm!("fninit", "ldmxcsr [{}]", in(reg) &mxcsr, options(nostack));
    }
}

pub fn report() -> alloc::string::String {
    let e = ENABLED.load(Ordering::Relaxed);
    let on = |b| if e & b != 0 { "on" } else { "off" };
    alloc::format!("fxsave on, smep {}, smap {}, umip {}", on(SMEP), on(SMAP), on(UMIP))
}
