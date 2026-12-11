#![cfg_attr(not(test), no_std)]
//! The part of DNS a stub resolver needs: build an `A` query, read the answer, and parse
//! `/etc/resolv.conf` and `/etc/hosts` (ADR 0019).
//!
//! No allocation: this file is also copied into std (`sys/pal/rustos/dns.rs`), cut at the tests.

#[cfg(test)]
extern crate std;

pub const PORT: u16 = 53;
/// Addresses kept from one answer.
pub const MAX_ADDRS: usize = 16;
/// A query or response without extensions fits in this.
pub const MAX_PACKET: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The name is empty, too long or has an empty label.
    BadName,
    /// Not the response to this query (wrong id, or not a response).
    NotOurs,
    /// The server says the name does not exist.
    NoSuchName,
    /// The server could not answer (its response code).
    ServerFailure(u8),
    Malformed,
}

/// Write the query for the `A` records of `name`; returns its length.
pub fn build_query(id: u16, name: &str, out: &mut [u8; MAX_PACKET]) -> Result<usize, Error> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return Err(Error::BadName);
    }
    out.fill(0);
    out[..2].copy_from_slice(&id.to_be_bytes());
    out[2] = 0x01; // recursion desired
    out[5] = 1; // one question
    let mut at = 12;
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(Error::BadName);
        }
        out[at] = label.len() as u8;
        out[at + 1..at + 1 + label.len()].copy_from_slice(label.as_bytes());
        at += 1 + label.len();
    }
    out[at] = 0;
    out[at + 2] = 1; // type A
    out[at + 4] = 1; // class IN
    Ok(at + 5)
}

/// The offset after the (possibly compressed) name at `at`.
fn skip_name(msg: &[u8], mut at: usize) -> Result<usize, Error> {
    loop {
        let len = *msg.get(at).ok_or(Error::Malformed)? as usize;
        match len & 0xC0 {
            0 if len == 0 => return Ok(at + 1),
            0 => at += 1 + len,
            0xC0 => return if at + 2 <= msg.len() { Ok(at + 2) } else { Err(Error::Malformed) },
            _ => return Err(Error::Malformed),
        }
    }
}

fn be16(msg: &[u8], at: usize) -> Result<u16, Error> {
    msg.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or(Error::Malformed)
}

/// Read the addresses out of the response to the query `query` (as built by [`build_query`]).
/// `Ok(0)` means the name exists but has no IPv4 address.
pub fn parse_response(msg: &[u8], query: &[u8], out: &mut [[u8; 4]; MAX_ADDRS]) -> Result<usize, Error> {
    if msg.len() < 12 || query.len() < 12 || msg[..2] != query[..2] || msg[2] & 0x80 == 0 {
        return Err(Error::NotOurs);
    }
    // The question must be the one asked (names compare without case).
    let question = &query[12..];
    match msg.get(12..12 + question.len()) {
        Some(q) if be16(msg, 4)? == 1 && q.eq_ignore_ascii_case(question) => {}
        _ => return Err(Error::NotOurs),
    }
    match msg[3] & 0x0F {
        0 => {}
        3 => return Err(Error::NoSuchName),
        code => return Err(Error::ServerFailure(code)),
    }
    let answers = be16(msg, 6)?;
    let mut at = 12 + question.len();
    let mut n = 0;
    for _ in 0..answers {
        at = skip_name(msg, at)?;
        let (kind, class, len) = (be16(msg, at)?, be16(msg, at + 2)?, be16(msg, at + 8)? as usize);
        let data = msg.get(at + 10..at + 10 + len).ok_or(Error::Malformed)?;
        // Aliases (CNAME) need no special handling: a recursive server puts the addresses of
        // the target in the same answer section.
        if kind == 1 && class == 1 && len == 4 && n < MAX_ADDRS {
            out[n] = [data[0], data[1], data[2], data[3]];
            n += 1;
        }
        at += 10 + len;
    }
    Ok(n)
}

pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for b in &mut out {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *b = p.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(['#', ';']).next().unwrap_or("").split_ascii_whitespace()
}

/// The `n`th `nameserver` of a `resolv.conf`.
pub fn resolv_server(text: &str, n: usize) -> Option<[u8; 4]> {
    text.lines()
        .filter_map(|l| {
            let mut w = words(l);
            if w.next()? != "nameserver" {
                return None;
            }
            parse_ipv4(w.next()?)
        })
        .nth(n)
}

