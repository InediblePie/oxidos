//! Pure-logic helpers for platform power and time: FADT field extraction, the `\_S5` sleep
//! type from DSDT AML, and calendar/RTC conversions. Host-testable; no hardware access.
#![no_std]

/// A generic address structure (ACPI 5.2): where a register lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Gas {
    /// 0 = system memory, 1 = system I/O, 2 = PCI configuration space.
    pub space: u8,
    pub addr: u64,
}

/// The FADT fields the kernel uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Fadt {
    pub dsdt: u64,
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    pub pm1a_cnt: u32,
    pub pm1b_cnt: u32,
    pub century: u8,
    pub flags: u32,
    pub reset_reg: Gas,
    pub reset_value: u8,
}

pub const FLAG_RESET_REG_SUP: u32 = 1 << 10;

fn u32_at(t: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(t.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(t: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(t.get(o..o + 8)?.try_into().ok()?))
}

impl Fadt {
    /// Parse a whole FADT (`"FACP"` table, header included). Newer 64-bit fields win over the
    /// 32-bit ones when present and I/O-space.
    pub fn parse(t: &[u8]) -> Option<Fadt> {
        if t.get(0..4)? != b"FACP" {
            return None;
        }
        let len = (u32_at(t, 4)? as usize).min(t.len());
        let t = &t[..len];
        let mut f = Fadt {
            dsdt: u32_at(t, 40)? as u64,
            smi_cmd: u32_at(t, 48)?,
            acpi_enable: *t.get(52)?,
            pm1a_cnt: u32_at(t, 64)?,
            pm1b_cnt: u32_at(t, 68)?,
            century: *t.get(108)?,
            flags: u32_at(t, 112)?,
            ..Default::default()
        };
        if len >= 129 {
            f.reset_reg = Gas { space: t[116], addr: u64_at(t, 120)? };
            f.reset_value = t[128];
        }
        if len >= 148 {
            let x = u64_at(t, 140)?;
            if x != 0 {
                f.dsdt = x;
            }
        }
        if len >= 184 && t[172] == 1 {
            // X_PM1a_CNT_BLK: only trust it if it is I/O space and fits a port.
            let a = u64_at(t, 176)?;
            if a != 0 && a <= 0xFFFF {
                f.pm1a_cnt = a as u32;
            }
        }
        Some(f)
    }

    pub fn reset_supported(&self) -> bool {
        self.flags & FLAG_RESET_REG_SUP != 0 && self.reset_reg.addr != 0
    }
}

/// Find `\_S5` in AML and return `(SLP_TYPa, SLP_TYPb)`.
/// Looks for `_S5_` followed by a `PackageOp`, as every real DSDT encodes it.
pub fn parse_s5(aml: &[u8]) -> Option<(u8, u8)> {
    let mut i = 0;
    while i + 4 < aml.len() {
        if &aml[i..i + 4] == b"_S5_" {
            // Preceded by NameOp (0x08), optionally with a root-prefix `\` (0x5C).
            let before = if i >= 1 && aml[i - 1] == 0x5C { i.checked_sub(2) } else { i.checked_sub(1) };
            if before.map(|b| aml[b]) == Some(0x08) {
                if let Some(r) = s5_package(&aml[i + 4..]) {
                    return Some(r);
                }
            }
        }
        i += 1;
    }
    None
}

fn s5_package(p: &[u8]) -> Option<(u8, u8)> {
    if *p.first()? != 0x12 {
        return None;
    }
    // PkgLength: top two bits of the first byte = number of extra length bytes.
    let extra = (p.get(1)? >> 6) as usize;
    let mut pos = 2 + extra; // after PackageOp, PkgLength
    let _num_elements = *p.get(pos)?;
    pos += 1;
    let mut vals = [0u8; 2];
    for v in vals.iter_mut() {
        match *p.get(pos)? {
            0x0A => {
                *v = *p.get(pos + 1)?;
                pos += 2;
            }
            0x00 => pos += 1,
            0x01 => {
                *v = 1;
                pos += 1;
            }
            _ => return None,
        }
    }
    Some((vals[0], vals[1]))
}

/// Value to write to PM1x_CNT to enter S5: SLP_TYP in bits 10-12, SLP_EN bit 13.
pub fn pm1_s5_value(slp_typ: u8) -> u16 {
    ((slp_typ as u16 & 7) << 10) | (1 << 13)
}

// ---- calendar ----

/// Days since 1970-01-01 for a proleptic Gregorian date (Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`days_from_civil`]: `(year, month, day)`.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Raw CMOS RTC registers (as read; possibly BCD, possibly 12-hour).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtcRaw {
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    /// Century register (from the FADT), 0 if absent.
    pub century: u8,
    /// Status register B (bit 1 = 24-hour, bit 2 = binary).
    pub reg_b: u8,
}

