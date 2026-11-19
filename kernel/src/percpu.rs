//! Per-CPU data. Each CPU's GS base points at its `PerCpu` permanently (the kernel never
//! uses `swapgs`; user code cannot change GS base while CR4.FSGSBASE is off).
//! Field offsets 0/8/16 are used by assembly (syscall entry, `this_cpu`); keep `#[repr(C)]`
//! and do not reorder them.

use crate::sched::CpuSched;
use alloc::boxed::Box;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering, AtomicU32};
use x86_64::structures::tss::TaskStateSegment;

pub const MAX_CPUS: usize = 64;

#[repr(C)]
pub struct PerCpu {
    /// Top of the current task's kernel stack (offset 0, used by syscall entry).
    pub kernel_rsp: AtomicU64,
    /// Scratch for the user rsp during syscall entry (offset 8).
    pub user_rsp: AtomicU64,
    /// Address of this struct (offset 16), so `this_cpu` is one `mov` from `gs:`.
    self_ptr: u64,
    /// Dense index, 0 = the bootstrap processor.
    pub id: usize,
    pub lapic_id: u32,
    /// Set once the CPU has finished its own initialisation and takes part in scheduling.
    pub online: AtomicBool,
    /// Page-table root (CR3) currently loaded; published *before* each CR3 write so TLB
    /// shootdowns can tell which CPUs may cache a given address space.
    pub root: AtomicU64,
    /// A TLB shootdown for this CPU is outstanding (see `smp::tlb_shootdown`).
    pub tlb_pending: AtomicBool,
    /// This CPU's TSS (rsp0 is rewritten on every task switch).
    pub tss: AtomicPtr<TaskStateSegment>,
    /// Spin locks (`sync::SpinLock`) held on this CPU: while non-zero the running task is not
    /// preempted (`sched::preempt_point` defers), so a spin-lock holder is always running.
    pub preempt_off: AtomicU32,
    /// Where the outermost of those locks was taken (`&'static Location`, for diagnostics).
    pub preempt_off_at: AtomicU64,
    pub sched: CpuSched,
}

// SAFETY: every mutable field is atomic or guarded by the discipline documented on `CpuSched`.
unsafe impl Sync for PerCpu {}

static CPUS: [AtomicPtr<PerCpu>; MAX_CPUS] = [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Allocate and register the next CPU slot. Returns `None` when `MAX_CPUS` is reached.
pub fn register(lapic_id: u32) -> Option<&'static PerCpu> {
    let id = COUNT.load(Ordering::Relaxed);
    if id >= MAX_CPUS {
        return None;
    }
    let cpu: &'static mut PerCpu = Box::leak(Box::new(PerCpu {
        kernel_rsp: AtomicU64::new(0),
        user_rsp: AtomicU64::new(0),
        self_ptr: 0,
        id,
        lapic_id,
        online: AtomicBool::new(false),
        root: AtomicU64::new(0),
        tlb_pending: AtomicBool::new(false),
        tss: AtomicPtr::new(core::ptr::null_mut()),
        preempt_off: AtomicU32::new(0),
        preempt_off_at: AtomicU64::new(0),
        sched: CpuSched::new(),
    }));
    cpu.self_ptr = cpu as *const PerCpu as u64;
    let cpu: &'static PerCpu = cpu;
    CPUS[id].store(cpu as *const PerCpu as *mut PerCpu, Ordering::Release);
    COUNT.store(id + 1, Ordering::Release);
    Some(cpu)
}

/// Point this CPU's GS base at `cpu`. Must come after the last segment-register load of
/// `gdt::init*` (loading a null GS selector can clear the base).
pub fn install(cpu: &'static PerCpu) {
    use x86_64::registers::model_specific::GsBase;
    GsBase::write(x86_64::VirtAddr::new(cpu as *const PerCpu as u64));
}

/// Register and install the bootstrap processor (slot 0). Needs the heap.
pub fn init_bsp() -> &'static PerCpu {
    let cpu = register(crate::apic::lapic_id()).expect("no cpu slot for the BSP");
    cpu.tss.store(crate::gdt::bsp_tss(), Ordering::Relaxed);
    cpu.root.store(x86_64::registers::control::Cr3::read().0.start_address().as_u64(), Ordering::Relaxed);
    install(cpu);
    cpu
}

/// The calling CPU's data. If interrupts are enabled the task may migrate right after the
/// call, so callers that care must disable interrupts first.
#[inline]
pub fn this_cpu() -> &'static PerCpu {
    let p: u64;
    // SAFETY: GS base points at a live, leaked `PerCpu` whose `self_ptr` is at offset 16.
    unsafe {
        asm!("mov {}, gs:[16]", out(reg) p, options(nostack, readonly, preserves_flags));
        &*(p as *const PerCpu)
    }
}

/// Number of registered CPUs (some may not be online yet).
pub fn count() -> usize {
    COUNT.load(Ordering::Acquire)
}

pub fn cpu(id: usize) -> Option<&'static PerCpu> {
    // SAFETY: slots are either null or point at a leaked `PerCpu`.
    unsafe { CPUS.get(id)?.load(Ordering::Acquire).as_ref() }
}

pub fn iter() -> impl Iterator<Item = &'static PerCpu> {
    (0..count()).filter_map(cpu)
}

/// CPUs that are up and scheduling.
pub fn online_count() -> usize {
    iter().filter(|c| c.online.load(Ordering::Acquire)).count()
}
