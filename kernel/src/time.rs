//! Clocks. The LAPIC timer ticks at 100 Hz (scheduling, sleepers); a calibrated TSC gives the
//! nanosecond-resolution monotonic clock when the CPU's TSC is invariant.
//!
//! Calibration measures the LAPIC timer and the TSC over one 10 ms window timed by, in order:
//! the TSC itself, if CPUID states its frequency (`acpitab::cpuid_tsc_hz`; exact); the PIT
//! (channel 2); the ACPI HPET. If none of them works the LAPIC timer assumes a 100 MHz bus clock
//! and the monotonic clock falls back to tick resolution. The PIT is not preferred: on a Latitude
//! 7490 its window read 0.27 % long, which made the clock lose ten seconds an hour. Kernel flags:
//! `nocpuidclock` and `nopit` skip those sources.

use crate::apic::*;
use crate::arch::{inb, outb};
use core::arch::x86_64::{__cpuid, _rdtsc};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const TICK_HZ: u64 = 100;
pub const TIMER_VECTOR: u8 = 0x20;
const WINDOW_MS: u64 = 10;

static TICKS: AtomicU64 = AtomicU64::new(0);
/// LAPIC timer initial count for one tick, measured once on the BSP and reused by the APs.
static COUNT_PER_TICK: AtomicU64 = AtomicU64::new(0);
/// TSC frequency in Hz (0 = unknown) and the nanosecond multiplier `(1e9 << 32) / hz`.
static TSC_HZ: AtomicU64 = AtomicU64::new(0);
static TSC_MULT: AtomicU64 = AtomicU64::new(0);
static TSC_BASE: AtomicU64 = AtomicU64::new(0);
/// The TSC is invariant and calibrated: `monotonic_ns` uses it.
static TSC_CLOCK: AtomicBool = AtomicBool::new(false);
/// Last value handed out, so readings from CPUs whose TSCs are slightly skewed never go back.
static LAST_NS: AtomicU64 = AtomicU64::new(0);
static SOURCE_NAME: spin::Once<&'static str> = spin::Once::new();

/// How the calibration window was timed (for the boot log).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Pit,
    Hpet,
    Cpuid15,
    None,
}

fn tsc() -> u64 {
    // SAFETY: RDTSC is available on every x86_64 CPU and CR4.TSD is never set.
    unsafe { _rdtsc() }
}

/// Time `wait` (which blocks for about `WINDOW_MS`) `SAMPLES` times and return the TSC and
/// LAPIC-timer deltas of the shortest run. A delay inside a window (an SMI, a host preempting a
/// virtual CPU) can only make the counts larger, so the smallest sample is the closest to the truth;
/// a single window was off by 1-2 % under QEMU on a busy host.
fn measure(wait: impl Fn() -> bool) -> Option<(u64, u64)> {
    const SAMPLES: usize = 5;
    let mut best: Option<(u64, u64)> = None;
    for _ in 0..SAMPLES {
        let m = measure_once(&wait)?;
        if best.is_none_or(|b| m.1 < b.1) {
            best = Some(m);
        }
    }
    best
}

fn measure_once(wait: &impl Fn() -> bool) -> Option<(u64, u64)> {
    lapic_write(LAPIC_TIMER_DIVIDE, 0x3); // divide by 16
    lapic_write(LAPIC_LVT_TIMER, 1 << 16); // masked, one-shot
    lapic_write(LAPIC_TIMER_INIT, u32::MAX);
    let t0 = tsc();
    let ok = wait();
    let t1 = tsc();
    let elapsed = u32::MAX - lapic_read(LAPIC_TIMER_CURRENT);
    lapic_write(LAPIC_TIMER_INIT, 0);
    ok.then_some((t1 - t0, elapsed as u64))
}

