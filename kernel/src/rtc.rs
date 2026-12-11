//! CMOS real-time clock -> wall clock. Read once at boot; afterwards wall time is the boot
//! reading plus the monotonic uptime (the RTC is assumed to be UTC).

use crate::arch::{inb, outb};
use acpitab::RtcRaw;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU8, Ordering};

/// Unix nanoseconds at monotonic time 0, or `i64::MIN` when no valid RTC was found.
static BOOT_UNIX_NS: AtomicI64 = AtomicI64::new(i64::MIN);

/// Where the wall clock came from, for `/sys/clock`: 0 none, 1 the RTC at boot, 2 set by a program
/// (`/dev/clock`, i.e. `sntp -s`), 3 set and written back to the RTC.
static SOURCE: AtomicU8 = AtomicU8::new(0);
/// How many times a program has set the clock.
static SETS: AtomicU32 = AtomicU32::new(0);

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
            SOURCE.store(1, Ordering::Relaxed);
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

/// Set the wall clock to `unix_ns` (a program asked: `sntp`), and with `write_hw` write it to the
/// CMOS clock as UTC too (only on request: a machine shared with an OS that keeps local time in
/// the RTC would be thrown off). The monotonic clock is not touched.
pub fn set_unix_ns(unix_ns: u64, write_hw: bool) -> Result<(), &'static str> {
    let ns = i64::try_from(unix_ns).map_err(|_| "time out of range")?;
    // Refuse dates the RTC (and every file time stamp) could not hold; 1970 is "unset".
    if ns < 1_000_000_000 * 86400 * 365 {
        return Err("time before 1971");
    }
    BOOT_UNIX_NS.store(ns - crate::time::monotonic_ns() as i64, Ordering::Relaxed);
    SETS.fetch_add(1, Ordering::Relaxed);
    SOURCE.store(2, Ordering::Relaxed);
    if write_hw {
        write_cmos(ns / 1_000_000_000)?;
        SOURCE.store(3, Ordering::Relaxed);
    }
    Ok(())
}

fn write_cmos(secs: i64) -> Result<(), &'static str> {
    let century_reg = crate::acpi::power().map_or(0, |p| p.fadt.century);
    let reg_b = cmos(0x0B);
    let raw = RtcRaw::from_unix(secs, reg_b, century_reg != 0).ok_or("date outside what the RTC holds")?;
    // SAFETY: standard CMOS index/data ports. Setting bit 7 of register B stops the clock's own
    // update cycle while the registers are written, so a carry cannot land between two of them;
    // clearing it restarts the clock.
    unsafe {
        let write = |reg: u8, v: u8| {
            outb(0x70, reg & 0x7F);
            outb(0x71, v);
        };
        write(0x0B, reg_b | 0x80);
        write(0x00, raw.sec);
        write(0x02, raw.min);
        write(0x04, raw.hour);
        write(0x07, raw.day);
        write(0x08, raw.month);
        write(0x09, raw.year);
        if century_reg != 0 {
            write(century_reg, raw.century);
        }
        write(0x0B, reg_b & !0x80);
    }
    Ok(())
}

/// For `/sys/clock`.
pub fn describe() -> alloc::string::String {
    let source = match SOURCE.load(Ordering::Relaxed) {
        1 => "rtc",
        2 => "set (not written to the rtc)",
        3 => "set and written to the rtc",
        _ => "none (counting from boot)",
    };
    let unix = unix_ns().map_or(alloc::string::String::from("unset"), |n| alloc::format!("{}", n / 1_000_000_000));
    alloc::format!("wall_source {source}\nwall_unix {unix}\nwall_sets {}\n", SETS.load(Ordering::Relaxed))
}