fn bcd(v: u8) -> u8 {
    (v & 0x0F) + (v >> 4) * 10
}

impl RtcRaw {
    /// Unix time in seconds (the RTC is assumed to run in UTC), or `None` if the fields are
    /// out of range (e.g. a dead CMOS battery giving zeros).
    pub fn to_unix(&self) -> Option<i64> {
        let binary = self.reg_b & 4 != 0;
        let conv = |v: u8| if binary { v } else { bcd(v) };
        let pm = self.hour & 0x80 != 0;
        let mut hour = conv(self.hour & 0x7F);
        if self.reg_b & 2 == 0 {
            // 12-hour clock: 12 AM = 0, 12 PM = 12.
            hour %= 12;
            if pm {
                hour += 12;
            }
        }
        let (sec, min, day, month, yy) = (conv(self.sec), conv(self.min), conv(self.day), conv(self.month), conv(self.year));
        let year = if self.century != 0 {
            conv(self.century) as i64 * 100 + yy as i64
        } else {
            2000 + yy as i64
        };
        if sec > 59 || min > 59 || hour > 23 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        Some(days_from_civil(year, month as u32, day as u32) * 86400 + hour as i64 * 3600 + min as i64 * 60 + sec as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(civil_from_days(11017), (2000, 3, 1));
        for d in (-1000..40000).step_by(7) {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn rtc_bcd_24h() {
        let r = RtcRaw { sec: 0x56, min: 0x34, hour: 0x12, day: 0x15, month: 0x06, year: 0x24, century: 0x20, reg_b: 2 };
        assert_eq!(r.to_unix(), Some(days_from_civil(2024, 6, 15) * 86400 + 12 * 3600 + 34 * 60 + 56));
    }

    #[test]
    fn rtc_binary_12h_pm() {
        // 11:05:09 PM, binary
        let r = RtcRaw { sec: 9, min: 5, hour: 0x80 | 11, day: 1, month: 1, year: 25, century: 0, reg_b: 4 };
        assert_eq!(r.to_unix(), Some(days_from_civil(2025, 1, 1) * 86400 + 23 * 3600 + 5 * 60 + 9));
        // 12:00 AM is hour 0
        let r = RtcRaw { hour: 12, ..r };
        assert_eq!(r.to_unix(), Some(days_from_civil(2025, 1, 1) * 86400 + 0 * 3600 + 5 * 60 + 9));
    }

    #[test]
    fn rtc_garbage() {
        let r = RtcRaw { sec: 0, min: 0, hour: 0, day: 0, month: 0, year: 0, century: 0, reg_b: 2 };
        assert_eq!(r.to_unix(), None);
    }

    #[test]
    fn s5_typical() {
        // Name(\_S5, Package(){0x05, 0x05, 0, 0})
        let aml = [0x10, 0x00, 0x08, 0x5C, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
        assert_eq!(parse_s5(&aml), Some((5, 5)));
        assert_eq!(pm1_s5_value(5), 0x3400);
    }

    #[test]
    fn s5_small_ints_and_no_root() {
        let aml = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x04, 0x02, 0x00, 0x01];
        assert_eq!(parse_s5(&aml), Some((0, 1)));
        assert_eq!(parse_s5(&[1, 2, 3]), None);
    }

    #[test]
    fn fadt_fields() {
        let mut t = [0u8; 244];
        t[0..4].copy_from_slice(b"FACP");
        t[4..8].copy_from_slice(&244u32.to_le_bytes());
        t[40..44].copy_from_slice(&0x1000u32.to_le_bytes());
        t[64..68].copy_from_slice(&0x604u32.to_le_bytes());
        t[112..116].copy_from_slice(&FLAG_RESET_REG_SUP.to_le_bytes());
        t[116] = 1;
        t[120..128].copy_from_slice(&0xCF9u64.to_le_bytes());
        t[128] = 0x0E;
        let f = Fadt::parse(&t).unwrap();
        assert_eq!((f.dsdt, f.pm1a_cnt, f.reset_value), (0x1000, 0x604, 0x0E));
        assert!(f.reset_supported());
        assert_eq!(f.reset_reg, Gas { space: 1, addr: 0xCF9 });
        assert!(Fadt::parse(b"XXXX").is_none());
    }
}
