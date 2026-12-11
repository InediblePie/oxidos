//! SNTP as pure logic, for `/bin/sntp` (ADR 0022).
//!
//! One round trip: the client sends a 48-byte request whose *transmit* timestamp is a nonce (the
//! local time with random low bits); the server copies it into the *originate* field of its
//! answer, so an answer that does not echo it is not an answer to this request (the usual defence
//! against off-path forgeries). The clock offset comes from the four timestamps:
//!
//! ```text
//!   T1 client sends      T2 server receives      T3 server sends      T4 client receives
//!   offset = ((T2 - T1) + (T3 - T4)) / 2          delay = (T4 - T1) - (T3 - T2)
//! ```
//!
//! SNTP is not NTP: one server, one sample, no filtering, no drift model. A forged or wrong answer
//! can move the clock, which is why [`decide`] refuses big steps unless the clock is plainly
//! unset or the caller insists.
#![cfg_attr(not(test), no_std)]

/// Seconds between the NTP epoch (1900-01-01) and the Unix epoch (1970-01-01).
pub const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
pub const PACKET_LEN: usize = 48;
pub const PORT: u16 = 123;

const NS: i128 = 1_000_000_000;

/// An NTP timestamp: seconds since 1900 (mod 2^32) and a 32-bit binary fraction.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Timestamp {
    pub secs: u32,
    pub frac: u32,
}

impl Timestamp {
    pub const ZERO: Timestamp = Timestamp { secs: 0, frac: 0 };

    pub fn is_zero(&self) -> bool {
        *self == Timestamp::ZERO
    }

    /// From Unix nanoseconds (era 0 wraps in 2036; only the low 32 bits of the seconds are kept).
    pub fn from_unix_ns(ns: i128) -> Timestamp {
        let secs = ns.div_euclid(NS) + NTP_UNIX_OFFSET as i128;
        let frac = (ns.rem_euclid(NS) << 32) / NS;
        Timestamp { secs: secs as u32, frac: frac as u32 }
    }

    /// To Unix nanoseconds, choosing the era (multiple of 2^32 s) that puts the result closest to
    /// `pivot_unix_secs`: any plausible local clock, even a wrong one, is far closer to the right
    /// era than 136 years away.
    pub fn to_unix_ns(&self, pivot_unix_secs: i64) -> i128 {
        let base = i128::from(self.secs) - NTP_UNIX_OFFSET as i128;
        let era = 1i128 << 32;
        let k = (i128::from(pivot_unix_secs) - base + era / 2).div_euclid(era);
        let secs = base + k * era;
        secs * NS + ((i128::from(self.frac) * NS + (1 << 31)) >> 32)
    }

    fn put(&self, out: &mut [u8]) {
        out[..4].copy_from_slice(&self.secs.to_be_bytes());
        out[4..8].copy_from_slice(&self.frac.to_be_bytes());
    }

    fn get(b: &[u8]) -> Timestamp {
        Timestamp { secs: u32::from_be_bytes([b[0], b[1], b[2], b[3]]), frac: u32::from_be_bytes([b[4], b[5], b[6], b[7]]) }
    }
}

/// A request: version 4, mode 3 (client), `nonce` as the transmit timestamp.
pub fn request(nonce: Timestamp) -> [u8; PACKET_LEN] {
    let mut p = [0u8; PACKET_LEN];
    p[0] = (4 << 3) | 3;
    nonce.put(&mut p[40..48]);
    p
}

