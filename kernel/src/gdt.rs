//! GDT and TSS. Layout is fixed up front so `syscall`/`sysret` (M5) work:
//! null, kernel code, kernel data, user data (32-bit slot placeholder),
//! user data, user code, TSS.

use spin::LazyLock as Lazy;
use x86_64::VirtAddr;
use x86_64::instructions::segmentation::{CS, DS, ES, FS, GS, SS, Segment};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;

/// IST slot (1-based in hardware) used by the double fault handler.
pub const DOUBLE_FAULT_IST: u8 = 1;
const STACK_SIZE: usize = 5 * 4096;

#[repr(align(16))]
#[allow(dead_code)]
struct Stack([u8; STACK_SIZE]);

static mut DOUBLE_FAULT_STACK: Stack = Stack([0; STACK_SIZE]);

/// The TSS must be mutable: `rsp0` is rewritten on every task switch.
static mut TSS: TaskStateSegment = TaskStateSegment::new();

/// The bootstrap processor's TSS.
pub fn bsp_tss() -> *mut TaskStateSegment {
    &raw mut TSS
}

/// Set the stack the CPU switches to on a ring 3 -> ring 0 transition (this CPU's TSS).
pub fn set_rsp0(top: u64) {
    let tss = crate::percpu::this_cpu().tss.load(core::sync::atomic::Ordering::Relaxed);
    // SAFETY: each CPU's TSS is written only by that CPU's scheduler (interrupts off); the
    // CPU itself only reads this field.
    unsafe { (&raw mut (*tss).privilege_stack_table[0]).write_unaligned(VirtAddr::new(top)) };
}

pub struct Selectors {
    pub kernel_code: SegmentSelector,
    pub kernel_data: SegmentSelector,
    pub user_data: SegmentSelector,
    pub user_code: SegmentSelector,
    tss: SegmentSelector,
}

static GDT: Lazy<(GlobalDescriptorTable, Selectors)> = Lazy::new(|| {
    let mut gdt = GlobalDescriptorTable::new();
    let kernel_code = gdt.append(Descriptor::kernel_code_segment());
    let kernel_data = gdt.append(Descriptor::kernel_data_segment());
    let _user32_placeholder = gdt.append(Descriptor::user_data_segment());
    let user_data = gdt.append(Descriptor::user_data_segment());
    let user_code = gdt.append(Descriptor::user_code_segment());
    // SAFETY: TSS is a static; the IST entry is written before the descriptor is loaded.
    let tss = unsafe {
        let base = &raw const DOUBLE_FAULT_STACK as u64;
        (&raw mut TSS.interrupt_stack_table[DOUBLE_FAULT_IST as usize - 1])
            .write_unaligned(VirtAddr::new(base + STACK_SIZE as u64));
        gdt.append(Descriptor::tss_segment(&*(&raw const TSS)))
    };
    (gdt, Selectors { kernel_code, kernel_data, user_data, user_code, tss })
});

pub fn selectors() -> &'static Selectors {
    &GDT.1
}

pub fn init() {
    GDT.0.load();
    let s = selectors();
    // SAFETY: the selectors refer to descriptors in the GDT just loaded.
    unsafe {
        CS::set_reg(s.kernel_code);
        SS::set_reg(s.kernel_data);
        DS::set_reg(s.kernel_data);
        ES::set_reg(s.kernel_data);
        FS::set_reg(SegmentSelector(0));
        GS::set_reg(SegmentSelector(0));
        load_tss(s.tss);
    }
}

/// Build and load a private GDT and TSS (with its own double-fault stack) for an application
/// processor. The segment layout is identical to the BSP's, so `selectors()` stays valid.
pub fn init_ap(cpu: &crate::percpu::PerCpu) {
    use alloc::{boxed::Box, vec};
    let df_stack = Box::leak(vec![0u8; STACK_SIZE].into_boxed_slice());
    let tss: &'static mut TaskStateSegment = Box::leak(Box::new(TaskStateSegment::new()));
    tss.interrupt_stack_table[DOUBLE_FAULT_IST as usize - 1] =
        VirtAddr::new(df_stack.as_ptr() as u64 + STACK_SIZE as u64);
    let tss_ptr: *mut TaskStateSegment = tss;
    cpu.tss.store(tss_ptr, core::sync::atomic::Ordering::Relaxed);

    let mut gdt = GlobalDescriptorTable::new();
    let kernel_code = gdt.append(Descriptor::kernel_code_segment());
    let kernel_data = gdt.append(Descriptor::kernel_data_segment());
    gdt.append(Descriptor::user_data_segment()); // user32 placeholder
    gdt.append(Descriptor::user_data_segment());
    gdt.append(Descriptor::user_code_segment());
    // SAFETY: the TSS is leaked, so it lives forever; only this CPU writes its rsp0.
    let tss_sel = gdt.append(Descriptor::tss_segment(unsafe { &*tss_ptr }));
    let s = selectors();
    assert!(kernel_code == s.kernel_code && kernel_data == s.kernel_data && tss_sel == s.tss, "AP GDT layout differs from the BSP's");
    let gdt: &'static GlobalDescriptorTable = Box::leak(Box::new(gdt));
    gdt.load();
    // SAFETY: the selectors refer to descriptors in the GDT just loaded.
    unsafe {
        CS::set_reg(s.kernel_code);
        SS::set_reg(s.kernel_data);
        DS::set_reg(s.kernel_data);
        ES::set_reg(s.kernel_data);
        FS::set_reg(SegmentSelector(0));
        GS::set_reg(SegmentSelector(0));
        load_tss(tss_sel);
    }
}
