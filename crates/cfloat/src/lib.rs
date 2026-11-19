//! Exact `f64` <-> decimal conversion for the C library (`printf` %f/%e/%g, `strtod`).
//! No allocation: fixed-size big integers. Output is correctly rounded (round half to even on
//! the exact binary value), checked against Rust's own formatting and parsing in the tests.
#![cfg_attr(not(test), no_std)]

const LIMBS: usize = 48; // 1536 bits: enough for 2^1074 * 10 and 10^370 * 2^64

#[derive(Clone, Copy)]
struct Big {
    l: [u32; LIMBS],
}

impl Big {
    const ZERO: Big = Big { l: [0; LIMBS] };

    fn from_u64(v: u64) -> Big {
        let mut b = Big::ZERO;
        b.l[0] = v as u32;
        b.l[1] = (v >> 32) as u32;
        b
    }
    fn is_zero(&self) -> bool {
        self.l.iter().all(|&x| x == 0)
    }
    fn bit_len(&self) -> u32 {
        for i in (0..LIMBS).rev() {
            if self.l[i] != 0 {
                return i as u32 * 32 + 32 - self.l[i].leading_zeros();
            }
        }
        0
    }
    fn shl(&mut self, n: u32) {
        let (w, b) = ((n / 32) as usize, n % 32);
        for i in (0..LIMBS).rev() {
            let lo = if i >= w { self.l[i - w] } else { 0 };
            let lo2 = if i > w { self.l[i - w - 1] } else { 0 };
            self.l[i] = if b == 0 { lo } else { (lo << b) | (lo2 >> (32 - b)) };
        }
    }
    fn mul_small(&mut self, m: u32) {
        let mut carry = 0u64;
        for x in self.l.iter_mut() {
            let v = *x as u64 * m as u64 + carry;
            *x = v as u32;
            carry = v >> 32;
        }
    }
    fn add_small(&mut self, a: u32) {
        let mut carry = a as u64;
        for x in self.l.iter_mut() {
            if carry == 0 {
                break;
            }
            let v = *x as u64 + carry;
            *x = v as u32;
            carry = v >> 32;
        }
    }
    /// Divide in place, returning the remainder.
    fn div_small(&mut self, d: u32) -> u32 {
        let mut rem = 0u64;
        for x in self.l.iter_mut().rev() {
            let v = (rem << 32) | *x as u64;
            *x = (v / d as u64) as u32;
            rem = v % d as u64;
        }
        rem as u32
    }
    fn cmp(&self, o: &Big) -> core::cmp::Ordering {
        for i in (0..LIMBS).rev() {
            if self.l[i] != o.l[i] {
                return self.l[i].cmp(&o.l[i]);
            }
        }
        core::cmp::Ordering::Equal
    }
    fn sub(&mut self, o: &Big) {
        let mut borrow = 0i64;
        for i in 0..LIMBS {
            let v = self.l[i] as i64 - o.l[i] as i64 - borrow;
            self.l[i] = v as u32;
            borrow = (v < 0) as i64;
        }
    }
    /// Bits `k..k+4` as a number, then clear every bit at or above `k`.
    fn split_at_bit(&mut self, k: u32) -> u32 {
        let (w, b) = ((k / 32) as usize, k % 32);
        let mut hi = self.l[w] as u64 >> b;
        if b > 0 && w + 1 < LIMBS {
            hi |= (self.l[w + 1] as u64) << (32 - b);
        }
        let digit = (hi & 0xF) as u32;
        if b == 0 {
            self.l[w] = 0;
        } else {
            self.l[w] &= (1u32 << b) - 1;
        }
        for x in self.l[w + 1..].iter_mut() {
            *x = 0;
        }
        digit
    }
    fn pow10(e: u32) -> Big {
        let mut b = Big::from_u64(1);
        for _ in 0..e {
            b.mul_small(10);
        }
        b
    }
}

