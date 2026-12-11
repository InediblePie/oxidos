//! The kernel's secure random generator (ADR 0022): a `csprng::Csprng` (ChaCha20, fast key
//! erasure) fed from every source the machine has.
//!
//! Sources, in the order of how much they are worth:
//! * `RDSEED` / `RDRAND` (hardware, when CPUID has them; mixed in, never trusted alone),
//! * the saved seed of the previous boot (written to `/dev/random` by `init`),
//! * the time stamp counter at interrupts, key presses, received packets and disk requests
//!   ([`add_event`], lock-free, callable from handlers), folded in at the next request,
//! * boot-time jitter: the cycle counts of memory-bound loops (weak, but present on every CPU),
//! * the RTC and the monotonic clock.
//!
//! `fill` never blocks: the generator is seeded in `init`, before any user program exists.
//! Writing to `/dev/random` mixes the bytes in and cannot hurt (the new key is a hash of the old
//! key and the input), so the device is world-writable, as on Linux.
//!
//! Locking: `GEN` is a `SpinLock`; interrupt handlers only call [`add_event`], which touches
//! atomics.

use crate::sync::SpinLock as Mutex;
use core::sync::atomic::{AtomicU64, Ordering};
use csprng::Csprng;

static GEN: Mutex<Csprng> = Mutex::new(Csprng::new());

/// Lock-free event pool: four words plus a counter (the same mixing as `csprng::Pool`, with
/// atomics so a handler never waits; a lost update only costs a little noise).
static POOL: [AtomicU64; 4] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
static EVENTS: AtomicU64 = AtomicU64::new(0);
/// Event count at the last fold into the generator.
static FOLDED: AtomicU64 = AtomicU64::new(0);

/// Source bits for `/sys/random`.
mod src {
    pub const RDSEED: u32 = 1;
    pub const RDRAND: u32 = 2;
    pub const JITTER: u32 = 4;
    pub const RTC: u32 = 8;
    pub const SEED_FILE: u32 = 16;
    pub const EVENTS: u32 = 32;
}
static SOURCES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static USER_BYTES: AtomicU64 = AtomicU64::new(0);

/// Events needed since the last fold before a request pulls them in (a fold hashes ~100 bytes).
const FOLD_AFTER: u64 = 32;

