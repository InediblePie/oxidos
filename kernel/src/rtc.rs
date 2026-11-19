//! CMOS real-time clock -> wall clock. Read once at boot; afterwards wall time is the boot
//! reading plus the monotonic uptime (the RTC is assumed to be UTC).

use crate::arch::{inb, outb};
use acpitab::RtcRaw;
use core::sync::atomic::{AtomicI64, Ordering};

/// Unix nanoseconds at monotonic time 0, or `i64::MIN` when no valid RTC was found.
static BOOT_UNIX_NS: AtomicI64 = AtomicI64::new(i64::MIN);

fn cmos(reg: u8) -> u8 {
    // SAFETY: standard CMOS index/data ports; reading registers has no side effects.
    unsafe {
        outb(0x70, reg & 0x7F); // bit 7 = NMI disable; keep NMIs enabled
        inb(0x71)
    }
}

fn update_in_progress() -> bool {
    cmos(0x0A) & 0x80 != 0
}

fn read_raw(century_reg: u8) -> RtcRaw {
    RtcRaw {
        sec: cmos(0x00),
        min: cmos(0x02),
        hour: cmos(0x04),
        day: cmos(0x07),
        month: cmos(0x08),
        year: cmos(0x09),
        century: if century_reg != 0 { cmos(century_reg) } else { 0 },
        reg_b: cmos(0x0B),
    }
}

/// Read the RTC right now (twice, until two reads agree, to avoid catching an update).
/// Returns the raw registers and Unix seconds if they hold a valid date.
pub fn read_now() -> (RtcRaw, Option<i64>) {
    let century_reg = crate::acpi::power().map_or(0, |p| p.fadt.century);
    let mut prev = None;
    let mut raw = read_raw(century_reg);
    for _ in 0..8 {
        while update_in_progress() {
            core::hint::spin_loop();
        }
        raw = read_raw(century_reg);
        if prev == Some(raw) {
            break;
        }
        prev = Some(raw);
    }
    (raw, raw.to_unix())
}

/// Read the RTC and anchor the wall clock. Must run after the timer is up.
pub fn init() {
    let (raw, unix) = read_now();
    match unix {
        Some(secs) => {
            BOOT_UNIX_NS.store(secs * 1_000_000_000 - crate::time::monotonic_ns() as i64, Ordering::Relaxed);
            let (y, mo, d) = acpitab::civil_from_days(secs.div_euclid(86400));
            let t = secs.rem_euclid(86400);
            crate::info!("rtc: {y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02} UTC", t / 3600, t / 60 % 60, t % 60);
        }
        None => crate::warn!("rtc: invalid date/time ({raw:?}); wall clock unset"),
    }
}

/// Nanoseconds since the Unix epoch, or `None` if there is no valid RTC.
pub fn unix_ns() -> Option<u64> {
    let base = BOOT_UNIX_NS.load(Ordering::Relaxed);
    if base == i64::MIN {
        return None;
    }
    u64::try_from(base + crate::time::monotonic_ns() as i64).ok()
}

/// Milliseconds since the Unix epoch, or `None` if there is no valid RTC.
pub fn unix_ms() -> Option<u64> {
    unix_ns().map(|n| n / 1_000_000)
}