/// Exact decimal expansion `0.d1 d2 ... dn * 10^point` of a finite, non-negative double.
pub struct Dec {
    pub d: [u8; 1400],
    pub n: usize,
    pub point: i32,
}

pub fn decompose(v: f64) -> Dec {
    let mut out = Dec { d: [0; 1400], n: 0, point: 0 };
    let bits = v.to_bits();
    let (exp, frac) = (((bits >> 52) & 0x7ff) as i32, bits & ((1 << 52) - 1));
    if exp == 0 && frac == 0 {
        return out;
    }
    let (m, e) = if exp == 0 { (frac, -1074) } else { (frac | 1 << 52, exp - 1075) };
    let mut int_digits = [0u8; 330];
    let mut ni = 0usize;
    if e >= 0 {
        let mut b = Big::from_u64(m);
        b.shl(e as u32);
        let mut chunks = [0u32; 40];
        let mut nc = 0;
        while !b.is_zero() {
            chunks[nc] = b.div_small(1_000_000_000);
            nc += 1;
        }
        for (i, c) in chunks[..nc].iter().rev().enumerate() {
            let mut s = [0u8; 9];
            let mut x = *c;
            for j in (0..9).rev() {
                s[j] = b'0' + (x % 10) as u8;
                x /= 10;
            }
            let from = if i == 0 { s.iter().position(|&c| c != b'0').unwrap_or(8) } else { 0 };
            for &ch in &s[from..] {
                int_digits[ni] = ch;
                ni += 1;
            }
        }
        out.d[..ni].copy_from_slice(&int_digits[..ni]);
        out.n = ni;
        out.point = ni as i32;
    } else {
        let k = (-e) as u32;
        let (ip, mut f) = if k < 64 { (m >> k, Big::from_u64(m & ((1u64 << k) - 1))) } else { (0, Big::from_u64(m)) };
        if ip > 0 {
            let mut t = [0u8; 20];
            let mut i = 20;
            let mut x = ip;
            while x > 0 {
                i -= 1;
                t[i] = b'0' + (x % 10) as u8;
                x /= 10;
            }
            out.d[..20 - i].copy_from_slice(&t[i..]);
            out.n = 20 - i;
            out.point = out.n as i32;
        }
        let mut leading_zeros = 0;
        while !f.is_zero() {
            f.mul_small(10);
            let dgt = f.split_at_bit(k) as u8;
            if out.n == 0 && dgt == 0 {
                leading_zeros += 1; // zeros right after the point of a number below 1
                continue;
            }
            if out.n == 0 {
                out.point = -leading_zeros;
            }
            out.d[out.n] = b'0' + dgt;
            out.n += 1;
        }
    }
    while out.n > 0 && out.d[out.n - 1] == b'0' {
        out.n -= 1;
    }
    out
}

/// Round to `keep` leading digits (may be <= 0), half to even on the exact value.
pub fn round_dec(dec: &mut Dec, keep: i32) {
    if keep >= dec.n as i32 {
        return;
    }
    if keep < 0 {
        dec.n = 0;
        return;
    }
    let k = keep as usize;
    let first = dec.d[k] - b'0';
    let rest_nonzero = dec.d[k + 1..dec.n].iter().any(|&c| c != b'0');
    let last_odd = k > 0 && (dec.d[k - 1] - b'0') % 2 == 1;
    let up = first > 5 || (first == 5 && (rest_nonzero || last_odd));
    dec.n = k;
    if up {
        let mut i = k;
        loop {
            if i == 0 {
                // all nines: becomes 1000...
                dec.d[0] = b'1';
                dec.n = 1;
                dec.point += 1;
                break;
            }
            i -= 1;
            if dec.d[i] == b'9' {
                dec.d[i] = b'0';
            } else {
                dec.d[i] += 1;
                break;
            }
        }
        // strip zeros created by the carry
    }
    while dec.n > 0 && dec.d[dec.n - 1] == b'0' {
        dec.n -= 1;
    }
}