/// A request's nonce: the send time (so a sloppy server that echoes only the seconds still
/// works) with the fraction replaced by random bits: 32 unguessable bits for an off-path
/// attacker, who would otherwise only have to guess the time.
pub fn nonce(unix_ns: i128, random: u32) -> Timestamp {
    Timestamp { frac: random, ..Timestamp::from_unix_ns(unix_ns) }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Error {
    /// Fewer than 48 bytes.
    Short,
    /// Not a version 3 or 4 server answer (mode 4).
    NotServerReply,
    /// The server says its clock is not synchronised (leap indicator 3).
    Unsynchronised,
    /// Stratum 0: "kiss-o'-death" with a four-letter code (RATE: slow down, DENY: go away, ...).
    Kiss([u8; 4]),
    /// Stratum above 15.
    BadStratum(u8),
    /// The originate field is not our nonce: not an answer to this request.
    WrongOrigin,
    /// The server sent no transmit time.
    NoTime,
    /// Negative or absurd round trip.
    BadDelay,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Short => f.write_str("the reply is too short"),
            Error::NotServerReply => f.write_str("the reply is not an NTP server answer"),
            Error::Unsynchronised => f.write_str("the server's own clock is not synchronised"),
            Error::Kiss(c) => write!(f, "the server refused (kiss code {})", core::str::from_utf8(c).unwrap_or("????")),
            Error::BadStratum(s) => write!(f, "the server has an unusable stratum ({s})"),
            Error::WrongOrigin => f.write_str("the reply does not answer our request"),
            Error::NoTime => f.write_str("the reply carries no time"),
            Error::BadDelay => f.write_str("the round trip time is not plausible"),
        }
    }
}

/// What the server told us.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Reply {
    pub stratum: u8,
    /// T2: when the request arrived.
    pub receive: Timestamp,
    /// T3: when the answer left.
    pub transmit: Timestamp,
}

/// Check and read an answer to the request that carried `nonce`.
pub fn parse_reply(data: &[u8], nonce: Timestamp) -> Result<Reply, Error> {
    if data.len() < PACKET_LEN {
        return Err(Error::Short);
    }
    let (li, vn, mode) = (data[0] >> 6, (data[0] >> 3) & 7, data[0] & 7);
    if mode != 4 || !(3..=4).contains(&vn) {
        return Err(Error::NotServerReply);
    }
    let stratum = data[1];
    if stratum == 0 {
        return Err(Error::Kiss([data[12], data[13], data[14], data[15]]));
    }
    if Timestamp::get(&data[24..32]) != nonce {
        return Err(Error::WrongOrigin);
    }
    if li == 3 {
        return Err(Error::Unsynchronised);
    }
    if stratum > 15 {
        return Err(Error::BadStratum(stratum));
    }
    let (receive, transmit) = (Timestamp::get(&data[32..40]), Timestamp::get(&data[40..48]));
    if transmit.is_zero() || receive.is_zero() {
        return Err(Error::NoTime);
    }
    Ok(Reply { stratum, receive, transmit })
}

/// The result of one exchange, in nanoseconds.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Sample {
    /// Add this to the local clock to get the server's time.
    pub offset_ns: i128,
    pub delay_ns: i128,
}

/// A round trip longer than this is not used: the offset error is up to half of it.
pub const MAX_DELAY_NS: i128 = 5 * NS;

/// Offset and delay from the reply and the local clock at sending (`t1`) and at receiving (`t4`),
/// both in Unix nanoseconds.
pub fn sample(reply: &Reply, t1: i128, t4: i128) -> Result<Sample, Error> {
    // Era pivot: the local clock, but never earlier than 2024 (a clock that was never set reads
    // 1970 or boot time, and must not pick era 0 for a date after 2036).
    let pivot = ((t4 / NS) as i64).max(SANE_AFTER_UNIX);
    let t2 = reply.receive.to_unix_ns(pivot);
    let t3 = reply.transmit.to_unix_ns(pivot);
    let delay_ns = (t4 - t1) - (t3 - t2);
    // A server may hold a request for a moment, but a negative delay beyond clock noise is a lie.
    if delay_ns < -10_000_000 || delay_ns > MAX_DELAY_NS {
        return Err(Error::BadDelay);
    }
    Ok(Sample { offset_ns: ((t2 - t1) + (t3 - t4)) / 2, delay_ns: delay_ns.max(0) })
}

/// What to do with an offset.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Action {
    /// Close enough: leave the clock alone.
    Keep,
    /// Move the clock by this many nanoseconds (to `now + offset`).
    Step(i128),
    /// Too big a jump to trust without being told to.
    Refuse,
}