/// The address a `hosts` file gives `name`.
pub fn hosts_lookup(text: &str, name: &str) -> Option<[u8; 4]> {
    text.lines().find_map(|l| {
        let mut w = words(l);
        let addr = parse_ipv4(w.next()?)?;
        w.any(|n| n.eq_ignore_ascii_case(name)).then_some(addr)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn query(name: &str) -> Vec<u8> {
        let mut q = [0; MAX_PACKET];
        let n = build_query(0xBEEF, name, &mut q).unwrap();
        q[..n].to_vec()
    }

    /// The query turned into a response with `answers` appended.
    fn response(q: &[u8], rcode: u8, answers: &[(u16, &[u8])]) -> Vec<u8> {
        let mut r = q.to_vec();
        r[2] = 0x81;
        r[3] = 0x80 | rcode;
        r[7] = answers.len() as u8;
        for (kind, data) in answers {
            r.extend_from_slice(&[0xC0, 12]);
            r.extend_from_slice(&kind.to_be_bytes());
            r.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
            r.extend_from_slice(&(data.len() as u16).to_be_bytes());
            r.extend_from_slice(data);
        }
        r
    }

    #[test]
    fn query_layout() {
        let q = query("a.example.");
        assert_eq!(&q[..6], &[0xBE, 0xEF, 1, 0, 0, 1]);
        assert_eq!(&q[12..], b"\x01a\x07example\x00\x00\x01\x00\x01");
        let mut buf = [0; MAX_PACKET];
        assert_eq!(build_query(1, "", &mut buf), Err(Error::BadName));
        assert_eq!(build_query(1, "a..b", &mut buf), Err(Error::BadName));
    }

    #[test]
    fn answers_skip_aliases() {
        let q = query("www.example.com");
        let r = response(&q, 0, &[(5, b"\x03cdn\xC0\x10"), (1, &[1, 2, 3, 4]), (28, &[0; 16]), (1, &[5, 6, 7, 8])]);
        let mut out = [[0; 4]; MAX_ADDRS];
        assert_eq!(parse_response(&r, &q, &mut out), Ok(2));
        assert_eq!(&out[..2], &[[1, 2, 3, 4], [5, 6, 7, 8]]);
    }

    #[test]
    fn errors_and_strangers() {
        let q = query("nope.example");
        let mut out = [[0; 4]; MAX_ADDRS];
        assert_eq!(parse_response(&response(&q, 3, &[]), &q, &mut out), Err(Error::NoSuchName));
        assert_eq!(parse_response(&response(&q, 2, &[]), &q, &mut out), Err(Error::ServerFailure(2)));
        assert_eq!(parse_response(&q, &q, &mut out), Err(Error::NotOurs));
        let other = response(&query("else.example"), 0, &[(1, &[9, 9, 9, 9])]);
        assert_eq!(parse_response(&other, &q, &mut out), Err(Error::NotOurs));
        let mut cut = response(&q, 0, &[(1, &[9, 9, 9, 9])]);
        cut.truncate(cut.len() - 2);
        assert_eq!(parse_response(&cut, &q, &mut out), Err(Error::Malformed));
    }

    #[test]
    fn config_files() {
        let conf = "# c\nsearch lan\nnameserver 10.0.2.3 ; main\nnameserver bad\nnameserver 1.1.1.1\n";
        assert_eq!(resolv_server(conf, 0), Some([10, 0, 2, 3]));
        assert_eq!(resolv_server(conf, 1), Some([1, 1, 1, 1]));
        assert_eq!(resolv_server(conf, 2), None);
        let hosts = "127.0.0.1 localhost box # me\n::1 six\n10.0.0.2\tfile.lan\n";
        assert_eq!(hosts_lookup(hosts, "BOX"), Some([127, 0, 0, 1]));
        assert_eq!(hosts_lookup(hosts, "file.lan"), Some([10, 0, 0, 2]));
        assert_eq!(hosts_lookup(hosts, "me"), None);
        assert_eq!(hosts_lookup(hosts, "six"), None);
        assert_eq!(parse_ipv4("1.2.3"), None);
        assert_eq!(parse_ipv4("1.2.3.256"), None);
        assert_eq!(parse_ipv4("+1.2.3.4"), None);
    }
}