fn tsc() -> u64 {
    // SAFETY: rdtsc has no side effects.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Record the time of an event (interrupt, packet, key press...). Safe in interrupt handlers.
pub fn add_event(value: u64) {
    let n = EVENTS.fetch_add(1, Ordering::Relaxed);
    let i = (n & 3) as usize;
    let w = POOL[i].load(Ordering::Relaxed) ^ value ^ tsc();
    let w = (w ^ (w >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let w = w ^ (w >> 32);
    POOL[i].store(w.rotate_left(17), Ordering::Relaxed);
    POOL[(i + 1) & 3].fetch_xor(w, Ordering::Relaxed);
    SOURCES.fetch_or(src::EVENTS, Ordering::Relaxed);
}

fn pool_bytes() -> [u8; 40] {
    let mut b = [0u8; 40];
    for (i, w) in POOL.iter().enumerate() {
        b[8 * i..8 * i + 8].copy_from_slice(&w.load(Ordering::Relaxed).to_le_bytes());
    }
    b[32..].copy_from_slice(&EVENTS.load(Ordering::Relaxed).to_le_bytes());
    b
}

/// Hardware random numbers: `rdseed` (preferred: it is the conditioned entropy source) and
/// `rdrand`, 64 bits each, with the retry loop Intel's manual asks for.
fn hw_u64(seed: bool) -> Option<u64> {
    let mut v = 0u64;
    for _ in 0..16 {
        let ok: u8;
        // SAFETY: only reached when CPUID reports the instruction; both only write the register
        // and CF.
        unsafe {
            if seed {
                core::arch::asm!("rdseed {v}", "setc {ok}", v = inout(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
            } else {
                core::arch::asm!("rdrand {v}", "setc {ok}", v = inout(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
            }
        }
        if ok != 0 {
            return Some(v);
        }
        core::hint::spin_loop();
    }
    None
}

struct Features {
    rdrand: bool,
    rdseed: bool,
}

fn features() -> Features {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    // cpuid exists on every x86_64 CPU; leaf 7 is only asked when the CPU has it.
    let (l1, max) = (__cpuid(1), __cpuid(0).eax);
    let rdseed = max >= 7 && __cpuid_count(7, 0).ebx & (1 << 18) != 0;
    Features { rdrand: l1.ecx & (1 << 30) != 0, rdseed }
}

/// Cycle-count jitter: the differences of TSC reads around loads that miss the caches. The
/// low bits depend on cache and bus timing that nobody can reproduce, although how much is hard to
/// say, hence "weak": the boot log reports whether hardware sources made it unnecessary.
fn jitter(samples: usize, out: &mut [u8; 64]) {
    static SCRATCH: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
    let mut acc = 0u64;
    let mut idx = (tsc() as usize) & 4095;
    let mut mixed = [0u64; 8];
    for n in 0..samples {
        let t0 = tsc();
        for _ in 0..16 {
            idx = (idx * 1103515245 + 12345 + (acc as usize & 7)) & 4095;
            acc = acc.wrapping_add(SCRATCH[idx].fetch_add(1, Ordering::Relaxed));
        }
        let d = tsc().wrapping_sub(t0);
        let w = &mut mixed[n & 7];
        *w = (*w).rotate_left(7) ^ d ^ (d << 32);
    }
    for (i, w) in mixed.iter().enumerate() {
        out[8 * i..8 * i + 8].copy_from_slice(&w.to_le_bytes());
    }
}

/// Seed the generator. Runs once, after the clocks are up and before user mode.
pub fn init() {
    let f = features();
    let mut material = [0u8; 256];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        material[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    let mut sources = 0;
    let mut hw_words = 0;
    if f.rdseed {
        for _ in 0..4 {
            if let Some(v) = hw_u64(true) {
                put(&v.to_le_bytes());
                hw_words += 1;
                sources |= src::RDSEED;
            }
        }
    }
    if f.rdrand {
        for _ in 0..4 {
            if let Some(v) = hw_u64(false) {
                put(&v.to_le_bytes());
                hw_words += 1;
                sources |= src::RDRAND;
            }
        }
    }
    // Without a hardware source, take many more jitter samples.
    let samples = if hw_words >= 4 { 256 } else { 8192 };
    let mut j = [0u8; 64];
    jitter(samples, &mut j);
    put(&j);
    sources |= src::JITTER;
    put(&tsc().to_le_bytes());
    put(&crate::time::monotonic_ns().to_le_bytes());
    if let Some(ns) = crate::rtc::unix_ns() {
        put(&ns.to_le_bytes());
        sources |= src::RTC;
    }
    put(&pool_bytes());
    SOURCES.fetch_or(sources, Ordering::Relaxed);
    GEN.lock().reseed(&material[..at]);
    FOLDED.store(EVENTS.load(Ordering::Relaxed), Ordering::Relaxed);
    let names = [(src::RDSEED, "rdseed"), (src::RDRAND, "rdrand"), (src::JITTER, "jitter"), (src::RTC, "rtc")];
    let mut list = alloc::string::String::new();
    for (bit, name) in names {
        if sources & bit != 0 {
            if !list.is_empty() {
                list.push_str(", ");
            }
            list.push_str(name);
        }
    }
    if hw_words >= 4 {
        crate::info!("random: seeded from {list}");
    } else {
        crate::warn!("random: no hardware random source (rdseed/rdrand); seeded from {list} only. The saved seed file will add to it");
    }
}

/// Fill `out` with cryptographically secure random bytes.
pub fn fill(out: &mut [u8]) {
    let mut g = GEN.lock();
    // Pull in the events collected since last time, and a word of fresh hardware randomness.
    let events = EVENTS.load(Ordering::Relaxed);
    let folded = FOLDED.load(Ordering::Relaxed);
    if events.wrapping_sub(folded) >= FOLD_AFTER {
        let mut m = [0u8; 56];
        m[..40].copy_from_slice(&pool_bytes());
        m[40..48].copy_from_slice(&tsc().to_le_bytes());
        m[48..56].copy_from_slice(&hw_u64(false).unwrap_or(0).to_le_bytes());
        g.reseed(&m);
        FOLDED.store(events, Ordering::Relaxed);
    }
    g.fill(out);
}

pub fn u64() -> u64 {
    let mut b = [0u8; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}

/// Mix caller-supplied bytes into the generator (`write` to `/dev/random`, e.g. the saved seed).
pub fn mix_in(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    // Hash in chunks so one huge write does not hold the lock long.
    for chunk in bytes.chunks(4096) {
        GEN.lock().reseed(chunk);
    }
    USER_BYTES.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    SOURCES.fetch_or(src::SEED_FILE, Ordering::Relaxed);
}

pub fn report() -> alloc::string::String {
    let g = GEN.lock();
    let s = SOURCES.load(Ordering::Relaxed);
    let yes = |bit| if s & bit != 0 { "yes" } else { "no" };
    alloc::format!(
        "seeded {}\nrdseed {}\nrdrand {}\njitter {}\nrtc {}\nsaved_seed_or_writes {}\nevents {}\nevents_collected {}\nreseeds {}\nmaterial_bytes {}\nbytes_served {}\nwritten_bytes {}\n",
        if g.seeded() { "yes" } else { "no" },
        yes(src::RDSEED),
        yes(src::RDRAND),
        yes(src::JITTER),
        yes(src::RTC),
        yes(src::SEED_FILE),
        yes(src::EVENTS),
        EVENTS.load(Ordering::Relaxed),
        g.reseeds(),
        g.material(),
        g.served(),
        USER_BYTES.load(Ordering::Relaxed),
    )
}

/// Self-test support: how many bytes of material went in (to see that writes are counted).
#[allow(dead_code)]
pub fn seeded() -> bool {
    GEN.lock().seeded()
}
