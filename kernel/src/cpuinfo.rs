//! CPU identification and a read-only look at clock speed (no frequency *control* yet).
//!
//! Reported through `/sys/cpu` and one boot log line. Every MSR read is gated by the CPUID bit
//! that says it exists, so this is safe on QEMU and on CPUs with different registers.
//!
//! * TSC rate: counted against the 100 Hz tick for ~100 ms.
//! * Effective clock under load: APERF/MPERF over that same busy window (MPERF counts at the
//!   nominal/P0 rate, APERF at the real rate, so MHz = tsc_mhz * APERF / MPERF).
//! * AMD family 15h (Bulldozer..Excavator, e.g. the E2-9000e): the hardware P-state table and the
//!   current P-state (MSRs C001_0061/63/64+) and whether core boost is disabled (HWCR bit 25).

use alloc::{format, string::String};
use core::arch::x86_64::{__cpuid, __cpuid_count, _rdtsc};
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Once;
use x86_64::registers::model_specific::Msr;

const MSR_MPERF: u32 = 0xE7;
const MSR_APERF: u32 = 0xE8;
const MSR_HWCR: u32 = 0xC001_0015;
const MSR_PSTATE_CUR_LIM: u32 = 0xC001_0061;
const MSR_PSTATE_STAT: u32 = 0xC001_0063;
const MSR_PSTATE_DEF: u32 = 0xC001_0064;

struct Info {
    vendor: String,
    brand: String,
    family: u32,
    model: u32,
    stepping: u32,
    has_aperf: bool,
    amd_pstates: bool,
    /// AMD core performance boost advertised in CPUID.
    boost_cpuid: bool,
}

static INFO: Once<Info> = Once::new();
static TSC_KHZ: AtomicU64 = AtomicU64::new(0);
/// APERF/MPERF over the boot busy loop, in 1/1000 (1000 = running at the nominal rate); 0 = unknown.
static LOAD_RATIO_PM: AtomicU64 = AtomicU64::new(0);

fn rdmsr(msr: u32) -> u64 {
    // SAFETY: callers only pass MSRs whose existence was established through CPUID.
    unsafe { Msr::new(msr).read() }
}

fn identify() -> Info {
    // CPUID exists on every x86_64 CPU.
    let (l0, l1, l6, e0) = (__cpuid(0), __cpuid(1), __cpuid_count(6, 0), __cpuid(0x8000_0000));
    let mut vendor = String::new();
    for r in [l0.ebx, l0.edx, l0.ecx] {
        vendor.extend(r.to_le_bytes().iter().map(|&b| b as char));
    }
    let base_family = (l1.eax >> 8) & 0xF;
    let base_model = (l1.eax >> 4) & 0xF;
    let family = if base_family == 0xF { base_family + ((l1.eax >> 20) & 0xFF) } else { base_family };
    let model = if base_family == 0xF || base_family == 6 { base_model | ((l1.eax >> 12) & 0xF0) } else { base_model };
    let mut brand = String::new();
    let (mut apm_edx, mut max_ext) = (0, 0);
    if e0.eax >= 0x8000_0004 {
        for leaf in 0x8000_0002..=0x8000_0004u32 {
            // Leaf range checked against the maximum extended leaf.
            let r = __cpuid(leaf);
            for v in [r.eax, r.ebx, r.ecx, r.edx] {
                brand.extend(v.to_le_bytes().iter().map(|&b| b as char));
            }
        }
        max_ext = e0.eax;
    }
    if max_ext >= 0x8000_0007 {
        // Leaf checked.
        apm_edx = __cpuid(0x8000_0007).edx;
    }
    let amd = vendor == "AuthenticAMD";
    Info {
        brand: brand.trim_matches(|c: char| c == '\0' || c == ' ').into(),
        vendor,
        family,
        model,
        stepping: l1.eax & 0xF,
        has_aperf: l0.eax >= 6 && l6.ecx & 1 != 0,
        amd_pstates: amd && apm_edx & (1 << 7) != 0,
        boost_cpuid: amd && apm_edx & (1 << 9) != 0,
    }
}