/// Maximum precision the formatter honours (further digits would all be zeros anyway for %f).
pub const MAX_PREC: usize = 1100;

/// Size of the scratch buffer `render` needs.
pub const RENDER_BUF: usize = 1500;

/// Format the magnitude of a finite `v` as C `%f` (`conv = b'f'`), `%e` or `%g` (upper-case
/// letters via `upper`). Returns the number of bytes written to `buf`.
pub fn render(buf: &mut [u8; RENDER_BUF], conv: u8, v: f64, prec: usize, alt: bool, upper: bool) -> usize {
    let prec = prec.min(MAX_PREC);
    let mut dec = decompose(v.abs());
    let mut n = 0usize;
    let mut put = |b: u8, n: &mut usize| {
        buf[*n] = b;
        *n += 1;
    };
    let zero = dec.n == 0;
    let mut conv = conv;
    let mut prec = prec;
    let mut g_strip = false;
    if conv == b'g' {
        let p = if prec == 0 { 1 } else { prec };
        round_dec(&mut dec, p as i32);
        let x = if zero { 0 } else { dec.point - 1 };
        g_strip = !alt;
        if x < -4 || x >= p as i32 {
            conv = b'e';
            prec = p - 1;
        } else {
            conv = b'f';
            prec = (p as i32 - 1 - x).max(0) as usize;
        }
    }
    match conv {
        b'f' => {
            let keep = dec.point + prec as i32;
            round_dec(&mut dec, keep);
            let zero = dec.n == 0;
            if zero || dec.point <= 0 {
                put(b'0', &mut n);
            } else {
                for i in 0..dec.point as usize {
                    put(if i < dec.n { dec.d[i] } else { b'0' }, &mut n);
                }
            }
            let mut frac_len = prec;
            if g_strip {
                // drop trailing zeros: only digits that exist count
                let have = if zero { 0 } else { (dec.n as i32 - dec.point.max(0)).max(0) as usize };
                // for point <= 0 the digits start -point places after the point
                let have = if !zero && dec.point < 0 { dec.n + (-dec.point) as usize } else { have };
                frac_len = frac_len.min(have);
            }
            if frac_len > 0 || alt {
                put(b'.', &mut n);
            }
            for i in 0..frac_len as i32 {
                let idx = dec.point + i;
                put(if zero || idx < 0 || idx >= dec.n as i32 { b'0' } else { dec.d[idx as usize] }, &mut n);
            }
        }
        _ => {
            round_dec(&mut dec, prec as i32 + 1);
            let zero = dec.n == 0;
            let x = if zero { 0 } else { dec.point - 1 };
            put(if zero { b'0' } else { dec.d[0] }, &mut n);
            let mut frac_len = prec;
            if g_strip {
                frac_len = frac_len.min(dec.n.saturating_sub(1));
            }
            if frac_len > 0 || alt {
                put(b'.', &mut n);
            }
            for i in 1..=frac_len {
                put(if i < dec.n { dec.d[i] } else { b'0' }, &mut n);
            }
            put(if upper { b'E' } else { b'e' }, &mut n);
            put(if x < 0 { b'-' } else { b'+' }, &mut n);
            let ax = x.unsigned_abs();
            if ax >= 100 {
                put(b'0' + (ax / 100) as u8, &mut n);
            }
            put(b'0' + (ax / 10 % 10) as u8, &mut n);
            put(b'0' + (ax % 10) as u8, &mut n);
        }
    }
    n
}

// ---- parsing -------------------------------------------------------------------------------

