//! Time. `Instant` is the kernel's monotonic clock and `SystemTime` its realtime clock (RTC at
//! boot plus the monotonic clock), both in nanoseconds. Without a valid RTC `SystemTime` counts
//! from boot.
use crate::sys::pal::call;
use crate::time::Duration;

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct Instant(Duration);

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct SystemTime(Duration);

pub const UNIX_EPOCH: SystemTime = SystemTime(Duration::from_secs(0));

fn since_boot() -> Duration {
    match call::clock_ns(crate::sys::abi::clock::MONOTONIC) {
        Ok(ns) => Duration::from_nanos(ns),
        Err(_) => Duration::from_millis(call::uptime_ms()),
    }
}

impl Instant {
    pub fn now() -> Instant {
        Instant(since_boot())
    }

    pub fn checked_sub_instant(&self, other: &Instant) -> Option<Duration> {
        self.0.checked_sub(other.0)
    }

    pub fn checked_add_duration(&self, other: &Duration) -> Option<Instant> {
        Some(Instant(self.0.checked_add(*other)?))
    }

    pub fn checked_sub_duration(&self, other: &Duration) -> Option<Instant> {
        Some(Instant(self.0.checked_sub(*other)?))
    }
}

impl SystemTime {
    /// A time given as nanoseconds since the Unix epoch (file timestamps).
    pub fn from_epoch_nanos(ns: u64) -> SystemTime {
        SystemTime(Duration::from_nanos(ns))
    }

    /// Nanoseconds since the Unix epoch (saturating), for `utimes`.
    pub fn to_epoch_nanos(&self) -> u64 {
        u64::try_from(self.0.as_nanos()).unwrap_or(u64::MAX - 2)
    }

    pub const MAX: SystemTime = SystemTime(Duration::MAX);

    pub const MIN: SystemTime = SystemTime(Duration::ZERO);

    pub fn now() -> SystemTime {
        match call::clock_ns(crate::sys::abi::clock::REALTIME) {
            Ok(ns) => SystemTime(Duration::from_nanos(ns)),
            Err(_) => SystemTime(since_boot()),
        }
    }

    pub fn sub_time(&self, other: &SystemTime) -> Result<Duration, Duration> {
        self.0.checked_sub(other.0).ok_or_else(|| other.0 - self.0)
    }

    pub fn checked_add_duration(&self, other: &Duration) -> Option<SystemTime> {
        Some(SystemTime(self.0.checked_add(*other)?))
    }

    pub fn checked_sub_duration(&self, other: &Duration) -> Option<SystemTime> {
        Some(SystemTime(self.0.checked_sub(*other)?))
    }
}