/// 10 ms on PIT channel 2. Gives up (false) if the gate bit never rises.
fn wait_pit() -> bool {
    const PIT_HZ: u64 = 1_193_182;
    let count = (PIT_HZ * WINDOW_MS / 1000) as u16;
    // SAFETY: PIT channel 2 (port 0x42/0x43) gated through port 0x61, speaker off.
    unsafe {
        outb(0x61, (inb(0x61) & !0x02) | 0x01);
        outb(0x43, 0xB0); // channel 2, lobyte/hibyte, mode 0, binary
        outb(0x42, count as u8);
        outb(0x42, (count >> 8) as u8);
        for _ in 0..100_000_000u32 {
            if inb(0x61) & 0x20 != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

/// 10 ms on the HPET main counter, if the firmware has one.
fn wait_hpet() -> bool {
    let Some(base) = crate::acpi::hpet_base() else { return false };
    crate::vmm::ensure_mapped(base, 4096, crate::vmm::MMIO);
    let regs = crate::mem::phys_to_virt(base);
    let rd = |off: u64| -> u64 {
        // SAFETY: HPET registers are 64-bit MMIO within the page just mapped.
        unsafe { ((regs + off) as *const u64).read_volatile() }
    };
    let period_fs = rd(0) >> 32;
    if period_fs == 0 || period_fs > 100_000_000 {
        return false;
    }
    // SAFETY: enabling the main counter (bit 0 of the configuration register).
    unsafe { ((regs + 0x10) as *mut u64).write_volatile(rd(0x10) | 1) };
    let target = WINDOW_MS * 1_000_000_000_000 / period_fs; // ms -> fs / period
    let start = rd(0xF0);
    let mut spins = 0u64;
    while rd(0xF0).wrapping_sub(start) < target {
        spins += 1;
        if spins > 200_000_000 {
            return false; // counter is not running
        }
        core::hint::spin_loop();
    }
    true
}

/// TSC frequency from CPUID leaves 1 and 0x15, if the CPU states it.
fn cpuid_tsc_hz() -> Option<u64> {
    // Leaf 0 is always valid; leaf 0x15 is gated on the maximum leaf.
    if __cpuid(0).eax < 0x15 {
        return None;
    }
    let (one, l) = (__cpuid(1), __cpuid(0x15));
    acpitab::cpuid_tsc_hz(one.eax, one.ecx & 1 << 31 != 0, l.eax, l.ebx, l.ecx)
}

fn invariant_tsc() -> bool {
    // Leaf 0x8000_0007 is gated on the maximum extended leaf.
    __cpuid(0x8000_0000).eax >= 0x8000_0007 && __cpuid(0x8000_0007).edx & (1 << 8) != 0
}

/// Calibrate the LAPIC timer and the TSC, then start a periodic timer at `TICK_HZ`.
pub fn init() {
    let stated = cpuid_tsc_hz().filter(|_| !crate::boot::has_flag("nocpuidclock"));
    let mut source = Source::Cpuid15;
    let mut m = stated.and_then(|hz| {
        let cycles = hz * WINDOW_MS / 1000;
        measure(|| {
            let start = tsc();
            while tsc() - start < cycles {
                core::hint::spin_loop();
            }
            true
        })
    });
    // `nopit` (kernel flag) skips the PIT, to exercise the fallbacks.
    if m.is_none() && !crate::boot::has_flag("nopit") {
        source = Source::Pit;
        m = measure(wait_pit);
    }
    if m.is_none() {
        source = Source::Hpet;
        m = measure(wait_hpet);
    }
    let (tsc_delta, lapic_counts) = match m {
        Some(v) => v,
        None => {
            source = Source::None;
            crate::warn!("time: no calibration source (CPUID 0x15, PIT, HPET); assuming a 100 MHz LAPIC bus");
            (0, 100_000_000 / 16 * WINDOW_MS / 1000)
        }
    };

    SOURCE_NAME.call_once(|| match source {
        Source::Pit => "pit",
        Source::Hpet => "hpet",
        Source::Cpuid15 => "cpuid-15h",
        Source::None => "none",
    });
    let per_tick = lapic_counts * (1000 / WINDOW_MS) / TICK_HZ;
    let mut tsc_hz = if source == Source::None { 0 } else { tsc_delta * (1000 / WINDOW_MS) };
    if source == Source::Cpuid15 {
        tsc_hz = stated.unwrap_or(tsc_hz);
    }
    crate::info!(
        "lapic timer: bus ~{} MHz, {} counts per tick (calibrated with {:?})",
        lapic_counts * (1000 / WINDOW_MS) * 16 / 1_000_000,
        per_tick,
        source
    );
    COUNT_PER_TICK.store(per_tick, Ordering::Relaxed);

    // `forcetsc` (kernel flag): trust the TSC although the CPU does not claim it is invariant
    // (virtual machines; used by the self-tests).
    let invariant = invariant_tsc() || crate::boot::has_flag("forcetsc");
    if tsc_hz > 100_000_000 && invariant {
        TSC_HZ.store(tsc_hz, Ordering::Relaxed);
        TSC_MULT.store(((1_000_000_000u128 << 32) / tsc_hz as u128) as u64, Ordering::Relaxed);
        TSC_BASE.store(tsc(), Ordering::Relaxed);
        TSC_CLOCK.store(true, Ordering::Release);
        crate::info!("time: invariant TSC at {} MHz drives the monotonic clock", tsc_hz / 1_000_000);
    } else {
        crate::info!("time: monotonic clock has tick resolution (tsc {} Hz, invariant: {})", tsc_hz, invariant);
    }

    crate::idt::register(TIMER_VECTOR, |_| {
        // The TSC at each tick of each CPU is a source of timing noise (ADR 0022).
        crate::entropy::add_event(0);
        // Only the BSP keeps the global clock and wakes sleepers; every CPU preempts on its own tick.
        // Before the scheduler exists (early boot) there is no per-CPU data yet; only the BSP runs then.
        if !crate::sched::is_ready() {
            TICKS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if crate::percpu::this_cpu().id == 0 {
            let now = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
            crate::sched::on_tick(now);
        }
        crate::cpuinfo::tick();
        crate::watchdog::tick();
        crate::sched::tick_local();
    });
    start_local_timer();
}

fn start_local_timer() {
    lapic_write(LAPIC_TIMER_DIVIDE, 0x3);
    lapic_write(LAPIC_LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17)); // periodic
    lapic_write(LAPIC_TIMER_INIT, COUNT_PER_TICK.load(Ordering::Relaxed) as u32);
}

/// Start the periodic timer on an application processor.
pub fn init_ap() {
    start_local_timer();
}

#[allow(dead_code)]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Nanoseconds since the clock was calibrated (boot): TSC resolution if the TSC is invariant,
/// otherwise 10 ms ticks. Never goes backwards, even across CPUs.
pub fn monotonic_ns() -> u64 {
    if !TSC_CLOCK.load(Ordering::Acquire) {
        return ticks() * (1_000_000_000 / TICK_HZ);
    }
    let delta = tsc().saturating_sub(TSC_BASE.load(Ordering::Relaxed));
    let ns = ((delta as u128 * TSC_MULT.load(Ordering::Relaxed) as u128) >> 32) as u64;
    LAST_NS.fetch_max(ns, Ordering::Relaxed).max(ns)
}

/// True if `monotonic_ns` has better than tick resolution.
#[allow(dead_code)]
pub fn has_precise_clock() -> bool {
    TSC_CLOCK.load(Ordering::Relaxed)
}

pub fn uptime_ms() -> u64 {
    monotonic_ns() / 1_000_000
}

/// Halt until at least `ms` milliseconds have passed (interrupts must be on).
#[allow(dead_code)]
pub fn sleep_ms(ms: u64) {
    let target = uptime_ms() + ms;
    while uptime_ms() < target {
        x86_64::instructions::hlt();
    }
}

/// Text for `/sys/clock`: how time is kept on this machine.
pub fn describe() -> alloc::string::String {
    alloc::format!(
        "calibration {}\nlapic_counts_per_tick {}\ntsc_hz {}\nmonotonic {}\nprecise {}\n",
        SOURCE_NAME.get().copied().unwrap_or("uncalibrated"),
        COUNT_PER_TICK.load(Ordering::Relaxed),
        TSC_HZ.load(Ordering::Relaxed),
        if TSC_CLOCK.load(Ordering::Relaxed) { "tsc" } else { "ticks" },
        if TSC_CLOCK.load(Ordering::Relaxed) { "yes" } else { "no" },
    )
}
