//! What the user has chosen for the whole desktop, kept in `/etc/gui.conf`, and how numbers are
//! written with those choices. A program that changes them saves and tells the server
//! ([`crate::Ui::prefs_changed`]), which makes every window read them again.

use std::sync::RwLock;

pub const PATH: &str = "/etc/gui.conf";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// Index into [`crate::theme::ACCENTS`].
    pub accent: usize,
    /// A built-in wallpaper's name, or the path of an image.
    pub wallpaper: String,
    /// Minutes to add to UTC for local time.
    pub utc_offset: i32,
    pub clock_24h: bool,
    pub seconds: bool,
    pub fahrenheit: bool,
    /// Sizes in thousands (MB) instead of 1024s (MiB).
    pub decimal_sizes: bool,
    /// Clock speeds always in MHz (otherwise GHz from 1000 MHz).
    pub mhz: bool,
    /// Network speed in bits instead of bytes a second.
    pub net_bits: bool,
    /// Pointer speed, 1 (slow) to 5 (fast).
    pub pointer_speed: u8,
    /// Two-finger scrolling on a touchpad moves the content with the fingers (otherwise the
    /// other way round, like a scroll bar).
    pub natural_scroll: bool,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            accent: 0,
            wallpaper: "Aurora".to_string(),
            utc_offset: 0,
            clock_24h: true,
            seconds: false,
            fahrenheit: false,
            decimal_sizes: false,
            mhz: false,
            net_bits: false,
            pointer_speed: 3,
            natural_scroll: true,
        }
    }
}

impl Prefs {
    /// Unknown keys and bad values are passed over.
    pub fn parse(text: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            let yes = value == "yes";
            match key {
                "accent" => p.accent = crate::theme::ACCENTS.iter().position(|a| a.0 == value).unwrap_or(p.accent),
                "wallpaper" if !value.is_empty() => p.wallpaper = value.to_string(),
                "utc_offset" => p.utc_offset = value.parse().ok().filter(|v| (-14 * 60..=14 * 60).contains(v)).unwrap_or(0),
                "clock_24h" => p.clock_24h = yes,
                "seconds" => p.seconds = yes,
                "fahrenheit" => p.fahrenheit = yes,
                "decimal_sizes" => p.decimal_sizes = yes,
                "mhz" => p.mhz = yes,
                "net_bits" => p.net_bits = yes,
                "natural_scroll" => p.natural_scroll = yes,
                "pointer_speed" => p.pointer_speed = value.parse().ok().filter(|v| (1..=5).contains(v)).unwrap_or(3),
                _ => {}
            }
        }
        p
    }

    pub fn render(&self) -> String {
        let yes = |b: bool| if b { "yes" } else { "no" };
        format!(
            "accent={}\nwallpaper={}\nutc_offset={}\nclock_24h={}\nseconds={}\nfahrenheit={}\ndecimal_sizes={}\nmhz={}\nnet_bits={}\npointer_speed={}\nnatural_scroll={}\n",
            crate::theme::ACCENTS[self.accent.min(crate::theme::ACCENTS.len() - 1)].0,
            self.wallpaper,
            self.utc_offset,
            yes(self.clock_24h),
            yes(self.seconds),
            yes(self.fahrenheit),
            yes(self.decimal_sizes),
            yes(self.mhz),
            yes(self.net_bits),
            self.pointer_speed,
            yes(self.natural_scroll)
        )
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::write(PATH, self.render())?;
        apply(self.clone());
        Ok(())
    }

    /// A number of bytes, such as `512 B` or `3.4 GiB`.
    pub fn bytes(&self, n: u64) -> String {
        let (base, units): (f64, [&str; 5]) =
            if self.decimal_sizes { (1000.0, ["B", "kB", "MB", "GB", "TB"]) } else { (1024.0, ["B", "KiB", "MiB", "GiB", "TiB"]) };
        let mut v = n as f64;
        let mut i = 0;
        while v >= base && i < units.len() - 1 {
            v /= base;
            i += 1;
        }
        if i == 0 || v >= 100.0 { format!("{v:.0} {}", units[i]) } else { format!("{v:.1} {}", units[i]) }
    }

    /// A network speed, from bytes a second.
    pub fn rate(&self, bytes_per_second: f64) -> String {
        if !self.net_bits {
            return format!("{}/s", self.bytes(bytes_per_second.max(0.0) as u64));
        }
        let bits = bytes_per_second.max(0.0) * 8.0;
        match bits {
            b if b >= 1e9 => format!("{:.2} Gbit/s", b / 1e9),
            b if b >= 1e6 => format!("{:.1} Mbit/s", b / 1e6),
            b => format!("{:.0} kbit/s", b / 1e3),
        }
    }

    pub fn temperature(&self, celsius: u32) -> String {
        if self.fahrenheit { format!("{} °F", celsius * 9 / 5 + 32) } else { format!("{celsius} °C") }
    }

    pub fn frequency(&self, mhz: u32) -> String {
        if self.mhz || mhz < 1000 { format!("{mhz} MHz") } else { format!("{:.2} GHz", f64::from(mhz) / 1000.0) }
    }

    /// The date and time, here, of `epoch` seconds after 1970 UTC.
    pub fn local(&self, epoch: i64) -> DateTime {
        DateTime::from_epoch(epoch + i64::from(self.utc_offset) * 60)
    }

    /// The time of day as the panel shows it.
    pub fn time_of_day(&self, t: &DateTime) -> String {
        let seconds = if self.seconds { format!(":{:02}", t.second) } else { String::new() };
        if self.clock_24h {
            format!("{:02}:{:02}{seconds}", t.hour, t.minute)
        } else {
            let half = if t.hour < 12 { "AM" } else { "PM" };
            format!("{}:{:02}{seconds} {half}", (t.hour + 11) % 12 + 1, t.minute)
        }
    }

    /// Such as `UTC+05:30`.
    pub fn zone(&self) -> String {
        if self.utc_offset == 0 {
            return "UTC".to_string();
        }
        let sign = if self.utc_offset < 0 { '-' } else { '+' };
        let m = self.utc_offset.abs();
        format!("UTC{sign}{:02}:{:02}", m / 60, m % 60)
    }
}

