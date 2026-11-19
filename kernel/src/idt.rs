//! IDT, assembly entry stubs and the central trap dispatcher.
//!
//! Every vector enters through a small stub that normalizes the stack (pushes
//! a dummy error code when the CPU does not), pushes the vector, then jumps to
//! `isr_common`, which saves all general registers and calls
//! `interrupt_dispatch` with a `&mut TrapFrame`.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};
use spin::Once;

#[repr(C)]
#[derive(Debug)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

global_asm!(
    r#"
    .altmacro
    .macro isr_stub n
    isr_stub_\n:
        .if (\n == 8) || (\n >= 10 && \n <= 14) || (\n == 17) || (\n == 21) || (\n == 29) || (\n == 30)
        .else
            push 0
        .endif
        push \n
        jmp isr_common
    .endm

    .macro isr_entry n
        .quad isr_stub_\n
    .endm

    .section .text
    .set i, 0
    .rept 256
        isr_stub %i
        .set i, i + 1
    .endr

    isr_common:
        push rax
        push rbx
        push rcx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15
        mov rdi, rsp
        cld
        call interrupt_dispatch
        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rcx
        pop rbx
        pop rax
        add rsp, 16
        iretq

    .section .rodata
    .balign 8
    .global isr_stub_table
    isr_stub_table:
    .set i, 0
    .rept 256
        isr_entry %i
        .set i, i + 1
    .endr
    .noaltmacro
    .section .text
    "#
);

unsafe extern "C" {
    static isr_stub_table: [usize; 256];
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl Entry {
    const MISSING: Entry =
        Entry { offset_low: 0, selector: 0, ist: 0, attr: 0, offset_mid: 0, offset_high: 0, zero: 0 };

    fn new(handler: usize, selector: u16, ist: u8, attr: u8) -> Self {
        Entry {
            offset_low: handler as u16,
            selector,
            ist,
            attr,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            zero: 0,
        }
    }
}

#[repr(C, align(16))]
struct Idt([Entry; 256]);

#[repr(C, packed)]
struct Idtr {
    limit: u16,
    base: u64,
}

static IDT: Once<Idt> = Once::new();

/// Present, ring 0 interrupt gate.
const GATE_KERNEL: u8 = 0x8E;
/// Present, ring 3-callable interrupt gate (for `int3` from user mode later).
const GATE_USER: u8 = 0xEE;

pub fn init() {
    let sel = crate::gdt::selectors().kernel_code.0;
    let idt = IDT.call_once(|| {
        let mut idt = Idt([Entry::MISSING; 256]);
        for (v, e) in idt.0.iter_mut().enumerate() {
            // SAFETY: isr_stub_table is a 256-entry table emitted by the asm above.
            let handler = unsafe { isr_stub_table[v] };
            let ist = if v == 8 { crate::gdt::DOUBLE_FAULT_IST } else { 0 };
            let attr = if v == 3 { GATE_USER } else { GATE_KERNEL };
            *e = Entry::new(handler, sel, ist, attr);
        }
        idt
    });
    let idtr = Idtr {
        limit: (core::mem::size_of::<Idt>() - 1) as u16,
        base: idt as *const Idt as u64,
    };
    // SAFETY: the IDT is 'static and fully initialized.
    unsafe { asm!("lidt [{}]", in(reg) &idtr, options(readonly, nostack, preserves_flags)) };
}

pub type Handler = fn(&mut TrapFrame);

static HANDLERS: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];

/// Install a handler for `vector`. Handlers run with interrupts disabled and
/// must not take locks that non-interrupt code may hold (e.g. the print locks).
pub fn register(vector: u8, handler: Handler) {
    HANDLERS[vector as usize].store(handler as usize, Ordering::Release);
}

pub const SPURIOUS_VECTOR: u8 = 0xFF;

const EXCEPTION_NAMES: [&str; 32] = [
    "divide error", "debug", "non-maskable interrupt", "breakpoint", "overflow",
    "bound range exceeded", "invalid opcode", "device not available", "double fault",
    "coprocessor segment overrun", "invalid TSS", "segment not present",
    "stack-segment fault", "general protection fault", "page fault", "reserved",
    "x87 floating point", "alignment check", "machine check", "SIMD floating point",
    "virtualization", "control protection", "reserved", "reserved", "reserved",
    "reserved", "reserved", "reserved", "hypervisor injection", "VMM communication",
    "security exception", "reserved",
];