/// Core clock in MHz of AMD family 15h hardware P-state `i`, or `None` if the state is disabled.
fn fam15_pstate_mhz(i: u32) -> Option<u32> {
    let v = rdmsr(MSR_PSTATE_DEF + i);
    (v >> 63 & 1 == 1).then(|| {
        let (fid, did) = ((v & 0x3F) as u32, ((v >> 6) & 0x7) as u32);
        (100 * (fid + 0x10)) >> did
    })
}

/// Identify the CPU and measure its clock. Needs interrupts and the timer running; call once on the BSP.
pub fn init() {
    let info = INFO.call_once(identify);
    let t0 = crate::time::ticks();
    let (mut a0, mut m0) = (0, 0);
    if info.has_aperf {
        a0 = rdmsr(MSR_APERF);
        m0 = rdmsr(MSR_MPERF);
    }
    // SAFETY: rdtsc has no side effects.
    let tsc0 = unsafe { _rdtsc() };
    while crate::time::ticks() < t0 + 10 {
        core::hint::spin_loop(); // busy on purpose: we want to see the clock under load
    }
    // SAFETY: as above.
    let tsc1 = unsafe { _rdtsc() };
    let ticks = crate::time::ticks() - t0;
    TSC_KHZ.store((tsc1 - tsc0) / ticks * crate::time::TICK_HZ / 1000, Ordering::Relaxed);
    if info.has_aperf {
        let (da, dm) = (rdmsr(MSR_APERF).wrapping_sub(a0), rdmsr(MSR_MPERF).wrapping_sub(m0));
        if dm > 0 {
            LOAD_RATIO_PM.store(da * 1000 / dm, Ordering::Relaxed);
        }
    }
    info!("cpu: {} (family {:#x} model {:#x}), {}", info.brand, info.family, info.model, summary());
}

fn summary() -> String {
    let tsc_mhz = TSC_KHZ.load(Ordering::Relaxed) / 1000;
    match LOAD_RATIO_PM.load(Ordering::Relaxed) {
        0 => format!("TSC {tsc_mhz} MHz (no APERF/MPERF: effective clock unknown)"),
        r => format!("TSC {tsc_mhz} MHz, running at {} MHz under load ({}% of nominal)", tsc_mhz * r / 1000, r / 10),
    }
}

/// Text for `/sys/cpu`.
pub fn report() -> String {
    let Some(i) = INFO.get() else { return String::from("cpu: not identified yet\n") };
    let mut s = String::new();
    let _ = writeln!(s, "vendor {}\nbrand {}\nfamily {} model {} stepping {}", i.vendor, i.brand, i.family, i.model, i.stepping);
    let _ = writeln!(s, "cpus_online {}", crate::percpu::online_count());
    let _ = writeln!(s, "boot_measurement {}", summary());
    if i.amd_pstates && i.family == 0x15 {
        let cur = rdmsr(MSR_PSTATE_STAT) & 0x7;
        let lim = rdmsr(MSR_PSTATE_CUR_LIM);
        let _ = writeln!(s, "boost_advertised {}\nboost_disabled_in_hwcr {}", i.boost_cpuid, rdmsr(MSR_HWCR) >> 25 & 1 == 1);
        let _ = writeln!(s, "pstate_limit_cur {} pstate_limit_max {}", lim & 7, lim >> 4 & 7);
        let _ = writeln!(s, "pstate_current(cpu {}) {cur}", crate::percpu::this_cpu().id);
        for p in 0..8 {
            if let Some(mhz) = fam15_pstate_mhz(p) {
                let _ = writeln!(s, "pstate{p} {mhz} MHz{}", if p as u64 == cur { " <- current" } else { "" });
            }
        }
    } else if i.amd_pstates {
        let _ = writeln!(s, "amd hardware p-states present; decoding only implemented for family 15h");
    }
    s
}
