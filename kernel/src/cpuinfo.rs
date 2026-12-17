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
use crate::percpu::MAX_CPUS;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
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
    SENSORS.call_once(|| probe_sensors(info));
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
    let _ = writeln!(s, "{}", crate::cpustate::frequency_report());
    // Whether a halted core also drops to its lowest voltage ("C1E"). Only asked on the models
    // whose registers are known.
    if SENSORS.get().is_some_and(|s| s.rapl) {
        let _ = writeln!(s, "c1e {}", if rdmsr(MSR_POWER_CTL) >> 1 & 1 != 0 { "on" } else { "off" });
    }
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

// ---- Live readings for `/sys/cpustat` (load, clock, temperature, power) ----------------------

const MSR_THERM_STATUS: u32 = 0x19C;
const MSR_POWER_CTL: u32 = 0x1FC;
const MSR_TEMPERATURE_TARGET: u32 = 0x1A2;
const MSR_PACKAGE_THERM_STATUS: u32 = 0x1B1;
const MSR_RAPL_POWER_UNIT: u32 = 0x606;
/// Energy counters: package, cores, graphics (client parts) and memory.
const RAPL_DOMAINS: [u32; 4] = [0x611, 0x639, 0x641, 0x619];
/// Intel client models (family 6) known to have all the RAPL registers above: Skylake to Comet
/// and Ice/Tiger Lake. The registers have no CPUID bit, and reading a missing one faults.
const RAPL_MODELS: [u32; 8] = [0x4E, 0x5E, 0x8E, 0x9E, 0xA5, 0xA6, 0x7E, 0x8C];

/// What the sensors of this CPU are; found once.
struct Sensors {
    core_temp: bool,
    package_temp: bool,
    /// Degrees Celsius at which the processor throttles; temperatures are read below this.
    tjmax: u32,
    rapl: bool,
    threads_per_core: u32,
    base_mhz: u32,
    max_mhz: u32,
    /// L1 data, L1 instruction, L2, L3, in KiB.
    caches: [u32; 4],
    features: String,
}

static SENSORS: Once<Sensors> = Once::new();

const NONE: AtomicU32 = AtomicU32::new(0);
const ZERO: AtomicU64 = AtomicU64::new(0);
/// Effective clock of each CPU over its last half second, in MHz (0 = unknown).
static MHZ: [AtomicU32; MAX_CPUS] = [NONE; MAX_CPUS];
/// Core temperature of each CPU in degrees Celsius, plus one (0 = unknown).
static TEMP: [AtomicU32; MAX_CPUS] = [NONE; MAX_CPUS];
static LAST_APERF: [AtomicU64; MAX_CPUS] = [ZERO; MAX_CPUS];
static LAST_MPERF: [AtomicU64; MAX_CPUS] = [ZERO; MAX_CPUS];
static LAST_TSC: [AtomicU64; MAX_CPUS] = [ZERO; MAX_CPUS];
/// Share of its last half second each CPU was not halted, in percent, plus one (0 = unknown).
static AWAKE: [AtomicU32; MAX_CPUS] = [NONE; MAX_CPUS];
static COUNTDOWN: [AtomicU32; MAX_CPUS] = [NONE; MAX_CPUS];

fn probe_sensors(i: &Info) -> Sensors {
    let (l0, l1) = (__cpuid(0), __cpuid(1));
    let intel = i.vendor == "GenuineIntel";
    // A virtual machine may advertise a model whose registers it does not have.
    let real = l1.ecx >> 31 & 1 == 0;
    let l6 = if l0.eax >= 6 { __cpuid_count(6, 0).eax } else { 0 };
    let core_temp = intel && real && i.family == 6 && l6 & 1 != 0;
    let package_temp = core_temp && l6 & (1 << 6) != 0;
    let tjmax = if core_temp { (rdmsr(MSR_TEMPERATURE_TARGET) >> 16 & 0xFF) as u32 } else { 0 };
    let threads_per_core = if l0.eax >= 0xB { (__cpuid_count(0xB, 0).ebx & 0xFFFF).max(1) } else { 1 };
    let (base_mhz, max_mhz) = if l0.eax >= 0x16 {
        let l = __cpuid(0x16);
        (l.eax & 0xFFFF, l.ebx & 0xFFFF)
    } else {
        (0, 0)
    };
    // Intel describes its caches in leaf 4; AMD in the same form in 0x8000001D, when its
    // topology extensions are there.
    let extended = __cpuid(0x8000_0000).eax;
    let cache_leaf = if intel && l0.eax >= 4 {
        Some(4)
    } else if extended >= 0x8000_001D && __cpuid(0x8000_0001).ecx >> 22 & 1 != 0 {
        Some(0x8000_001D)
    } else {
        None
    };
    let mut caches = [0; 4];
    if let Some(leaf) = cache_leaf {
        for sub in 0..8 {
            let c = __cpuid_count(leaf, sub);
            let (kind, level) = (c.eax & 0x1F, c.eax >> 5 & 7);
            if kind == 0 {
                break;
            }
            let ways = (c.ebx >> 22) + 1;
            let partitions = (c.ebx >> 12 & 0x3FF) + 1;
            let line = (c.ebx & 0xFFF) + 1;
            let kib = ways * partitions * line * (c.ecx + 1) / 1024;
            let slot = match (level, kind) {
                (1, 1) => 0,
                (1, _) => 1,
                (2, _) => 2,
                (3, _) => 3,
                _ => continue,
            };
            caches[slot] = kib;
        }
    }
    let l7 = if l0.eax >= 7 { __cpuid_count(7, 0).ebx } else { 0 };
    let mut features = String::new();
    for (name, present) in [
        ("sse4.2", l1.ecx >> 20 & 1 != 0),
        ("aes", l1.ecx >> 25 & 1 != 0),
        ("avx", l1.ecx >> 28 & 1 != 0),
        ("avx2", l7 >> 5 & 1 != 0),
        ("sha", l7 >> 29 & 1 != 0),
        ("vmx", l1.ecx >> 5 & 1 != 0),
        ("hypervisor", !real),
    ] {
        if present {
            if !features.is_empty() {
                features.push(' ');
            }
            features.push_str(name);
        }
    }
    Sensors {
        core_temp,
        package_temp,
        tjmax,
        rapl: intel && real && i.family == 6 && RAPL_MODELS.contains(&i.model),
        threads_per_core,
        base_mhz,
        max_mhz,
        caches,
        features,
    }
}