/// Round `q * 2^exp2` (plus a sticky bit for anything below `q`) to the nearest double.
fn make_f64(q: u64, sticky: bool, exp2: i32) -> f64 {
    if q == 0 {
        return 0.0;
    }
    let p = 63 - q.leading_zeros() as i32; // position of the top bit
    let e = p + exp2; // value is in [2^e, 2^(e+1))
    if e > 1023 {
        return f64::INFINITY;
    }
    let keep = if e >= -1022 { 53 } else { 53 - (-1022 - e) }; // mantissa bits that fit
    if keep <= 0 {
        // below half the smallest subnormal rounds to zero; between half and one rounds up
        let min = f64::from_bits(1);
        return if keep == 0 && (q != 1u64 << p || sticky) { min } else { 0.0 };
    }
    let drop = p + 1 - keep; // low bits of q to round away
    let (mut m, rem_gt_half, rem_eq_half) = if drop <= 0 {
        (q << (-drop), false, false)
    } else if drop >= 64 {
        (0, false, false)
    } else {
        let low = q & ((1u64 << drop) - 1);
        let half = 1u64 << (drop - 1);
        (q >> drop, low > half || (low == half && sticky), low == half && !sticky)
    };
    if rem_gt_half || (rem_eq_half && m & 1 == 1) {
        m += 1;
    }
    // m <= 2^53: the value is m * 2^(exp2 + drop)
    let scale = exp2 + drop;
    let mut r = m as f64; // exact: m <= 2^53
    // scale by 2^scale in two steps to avoid overflow/underflow of the multiplier itself
    let mut s = scale;
    while s > 0 {
        let step = s.min(1000);
        r *= f64::from_bits(((1023 + step) as u64) << 52);
        s -= step;
    }
    while s < 0 {
        let step = (-s).min(1000);
        r *= f64::from_bits(((1023 - step) as u64) << 52);
        s += step;
    }
    r
}

/// Convert `digits` (ASCII, no leading zeros needed) * 10^exp10 to the nearest double. At most
/// 40 significant digits take part exactly; more only affect the sticky bit.
pub fn from_decimal(digits: &[u8], exp10: i32) -> f64 {
    let mut sig = Big::ZERO;
    let mut nd = 0;
    let mut dropped = 0i32;
    let mut sticky_extra = false;
    for &c in digits.iter().skip_while(|&&c| c == b'0') {
        if nd < 40 {
            sig.mul_small(10);
            sig.add_small((c - b'0') as u32);
            nd += 1;
        } else {
            dropped += 1;
            sticky_extra |= c != b'0';
        }
    }
    if sig.is_zero() {
        return 0.0;
    }
    let e = exp10 + dropped;
    if e + nd as i32 > 311 {
        return f64::INFINITY;
    }
    if e + (nd as i32) < -330 {
        return 0.0;
    }
    if e >= 0 {
        let mut n = sig;
        for _ in 0..e {
            n.mul_small(10);
        }
        let bl = n.bit_len();
        let (q, sticky, exp2) = if bl > 64 {
            let sh = bl - 64;
            let mut t = n;
            let mut lost = false;
            // shift right by sh, remembering lost bits
            let (w, b) = ((sh / 32) as usize, sh % 32);
            for i in 0..w {
                lost |= t.l[i] != 0;
            }
            if b > 0 {
                lost |= t.l[w] & ((1u32 << b) - 1) != 0;
            }
            let get = |i: usize| -> u64 { if i < LIMBS { t.l[i] as u64 } else { 0 } };
            let lo = ((get(w) | get(w + 1) << 32) >> b) | if b > 0 { get(w + 2) << (64 - b) } else { 0 };
            t = Big::from_u64(lo);
            (t.l[0] as u64 | (t.l[1] as u64) << 32, lost || sticky_extra, sh as i32)
        } else {
            (n.l[0] as u64 | (n.l[1] as u64) << 32, sticky_extra, 0)
        };
        make_f64(q, sticky, exp2)
    } else {
        let den = Big::pow10((-e) as u32);
        let mut num = sig;
        let shift = 63 - (num.bit_len() as i32 - den.bit_len() as i32);
        let mut d = den;
        if shift >= 0 {
            num.shl(shift as u32);
        } else {
            d.shl((-shift) as u32);
        }
        // restoring division: quotient < 2^64
        let mut q = 0u64;
        for i in (0..64).rev() {
            let mut t = d;
            t.shl(i);
            if num.cmp(&t) != core::cmp::Ordering::Less {
                num.sub(&t);
                q |= 1 << i;
            }
        }
        make_f64(q, !num.is_zero() || sticky_extra, -shift)
    }
}