/// A clock that reads earlier than this is simply unset (1 Jan 2024).
pub const SANE_AFTER_UNIX: i64 = 1_704_067_200;

/// Decide. `local_unix_secs` is the current clock (`None`: the machine has no clock at all),
/// `tolerance_ns` the error to ignore, `limit_ns` the largest step taken without `force`.
/// A clock that is unset, or missing, may be set to anything: there is nothing to protect.
pub fn decide(offset_ns: i128, local_unix_secs: Option<i64>, force: bool, tolerance_ns: i128, limit_ns: i128) -> Action {
    let unset = local_unix_secs.is_none_or(|s| s < SANE_AFTER_UNIX);
    if unset || force {
        return Action::Step(offset_ns);
    }
    let size = offset_ns.abs();
    if size <= tolerance_ns {
        Action::Keep
    } else if size <= limit_ns {
        Action::Step(offset_ns)
    } else {
        Action::Refuse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-11 12:00:00 UTC.
    const NOW: i128 = 1_797_000_000 * NS;

    fn answer(origin: Timestamp, stratum: u8, t2: Timestamp, t3: Timestamp) -> [u8; PACKET_LEN] {
        let mut p = [0u8; PACKET_LEN];
        p[0] = (4 << 3) | 4;
        p[1] = stratum;
        origin.put(&mut p[24..32]);
        t2.put(&mut p[32..40]);
        t3.put(&mut p[40..48]);
        p
    }

    #[test]
    fn timestamps_convert_both_ways() {
        let ts = Timestamp::from_unix_ns(NOW + 500_000_000);
        assert_eq!(ts.secs as u64, 1_797_000_000 + NTP_UNIX_OFFSET);
        assert_eq!(ts.frac, 1 << 31);
        assert_eq!(ts.to_unix_ns(1_797_000_000), NOW + 500_000_000);
        // 1 ns survives the round trip to within the fraction's resolution (0.23 ns).
        let back = Timestamp::from_unix_ns(NOW + 1).to_unix_ns(1_797_000_000);
        assert!((back - NOW - 1).abs() <= 1);
    }

    #[test]
    fn era_is_chosen_near_the_local_clock() {
        // 2040: the 32-bit seconds have wrapped; a 2026 pivot would pick era 0 and be off by
        // 136 years. A pivot in 2039 picks era 1.
        let t2040 = 2_208_988_800i128 + 2_208_988_800 + 100; // seconds since 1900: wraps
        let ts = Timestamp { secs: (t2040 as u64 & 0xFFFF_FFFF) as u32, frac: 0 };
        let unix_2040 = (t2040 - NTP_UNIX_OFFSET as i128) * NS;
        assert_eq!(ts.to_unix_ns(2_200_000_000), unix_2040);
        // And a pivot far in the past (an unset clock at 1970) still lands in era 0 for 2026.
        let now = Timestamp::from_unix_ns(NOW);
        assert_eq!(now.to_unix_ns(0), NOW);
    }

    #[test]
    fn request_layout() {
        let n = nonce(NOW, 0xDEADBEEF);
        assert_eq!(n.frac, 0xDEADBEEF);
        let p = request(n);
        assert_eq!(p[0], 0x23); // LI 0, version 4, mode 3
        assert_eq!(&p[40..44], &n.secs.to_be_bytes());
        assert_eq!(&p[44..48], &0xDEADBEEFu32.to_be_bytes());
        assert!(p[1..40].iter().all(|&b| b == 0));
    }

    #[test]
    fn offset_and_delay_from_the_four_times() {
        // The server is 2 s ahead; 30 ms each way; it answers 1 ms after receiving.
        let t1 = NOW;
        let t2 = NOW + 2 * NS + 30_000_000;
        let t3 = t2 + 1_000_000;
        let t4 = NOW + 61_000_000;
        let n = nonce(t1, 7);
        let reply = parse_reply(&answer(n, 2, Timestamp::from_unix_ns(t2), Timestamp::from_unix_ns(t3)), n).unwrap();
        let s = sample(&reply, t1, t4).unwrap();
        assert!((s.offset_ns - 2 * NS).abs() < 10, "offset {}", s.offset_ns);
        assert!((s.delay_ns - 60_000_000).abs() < 10, "delay {}", s.delay_ns);
    }

    #[test]
    fn a_reply_that_does_not_echo_the_nonce_is_refused() {
        let n = nonce(NOW, 1);
        let other = nonce(NOW, 2);
        let t = Timestamp::from_unix_ns(NOW);
        assert_eq!(parse_reply(&answer(other, 2, t, t), n), Err(Error::WrongOrigin));
        assert_eq!(parse_reply(&answer(Timestamp::ZERO, 2, t, t), n), Err(Error::WrongOrigin));
    }

    #[test]
    fn malformed_and_unfriendly_replies() {
        let n = nonce(NOW, 1);
        let t = Timestamp::from_unix_ns(NOW);
        let good = answer(n, 2, t, t);
        assert!(parse_reply(&good, n).is_ok());
        assert_eq!(parse_reply(&good[..47], n), Err(Error::Short));
        let mut p = good;
        p[0] = (4 << 3) | 3; // a client packet echoed back
        assert_eq!(parse_reply(&p, n), Err(Error::NotServerReply));
        p[0] = (2 << 3) | 4; // version 2
        assert_eq!(parse_reply(&p, n), Err(Error::NotServerReply));
        let mut p = good;
        p[0] |= 3 << 6; // leap indicator "alarm"
        assert_eq!(parse_reply(&p, n), Err(Error::Unsynchronised));
        let mut p = good;
        p[1] = 16;
        assert_eq!(parse_reply(&p, n), Err(Error::BadStratum(16)));
        let mut p = good;
        p[1] = 0;
        p[12..16].copy_from_slice(b"RATE");
        assert_eq!(parse_reply(&p, n), Err(Error::Kiss(*b"RATE")));
        assert_eq!(parse_reply(&answer(n, 2, t, Timestamp::ZERO), n), Err(Error::NoTime));
    }

    #[test]
    fn an_unset_clock_still_reads_the_servers_date_right() {
        // The client believes it is 1970; the server is in 2026. T1/T4 are around "1970".
        let (t1, t4) = (5 * NS, 5 * NS + 40_000_000);
        let (t2, t3) = (NOW, NOW + 1_000_000);
        let n = nonce(t1, 9);
        let reply = parse_reply(&answer(n, 2, Timestamp::from_unix_ns(t2), Timestamp::from_unix_ns(t3)), n).unwrap();
        let s = sample(&reply, t1, t4).unwrap();
        assert!((s.offset_ns - (NOW - 5 * NS - 19_500_000)).abs() < 1000, "{}", s.offset_ns);
    }

    #[test]
    fn implausible_round_trips_are_refused() {
        let n = nonce(NOW, 1);
        let t = Timestamp::from_unix_ns(NOW);
        let reply = parse_reply(&answer(n, 2, t, t), n).unwrap();
        // 10 s round trip.
        assert_eq!(sample(&reply, NOW, NOW + 10 * NS), Err(Error::BadDelay));
        // The answer "arrived before it was sent" by a second.
        assert_eq!(sample(&reply, NOW, NOW - NS), Err(Error::BadDelay));
    }

    #[test]
    fn decisions() {
        let tol = 50_000_000; // 50 ms
        let lim = 3600 * NS;
        let now = Some(1_797_000_000);
        assert_eq!(decide(10_000_000, now, false, tol, lim), Action::Keep);
        assert_eq!(decide(-2 * NS, now, false, tol, lim), Action::Step(-2 * NS));
        assert_eq!(decide(2 * 3600 * NS, now, false, tol, lim), Action::Refuse);
        assert_eq!(decide(2 * 3600 * NS, now, true, tol, lim), Action::Step(2 * 3600 * NS));
        // An unset clock (1970, or no RTC at all) takes anything.
        let years = 56 * 365 * 86400 * NS;
        assert_eq!(decide(years, Some(120), false, tol, lim), Action::Step(years));
        assert_eq!(decide(years, None, false, tol, lim), Action::Step(years));
    }
}