/// Celsius from a thermal status register, if its reading is valid.
fn celsius(status: u64, tjmax: u32) -> Option<u32> {
    (status >> 31 & 1 != 0).then(|| tjmax.saturating_sub((status >> 16 & 0x7F) as u32))
}

/// Timer interrupt on every CPU: read this CPU's clock and temperature twice a second.
pub fn tick() {
    let (Some(info), Some(s)) = (INFO.get(), SENSORS.get()) else { return };
    let cpu = crate::percpu::this_cpu().id;
    let Some(countdown) = COUNTDOWN.get(cpu) else { return };
    if countdown.load(Ordering::Relaxed) > 0 {
        countdown.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    countdown.store(crate::time::TICK_HZ as u32 / 2, Ordering::Relaxed);
    if info.has_aperf {
        let (a, m) = (rdmsr(MSR_APERF), rdmsr(MSR_MPERF));
        let da = a.wrapping_sub(LAST_APERF[cpu].swap(a, Ordering::Relaxed));
        let dm = m.wrapping_sub(LAST_MPERF[cpu].swap(m, Ordering::Relaxed));
        // MPERF counts at the TSC's rate, and only while the CPU is not halted.
        // SAFETY: every x86_64 CPU has a time stamp counter.
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        let elapsed = now.wrapping_sub(LAST_TSC[cpu].swap(now, Ordering::Relaxed));
        if elapsed > 0 {
            AWAKE[cpu].store((dm as u128 * 100 / elapsed as u128).min(100) as u32 + 1, Ordering::Relaxed);
        }
        if dm > 0 {
            let tsc_mhz = TSC_KHZ.load(Ordering::Relaxed) / 1000;
            MHZ[cpu].store((tsc_mhz as u128 * da as u128 / dm as u128) as u32, Ordering::Relaxed);
        }
    }
    if s.core_temp {
        if let Some(t) = celsius(rdmsr(MSR_THERM_STATUS), s.tjmax) {
            TEMP[cpu].store(t + 1, Ordering::Relaxed);
        }
    }
}

/// Text for `/sys/cpustat`: one `key value` a line, then one line for each CPU. Times and
/// energies only grow; a reader takes differences.
pub fn stat_report() -> String {
    let (Some(i), Some(s)) = (INFO.get(), SENSORS.get()) else { return String::new() };
    let mut out = String::new();
    // Not at probe time: the other processors were not up yet.
    let cpus = crate::percpu::online_count();
    let cores = (cpus / s.threads_per_core as usize).max(1);
    let _ = writeln!(out, "brand {}\ncpus {cpus}\ncores {cores}\nthreads_per_core {}", i.brand, s.threads_per_core);
    let _ = writeln!(out, "base_mhz {}\nmax_mhz {}\ntsc_mhz {}", s.base_mhz, s.max_mhz, TSC_KHZ.load(Ordering::Relaxed) / 1000);
    let _ = writeln!(out, "l1d_kib {}\nl1i_kib {}\nl2_kib {}\nl3_kib {}", s.caches[0], s.caches[1], s.caches[2], s.caches[3]);
    let _ = writeln!(out, "features {}", s.features);
    if s.package_temp {
        let status = rdmsr(MSR_PACKAGE_THERM_STATUS);
        if let Some(t) = celsius(status | 1 << 31, s.tjmax) {
            let _ = writeln!(out, "package_temp_c {t}\ntjmax_c {}\nthrottling {}", s.tjmax, status & 1);
        }
    }
    if s.rapl {
        // Units of 2^-n joules; the counters are 32 bits.
        let shift = rdmsr(MSR_RAPL_POWER_UNIT) >> 8 & 0x1F;
        for (name, msr) in ["package", "cores", "graphics", "memory"].iter().zip(RAPL_DOMAINS) {
            let uj = (rdmsr(msr) & 0xFFFF_FFFF) * 1_000_000 >> shift;
            let _ = writeln!(out, "energy_{name}_uj {uj}");
        }
    }
    for c in crate::percpu::iter() {
        if !c.online.load(Ordering::Acquire) {
            continue;
        }
        let (busy, idle) = c.sched.times();
        let _ = write!(out, "cpu {} busy_ns {busy} idle_ns {idle}", c.id);
        let mhz = MHZ.get(c.id).map_or(0, |m| m.load(Ordering::Relaxed));
        if mhz > 0 {
            let _ = write!(out, " mhz {mhz}");
        }
        if let Some(a) = AWAKE.get(c.id).map(|a| a.load(Ordering::Relaxed)).filter(|&a| a > 0) {
            let _ = write!(out, " awake_pct {}", a - 1);
        }
        if let Some(t) = TEMP.get(c.id).map(|t| t.load(Ordering::Relaxed)).filter(|&t| t > 0) {
            let _ = write!(out, " temp_c {}", t - 1);
        }
        out.push('\n');
    }
    out
}