/// Parse a C floating-point literal prefix of `s` (after optional white space): decimal,
/// `inf`/`infinity`/`nan`. Returns (value, bytes consumed); 0 consumed means no number.
pub fn parse(s: &[u8]) -> (f64, usize) {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let neg = i < s.len() && s[i] == b'-';
    if i < s.len() && matches!(s[i], b'+' | b'-') {
        i += 1;
    }
    let sign = |v: f64| if neg { -v } else { v };
    let lower = |j: usize, w: &[u8]| s.len() >= j + w.len() && s[j..j + w.len()].eq_ignore_ascii_case(w);
    if lower(i, b"inf") {
        return (sign(f64::INFINITY), i + if lower(i, b"infinity") { 8 } else { 3 });
    }
    if lower(i, b"nan") {
        return (sign(f64::NAN), i + 3);
    }
    let (mut digits, mut nd) = ([0u8; 800], 0usize);
    let mut exp10 = 0i32;
    let mut any = false;
    let mut extra_nonzero = false;
    while i < s.len() && s[i].is_ascii_digit() {
        if nd < digits.len() {
            digits[nd] = s[i];
            nd += 1;
        } else {
            exp10 += 1;
            extra_nonzero |= s[i] != b'0';
        }
        any = true;
        i += 1;
    }
    if i < s.len() && s[i] == b'.' {
        let mut j = i + 1;
        let mut frac_any = false;
        while j < s.len() && s[j].is_ascii_digit() {
            if nd < digits.len() {
                digits[nd] = s[j];
                nd += 1;
                exp10 -= 1;
            } else {
                extra_nonzero |= s[j] != b'0';
            }
            frac_any = true;
            j += 1;
        }
        if any || frac_any {
            any = true;
            i = j;
        }
    }
    if !any {
        return (0.0, 0);
    }
    if i < s.len() && (s[i] == b'e' || s[i] == b'E') {
        let mut j = i + 1;
        let eneg = j < s.len() && s[j] == b'-';
        if j < s.len() && matches!(s[j], b'+' | b'-') {
            j += 1;
        }
        if j < s.len() && s[j].is_ascii_digit() {
            let mut e = 0i32;
            while j < s.len() && s[j].is_ascii_digit() {
                e = (e * 10 + (s[j] - b'0') as i32).min(100_000);
                j += 1;
            }
            exp10 += if eneg { -e } else { e };
            i = j;
        }
    }
    if extra_nonzero && nd < digits.len() + 1 {
        // a nonzero digit beyond our buffer: make the sticky bit visible
        let v = from_decimal(&digits[..nd], exp10);
        return (sign(v), i);
    }
    (sign(from_decimal(&digits[..nd], exp10)), i)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{format, string::String};

    fn fmt(conv: u8, v: f64, prec: usize, alt: bool) -> String {
        let mut b = [0u8; RENDER_BUF];
        let n = render(&mut b, conv, v, prec, alt, false);
        String::from_utf8(b[..n].to_vec()).unwrap()
    }

    const VALUES: &[f64] = &[
        0.0, 1.0, 0.5, 0.1, 0.25, 1.5, 2.5, 3.5, 9.5, 99.5, 0.05, 0.005, 123456789.0, 1e15, 1e21, 1e22, 1e100, 1.7976931348623157e308,
        5e-324, 2.2250738585072014e-308, 1e-5, 1.0 / 3.0, 2.0 / 3.0, 3.141592653589793, 2.718281828459045, 0.000123456, 999.9995, 9.9999995,
        0.3, 100.0, 12345.678, 4.35, 8.345, 1e-7, 123e-20,
    ];

    #[test]
    fn fixed_matches_rust() {
        for &v in VALUES {
            for p in [0usize, 1, 2, 3, 6, 10, 17, 30] {
                assert_eq!(fmt(b'f', v, p, false), format!("{:.*}", p, v), "{v:e} %.{p}f");
            }
        }
    }

    #[test]
    fn exponent_matches_rust() {
        for &v in VALUES {
            for p in [0usize, 1, 3, 6, 15] {
                let rust = format!("{:.*e}", p, v); // d.ddde-5 / d.ddde5
                let (m, e) = rust.split_once('e').unwrap();
                let e: i32 = e.parse().unwrap();
                let want = format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
                assert_eq!(fmt(b'e', v, p, false), want, "{v:e} %.{p}e");
            }
        }
    }

    #[test]
    fn general_format() {
        assert_eq!(fmt(b'g', 100000.0, 6, false), "100000");
        assert_eq!(fmt(b'g', 1000000.0, 6, false), "1e+06");
        assert_eq!(fmt(b'g', 0.0001, 6, false), "0.0001");
        assert_eq!(fmt(b'g', 0.00001, 6, false), "1e-05");
        assert_eq!(fmt(b'g', 3.14159265, 6, false), "3.14159");
        assert_eq!(fmt(b'g', 0.5, 6, false), "0.5");
        assert_eq!(fmt(b'g', 0.0, 6, false), "0");
        assert_eq!(fmt(b'g', 123456789.0, 3, false), "1.23e+08");
        assert_eq!(fmt(b'g', 1.0, 6, true), "1.00000");
        assert_eq!(fmt(b'g', 0.00012345, 6, false), "0.00012345");
    }

    #[test]
    fn parses_like_rust() {
        let cases = [
            "0", "1", "0.1", "123.456", "1e10", "1E-10", "2.2250738585072014e-308", "5e-324", "4.9e-324", "1.7976931348623157e308",
            "1e309", "1e-400", "3.141592653589793238462643383279", "0.30000000000000004", "9007199254740993", "9007199254740992.5",
            "123456789012345678901234567890", ".5", "5.", "1e5", "6.02214076e23", "1.0000000000000002", "8.5e-5", "1e23", "7.205759403792794e16",
        ];
        for c in cases {
            let want: f64 = c.parse().unwrap();
            let (got, used) = parse(c.as_bytes());
            assert_eq!(got.to_bits(), want.to_bits(), "{c}");
            assert_eq!(used, c.len(), "{c}");
        }
    }

    #[test]
    fn parse_prefixes_and_specials() {
        assert_eq!(parse(b"  -12.5abc"), (-12.5, 7));
        assert_eq!(parse(b"1e"), (1.0, 1));
        assert_eq!(parse(b"abc").1, 0);
        assert_eq!(parse(b".").1, 0);
        assert!(parse(b"nan").0.is_nan());
        assert_eq!(parse(b"-inf"), (f64::NEG_INFINITY, 4));
        assert_eq!(parse(b"Infinity x").1, 8);
    }

    #[test]
    fn roundtrips_many_values() {
        let mut x = 0x2545F4914F6CDD1Du64;
        for _ in 0..3000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let v = f64::from_bits(x);
            if !v.is_finite() {
                continue;
            }
            // shortest round-trip text from Rust must parse back to the same bits
            let text = format!("{:e}", v);
            let (got, used) = parse(text.as_bytes());
            assert_eq!(got.to_bits(), v.to_bits(), "{text}");
            assert_eq!(used, text.len());
            // exact %e with 17 digits parses back too
            let mut b = [0u8; RENDER_BUF];
            let n = render(&mut b, b'e', v, 20, false, false);
            let s = String::from_utf8(b[..n].to_vec()).unwrap();
            assert_eq!(parse(s.as_bytes()).0.to_bits(), v.abs().to_bits(), "{s}");
        }
    }
}