pub const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Monday.
    pub weekday: u32,
}

/// Days from 1970-01-01 to a date (Howard Hinnant's calendar arithmetic).
pub fn days_from_date(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

impl DateTime {
    pub fn from_epoch(seconds: i64) -> DateTime {
        let days = seconds.div_euclid(86_400);
        let rest = seconds.rem_euclid(86_400) as u32;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        DateTime {
            year,
            month,
            day,
            hour: rest / 3600,
            minute: rest / 60 % 60,
            second: rest % 60,
            weekday: (days + 3).rem_euclid(7) as u32,
        }
    }

    /// Such as `2026-12-12 14:05`.
    pub fn short(&self) -> String {
        format!("{:04}-{:02}-{:02} {:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute)
    }
}

static CURRENT: RwLock<Option<Prefs>> = RwLock::new(None);

fn apply(p: Prefs) {
    crate::theme::set_accent(p.accent);
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(p);
}

/// Read the file again (missing means the defaults).
pub fn reload() {
    apply(Prefs::parse(&std::fs::read_to_string(PATH).unwrap_or_default()));
}

pub fn current() -> Prefs {
    if let Some(p) = CURRENT.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return p.clone();
    }
    reload();
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_values() {
        let mut p = Prefs { accent: 2, wallpaper: "/root/a.png".into(), utc_offset: -300, seconds: true, ..Prefs::default() };
        (p.clock_24h, p.natural_scroll) = (false, false);
        assert_eq!(Prefs::parse(&p.render()), p);
        let p = Prefs::parse("accent=Mauve\npointer_speed=9\nutc_offset=999999\nnonsense\n");
        assert_eq!(p, Prefs::default());
    }

    #[test]
    fn units() {
        let mut p = Prefs::default();
        assert_eq!(p.bytes(512), "512 B");
        assert_eq!(p.bytes(8 << 30), "8.0 GiB");
        assert_eq!(p.temperature(50), "50 °C");
        assert_eq!(p.frequency(2112), "2.11 GHz");
        assert_eq!(p.frequency(800), "800 MHz");
        (p.decimal_sizes, p.fahrenheit, p.mhz, p.net_bits) = (true, true, true, true);
        assert_eq!(p.bytes(1_500_000), "1.5 MB");
        assert_eq!(p.temperature(50), "122 °F");
        assert_eq!(p.frequency(2112), "2112 MHz");
        assert_eq!(p.rate(12_500_000.0), "100.0 Mbit/s");
    }

    #[test]
    fn dates() {
        let t = DateTime::from_epoch(1_797_118_800);
        assert_eq!((t.year, t.month, t.day, t.hour, t.minute, t.weekday), (2026, 12, 12, 23, 40, 5));
        assert_eq!(days_from_date(t.year, t.month, t.day), 1_797_118_800 / 86_400);
        let mut p = Prefs { utc_offset: 60, ..Prefs::default() };
        assert_eq!(p.local(1_797_118_800).short(), "2026-12-13 00:40");
        p.clock_24h = false;
        assert_eq!(p.time_of_day(&p.local(1_797_118_800)), "12:40 AM");
        assert_eq!(p.zone(), "UTC+01:00");
    }
}
