//! Symmetric multiprocessing: application-processor start-up (Limine MP request), IPIs
//! (reschedule, TLB shootdown) and the panic-time "stop everybody" NMI.
//!
//! Vectors: 0xFC reschedule, 0xFD TLB shootdown (0xFF is the LAPIC spurious vector).

use crate::percpu::{self, PerCpu};
use crate::{apic, boot, gdt, idt, sched, syscall, time, vmm};
use core::sync::atomic::{AtomicBool, Ordering, fence};
use limine::mp::Cpu;

pub const RESCHED_VECTOR: u8 = 0xFC;
pub const TLB_VECTOR: u8 = 0xFD;

static PANICKING: AtomicBool = AtomicBool::new(false);

/// Install the IPI handlers and start every application processor. Needs the heap, the
/// scheduler and the BSP's timer; call before spawning most tasks so they spread out.
pub fn init() {
    idt::register(RESCHED_VECTOR, |_| percpu::this_cpu().sched.request_resched());
    idt::register(TLB_VECTOR, |_| service_tlb());
    idt::register(2, |_| {
        // NMI: only ever sent by a panicking CPU.
        if PANICKING.load(Ordering::Relaxed) {
            crate::arch::halt_forever();
        }
    });

    let Some(resp) = boot::SMP.get_response() else {
        info!("smp: bootloader gave no MP response; running on one cpu");
        return;
    };
    let bsp = resp.bsp_lapic_id();
    let mut started = 0usize;
    for cpu in resp.cpus() {
        if cpu.lapic_id == bsp {
            continue;
        }
        let Some(pc) = percpu::register(cpu.lapic_id) else {
            warn!("smp: more than {} cpus; ignoring lapic {}", percpu::MAX_CPUS, cpu.lapic_id);
            continue;
        };
        cpu.extra.store(pc as *const PerCpu as u64, Ordering::Release);
        cpu.goto_address.write(ap_entry);
        started += 1;
    }

    // Wait (with a timeout) for the APs to report in.
    let deadline = time::ticks() + 2 * time::TICK_HZ;
    while percpu::online_count() < 1 + started && time::ticks() < deadline {
        core::hint::spin_loop();
    }
    let online = percpu::online_count();
    if online < 1 + started {
        warn!("smp: only {} of {} cpus came up", online, 1 + started);
    }
    info!("smp: {} cpu(s) online", online);
}

/// First code an application processor runs (on a bootloader-provided stack).
///
/// # Safety
/// Called by the bootloader through `goto_address` with a valid `Cpu` entry whose `extra`
/// field holds a `&'static PerCpu`.
unsafe extern "C" fn ap_entry(info: &Cpu) -> ! {
    // SAFETY: `init` stored a pointer to a leaked PerCpu before releasing this CPU.
    let cpu: &'static PerCpu = unsafe { &*(info.extra.load(Ordering::Acquire) as *const PerCpu) };

    {
        use x86_64::registers::control::{Cr0, Cr0Flags};
        use x86_64::registers::model_specific::{Efer, EferFlags};
        // The kernel maps with NX and relies on supervisor write protection.
        // SAFETY: both only tighten what the BSP already runs with.
        unsafe {
            Efer::update(|f| *f |= EferFlags::NO_EXECUTE_ENABLE);
            Cr0::update(|f| *f |= Cr0Flags::WRITE_PROTECT);
        }
    }
    crate::cpustate::init_cpu();
    gdt::init_ap(cpu);
    percpu::install(cpu); // after the segment loads in init_ap
    idt::init();
    // Use the kernel's page tables, not whatever the bootloader left us with.
    vmm::activate_root(vmm::kernel_root());
    apic::init_lapic();
    syscall::init();
    sched::init_ap(cpu);
    time::init_ap();
    cpu.online.store(true, Ordering::Release);
    // This boot context is now the idle task of this CPU: interrupts (the tick, the
    // reschedule IPI) switch to real work and back here when there is none.
    loop {
        x86_64::instructions::interrupts::enable_and_hlt();
    }
}

/// Wake `cpu` out of `hlt` so it looks at its run queue.
pub fn kick(cpu: &PerCpu) {
    apic::send_ipi(cpu.lapic_id, RESCHED_VECTOR);
}

/// Perform a pending TLB flush request for this CPU (IPI handler, and spin loops that wait with
/// interrupts off so two CPUs shooting at each other cannot deadlock).
pub fn service_tlb() {
    if percpu::this_cpu().tlb_pending.swap(false, Ordering::AcqRel) {
        // No global pages are used, so a CR3 reload drops every translation.
        x86_64::instructions::tlb::flush_all();
    }
}

/// Invalidate other CPUs' cached translations after a page-table change, and wait until they
/// have done it. `root` = the address space that changed (only CPUs running it are asked), or 0
/// for the kernel half (every CPU). The caller has already flushed its own TLB and must not hold
/// locks that code with interrupts off on another CPU could be spinning on.
pub fn tlb_shootdown(root: u64) {
    if percpu::count() == 1 {
        return;
    }
    let _irq = crate::sync::IrqGuard::new();
    let me = percpu::this_cpu();
    // Page-table stores must be visible before we sample `root` of the other CPUs (pairs with
    // the SeqCst publish in `vmm::activate_root`).
    fence(Ordering::SeqCst);
    let mut targets = 0u64;
    for c in percpu::iter() {
        if c.id == me.id || !c.online.load(Ordering::Acquire) {
            continue;
        }
        if root != 0 && c.root.load(Ordering::SeqCst) != root {
            continue;
        }
        c.tlb_pending.store(true, Ordering::SeqCst);
        apic::send_ipi(c.lapic_id, TLB_VECTOR);
        targets |= 1 << c.id;
    }
    for c in percpu::iter().filter(|c| targets & (1 << c.id) != 0) {
        while c.tlb_pending.load(Ordering::Acquire) {
            service_tlb();
            core::hint::spin_loop();
        }
    }
}

/// Panic path: claim the panic (returns false if another CPU already did, in which case the
/// caller should just stop) and stop all the other CPUs.
pub fn begin_panic() -> bool {
    if PANICKING.swap(true, Ordering::SeqCst) {
        return false;
    }
    if percpu::count() > 1 {
        apic::nmi_all_others();
    }
    true
}
