//! Notices a processor that has stopped taking timer interrupts, which means it is spinning with
//! interrupts off (a deadlock) or worse, and says where.
//!
//! Every CPU notes the time at each of its ticks and looks at the others' notes. One that is more
//! than `LIMIT_NS` old gets a non-maskable interrupt, whose handler records what that CPU was
//! doing. A thread writes the record to the log, and `/sys/stuck` keeps it. Nothing is done to
//! the stuck CPU: this is a diagnosis, not a recovery.
//!
//! The kernel's code addresses in a report are turned into names with
//! `llvm-nm -n -C target/x86_64-unknown-none/release/kernel`.

use crate::percpu::{self, MAX_CPUS};
use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const LIMIT_NS: u64 = 4_000_000_000;
/// Return addresses found on the stack that a record holds.
const CALLERS: usize = 16;

struct Cpu {
    /// The monotonic time of the last tick, 0 before the first.
    beat: AtomicU64,
    /// An NMI has been sent and no tick seen since.
    asked: AtomicBool,
    recorded: AtomicBool,
    printed: AtomicBool,
    rip: AtomicU64,
    rsp: AtomicU64,
    rflags: AtomicU64,
    /// Where the outermost spin lock it holds was taken (a `&Location`), 0 for none.
    lock: AtomicU64,
    callers: [AtomicU64; CALLERS],
}

impl Cpu {
    const fn new() -> Cpu {
        Cpu {
            beat: AtomicU64::new(0),
            asked: AtomicBool::new(false),
            recorded: AtomicBool::new(false),
            printed: AtomicBool::new(false),
            rip: AtomicU64::new(0),
            rsp: AtomicU64::new(0),
            rflags: AtomicU64::new(0),
            lock: AtomicU64::new(0),
            callers: [const { AtomicU64::new(0) }; CALLERS],
        }
    }
}

static CPUS: [Cpu; MAX_CPUS] = [const { Cpu::new() }; MAX_CPUS];

unsafe extern "C" {
    static __kernel_start: u8;
    static __text_end: u8;
}

pub fn init() {
    crate::sched::spawn("watchdog", || loop {
        crate::sched::sleep_ms(1000);
        print_new();
    });
}

/// From the timer interrupt of every CPU.
pub fn tick() {
    let me = percpu::this_cpu().id;
    let now = crate::time::monotonic_ns();
    CPUS[me].beat.store(now, Ordering::Relaxed);
    CPUS[me].asked.store(false, Ordering::Relaxed);
    for other in percpu::iter() {
        let cpu = &CPUS[other.id];
        let beat = cpu.beat.load(Ordering::Relaxed);
        if other.id != me && beat != 0 && now.saturating_sub(beat) > LIMIT_NS && !cpu.asked.swap(true, Ordering::Relaxed) {
            crate::apic::send_nmi(other.lapic_id);
        }
    }
}

/// An NMI is either the order to stop (panic, power off) or the question what this CPU is doing.
/// No locks may be taken here.
pub fn on_nmi(frame: &mut crate::idt::TrapFrame) {
    if crate::smp::stopping() {
        crate::arch::halt_forever();
    }
    let me = percpu::this_cpu();
    let cpu = &CPUS[me.id];
    if !cpu.asked.load(Ordering::Relaxed) {
        panic!("unexpected non-maskable interrupt at {:#x}", frame.rip);
    }
    cpu.rip.store(frame.rip, Ordering::Relaxed);
    cpu.rsp.store(frame.rsp, Ordering::Relaxed);
    cpu.rflags.store(frame.rflags, Ordering::Relaxed);
    let held = me.preempt_off.load(Ordering::Relaxed) != 0;
    cpu.lock.store(if held { me.preempt_off_at.load(Ordering::Relaxed) } else { 0 }, Ordering::Relaxed);
    // What looks like a return address on a kernel stack probably is one.
    let (from, to) = (&raw const __kernel_start as u64, &raw const __text_end as u64);
    let mut found = 0;
    if frame.cs & 3 == 0 {
        let start = frame.rsp & !7;
        // Not past the end of the stack, or else of the page: what lies beyond may be unmapped.
        let end = crate::kstack::top_of(start).unwrap_or((start | 0xFFF) + 1);
        for at in (start..end).step_by(8) {
            // SAFETY: `at` is inside the stack this CPU is running on.
            let word = unsafe { (at as *const u64).read_volatile() };
            if word >= from && word < to {
                cpu.callers[found].store(word, Ordering::Relaxed);
                found += 1;
                if found == CALLERS {
                    break;
                }
            }
        }
    }
    for rest in &cpu.callers[found..] {
        rest.store(0, Ordering::Relaxed);
    }
    cpu.recorded.store(true, Ordering::Release);
    cpu.printed.store(false, Ordering::Release);
}

fn describe(id: usize, out: &mut String) {
    let cpu = &CPUS[id];
    let rflags = cpu.rflags.load(Ordering::Relaxed);
    let _ = write!(
        out,
        "cpu {id} stopped ticking: at {:#x}, stack {:#x}, interrupts {}",
        cpu.rip.load(Ordering::Relaxed),
        cpu.rsp.load(Ordering::Relaxed),
        if rflags & 0x200 != 0 { "on" } else { "off" },
    );
    let lock = cpu.lock.load(Ordering::Relaxed);
    if lock != 0 {
        // SAFETY: only `&'static Location`s are stored in `preempt_off_at`.
        let at = unsafe { &*(lock as *const core::panic::Location<'static>) };
        let _ = write!(out, ", holding the lock taken at {}:{}", at.file(), at.line());
    }
    let _ = write!(out, "; called from");
    for caller in &cpu.callers {
        let address = caller.load(Ordering::Relaxed);
        if address != 0 {
            let _ = write!(out, " {address:#x}");
        }
    }
}

fn print_new() {
    for (id, cpu) in CPUS.iter().enumerate() {
        if cpu.recorded.load(Ordering::Acquire) && !cpu.printed.swap(true, Ordering::AcqRel) {
            let mut line = String::new();
            describe(id, &mut line);
            crate::error!("watchdog: {line}");
        }
    }
}

/// Text for `/sys/stuck`.
pub fn report() -> String {
    let mut out = String::new();
    let now = crate::time::monotonic_ns();
    for (id, cpu) in CPUS.iter().enumerate() {
        if cpu.recorded.load(Ordering::Acquire) {
            describe(id, &mut out);
            let beat = cpu.beat.load(Ordering::Relaxed);
            let still = now.saturating_sub(beat) > LIMIT_NS;
            let _ = writeln!(out, " ({})", if still { "still stuck" } else { "has ticked again" });
        }
    }
    if out.is_empty() {
        out.push_str("none\n");
    }
    out
}