#[unsafe(no_mangle)]
extern "C" fn interrupt_dispatch(frame: &mut TrapFrame) {
    let vector = frame.vector as usize;
    let handler = HANDLERS[vector].load(Ordering::Acquire);
    if handler != 0 {
        // SAFETY: only `register` stores here, and it stores valid `Handler` pointers.
        let handler: Handler = unsafe { core::mem::transmute(handler) };
        handler(frame);
    } else if vector < 32 {
        if frame.cs & 3 == 3 && vector != 2 && vector != 8 && vector != 18 {
            if vector == 14 {
                // Demand paging / copy-on-write. CR2 first: it is per CPU and we may migrate.
                let cr2 = x86_64::registers::control::Cr2::read_raw();
                if user_page_fault(frame, cr2) {
                    crate::signal::on_trap_return(frame);
                    return;
                }
            }
            if user_fault(frame) {
                return;
            }
        }
        unhandled_exception(frame);
    }
    if vector >= 32 && vector != SPURIOUS_VECTOR as usize {
        crate::apic::eoi();
        crate::sched::preempt_point();
        if frame.cs & 3 == 3 {
            crate::proc::check_killed();
            crate::signal::on_trap_return(frame);
        }
    }
}

/// Try to resolve a page fault from user mode. Interrupts stay enabled while we work (we
/// interrupted user code, so no kernel lock is held); returns true if the access can be retried.
fn user_page_fault(frame: &TrapFrame, cr2: u64) -> bool {
    use crate::umem::Fault;
    let Some(p) = crate::proc::current() else { return false };
    let err = frame.error_code;
    x86_64::instructions::interrupts::enable();
    let r = p.handle_fault(cr2, err & 2 != 0, err & 16 != 0);
    x86_64::instructions::interrupts::disable();
    match r {
        Ok(()) => {
            drop(p);
            crate::proc::check_killed();
            true
        }
        Err(Fault::Segv) => false,
        Err(f) => {
            let pid = p.pid;
            crate::println!("process {pid}: {} at {cr2:#x}; terminated", if f == Fault::NoMem { "out of memory" } else { "bus error (file mapping failed)" });
            drop(p);
            crate::proc::exit_current_process(if f == Fault::NoMem { 137 } else { 135 })
        }
    }
}

/// A user-mode exception: report it and terminate the offending process (the kernel carries on).
/// Exit status follows the shell convention 128 + signal number.
fn user_fault(frame: &mut TrapFrame) -> bool {
    let name = EXCEPTION_NAMES[frame.vector as usize];
    let (sig, code) = match frame.vector {
        0 | 16 | 19 => (abi::sig::FPE, abi::sig::FPE_INTDIV), // arithmetic
        6 => (abi::sig::ILL, abi::sig::ILL_ILLOPC),           // invalid opcode
        _ => (abi::sig::SEGV, if frame.error_code & 1 != 0 { abi::sig::SEGV_ACCERR } else { abi::sig::SEGV_MAPERR }),
    };
    let status = 128 + sig as i32;
    let cr2 = if frame.vector == 14 { x86_64::registers::control::Cr2::read_raw() } else { 0 };
    // A handler (e.g. a stack-overflow reporter on a signal stack) gets the first chance.
    if crate::signal::on_fault(frame, (sig, cr2, code)) {
        return true;
    }
    let pid = crate::proc::current().map_or(0, |p| p.pid);
    if frame.vector == 14 {
        crate::println!("process {pid}: page fault at {cr2:#x} (rip {:#x}, rsp {:#x}, error {:#x}); terminated", frame.rip, frame.rsp, frame.error_code);
        // After a call to a bad address the return address is at the top of the stack: print a few
        // words so the caller can be found (static-PIE binaries have no symbols to resolve it).
        if let Ok(w) = crate::usercopy::read_struct::<[u64; 4]>(frame.rsp) {
            crate::println!("  stack: {:#x} {:#x} {:#x} {:#x}", w[0], w[1], w[2], w[3]);
        }
    } else {
        crate::println!("process {pid}: {name} at rip {:#x} (error {:#x}); terminated", frame.rip, frame.error_code);
    }
    crate::proc::exit_current_process(status)
}

fn unhandled_exception(frame: &TrapFrame) -> ! {
    let name = EXCEPTION_NAMES[frame.vector as usize];
    let cr2 = x86_64::registers::control::Cr2::read_raw();
    if crate::kstack::is_guard_address(frame.rsp) || (frame.vector == 14 && crate::kstack::is_guard_address(cr2)) {
        crate::println!("KERNEL STACK OVERFLOW: stack pointer {:#x} reached a guard page", frame.rsp);
    }
    if frame.vector == 14 {
        panic!(
            "EXCEPTION: {name} at {:#x}\n  accessed address {cr2:#x}, error code {:#x}\n{frame:#x?}",
            frame.rip, frame.error_code
        );
    }
    panic!(
        "EXCEPTION: {name} at {:#x}, error code {:#x}\n{frame:#x?}",
        frame.rip, frame.error_code
    );
}
