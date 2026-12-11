#![cfg_attr(not(test), no_std)]
//! The parts of an HTTP/1.1 client that are pure logic, for `curl`: URLs and redirect targets,
//! response heads, how a body ends, and the chunked transfer coding (RFC 9110, 9112, 3986).

extern crate alloc;
use alloc::{format, string::String, vec::Vec};

/// A response head longer than this is refused.
pub const MAX_HEAD: usize = 64 * 1024;
/// A line inside a chunked body (a size, or a trailer field) longer than this is refused.
const MAX_LINE: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// `https`: the connection is TLS (default port 443).
    pub tls: bool,
    /// Host name or IPv4 address.
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    /// A scheme other than `http` or `https`.
    Scheme(String),
    Malformed(&'static str),
}

impl core::fmt::Display for UrlError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            UrlError::Scheme(s) => write!(f, "protocol \"{s}\" is not supported (only http and https)"),
            UrlError::Malformed(why) => write!(f, "malformed URL: {why}"),
        }
    }
}

/// Split off a leading `scheme://`.
fn scheme(text: &str) -> Option<(&str, &str)> {
    let (s, rest) = text.split_once("://")?;
    let valid = s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b));
    valid.then_some((s, rest))
}

/// Nothing that could end a line or a field of the request.
fn plain(s: &str) -> bool {
    !s.bytes().any(|b| b <= b' ' || b == 0x7f)
}

impl Url {
    /// `[http[s]://]host[:port][/path][?query]`; a fragment is dropped.
    pub fn parse(text: &str) -> Result<Url, UrlError> {
        let (tls, rest) = match scheme(text) {
            Some((s, rest)) if s.eq_ignore_ascii_case("http") => (false, rest),
            Some((s, rest)) if s.eq_ignore_ascii_case("https") => (true, rest),
            Some((s, _)) => return Err(UrlError::Scheme(s.into())),
            None => (false, text),
        };
        let default_port = if tls { 443 } else { 80 };
        let rest = rest.split('#').next().unwrap_or("");
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        if authority.contains('@') {
            return Err(UrlError::Malformed("user names in URLs are not supported"));
        }
        if authority.starts_with('[') {
            return Err(UrlError::Malformed("IPv6 addresses are not supported"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, "")) => (h, default_port),
            Some((h, p)) => (h, p.parse().ok().filter(|&p| p != 0 && p != u16::MAX).ok_or(UrlError::Malformed("bad port number"))?),
            None => (authority, default_port),
        };
        if host.is_empty() {
            return Err(UrlError::Malformed("no host name"));
        }
        let path = if path.starts_with('/') { path.into() } else { format!("/{path}") };
        if !plain(host) || host.contains(':') || !plain(&path) {
            return Err(UrlError::Malformed("spaces or control characters"));
        }
        Ok(Url { tls, host: host.into(), port, path })
    }

    /// The scheme's name.
    pub fn scheme(&self) -> &'static str {
        if self.tls { "https" } else { "http" }
    }

    /// The value of the `Host` header: the port only when it is not the usual one.
    pub fn authority(&self) -> String {
        if self.port == if self.tls { 443 } else { 80 } { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }

    /// Where a `Location` header of an answer to this URL points.
    pub fn join(&self, location: &str) -> Result<Url, UrlError> {
        if scheme(location).is_some() {
            return Url::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            // Same scheme as the page that sent us here.
            return Url::parse(&format!("{}://{rest}", self.scheme()));
        }
        let location = location.split('#').next().unwrap_or("");
        let base = self.path.split('?').next().unwrap_or("/");
        let path = match location.chars().next() {
            None => self.path.clone(),
            Some('/') => remove_dots(location),
            Some('?') => format!("{base}{location}"),
            Some(_) => {
                let directory = &base[..base.rfind('/').map_or(0, |i| i + 1)];
                remove_dots(&format!("{directory}{location}"))
            }
        };
        if !plain(&path) {
            return Err(UrlError::Malformed("spaces or control characters"));
        }
        Ok(Url { tls: self.tls, host: self.host.clone(), port: self.port, path })
    }
}

/// Resolve `.` and `..` in an absolute path (the query is left as it is).
fn remove_dots(path: &str) -> String {
    let (path, query) = path.split_at(path.find('?').unwrap_or(path.len()));
    let mut out: Vec<&str> = Vec::new();
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(segment) = segments.next() {
        match segment {
            "." | ".." => {
                if segment == ".." {
                    out.pop();
                }
                // `a/b/..` is the directory `a/`.
                if segments.peek().is_none() {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    format!("/{}{query}", out.join("/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    /// The status line and header lines as received, without line ends.
    pub lines: Vec<String>,
    /// Header names and values.
    pub headers: Vec<(String, String)>,
}

impl Head {
    /// The first header called `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadResponse(pub &'static str);

/// The response head at the start of `data` and how many bytes it takes, or `None` if more is
/// needed.
pub fn parse_head(data: &[u8]) -> Result<Option<(Head, usize)>, BadResponse> {
    let start = b"HTTP/";
    if data[..data.len().min(5)] != start[..data.len().min(5)] {
        return Err(BadResponse("not an HTTP response"));
    }
    let mut lines = Vec::new();
    let mut at = 0;
    loop {
        let Some(n) = data[at..].iter().position(|&b| b == b'\n') else {
            return if data.len() > MAX_HEAD { Err(BadResponse("response head too long")) } else { Ok(None) };
        };
        let line = &data[at..at + n];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        at += n + 1;
        if at > MAX_HEAD {
            return Err(BadResponse("response head too long"));
        }
        if line.is_empty() {
            break;
        }
        lines.push(String::from_utf8_lossy(line).into_owned());
    }
    let status = lines
        .first()
        .and_then(|l| l.split(' ').nth(1))
        .filter(|s| s.len() == 3)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(BadResponse("bad status line"))?;
    let headers = lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(n, v)| (n.trim().into(), v.trim().into())).collect();
    Ok(Some((Head { status, lines, headers }, at)))
}

/// Where the body of a response ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// There is none.
    Empty,
    Length(u64),
    Chunked,
    /// When the server closes the connection.
    Close,
}

pub fn framing(head_request: bool, head: &Head) -> Result<Framing, BadResponse> {
    if head_request || head.status < 200 || head.status == 204 || head.status == 304 {
        return Ok(Framing::Empty);
    }
    if let Some(coding) = head.header("transfer-encoding") {
        let last = coding.rsplit(',').next().unwrap_or("").trim();
        return Ok(if last.eq_ignore_ascii_case("chunked") { Framing::Chunked } else { Framing::Close });
    }
    let mut length = None;
    for (_, value) in head.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("content-length")) {
        let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        let n = value.parse::<u64>().ok().filter(|_| digits).ok_or(BadResponse("bad Content-Length"))?;
        if length.replace(n).is_some_and(|before| before != n) {
            return Err(BadResponse("two different Content-Length headers"));
        }
    }
    Ok(length.map_or(Framing::Close, Framing::Length))
}

#[derive(Default)]
enum Chunk {
    #[default]
    Size,
    Data(u64),
    /// The line end after a chunk's data.
    End,
    Trailer,
    Done,
}

/// Decoder of the chunked transfer coding.
#[derive(Default)]
pub struct Chunked {
    state: Chunk,
    line: Vec<u8>,
}

impl Chunked {
    pub fn done(&self) -> bool {
        matches!(self.state, Chunk::Done)
    }

    /// Decode what has arrived, appending the body's bytes to `out`.
    pub fn feed(&mut self, mut data: &[u8], out: &mut Vec<u8>) -> Result<(), BadResponse> {
        while !data.is_empty() && !self.done() {
            if let Chunk::Data(left) = self.state {
                let n = left.min(data.len() as u64) as usize;
                out.extend_from_slice(&data[..n]);
                data = &data[n..];
                self.state = if left == n as u64 { Chunk::End } else { Chunk::Data(left - n as u64) };
                continue;
            }
            let (b, rest) = (data[0], &data[1..]);
            data = rest;
            if b != b'\n' {
                if self.line.len() >= MAX_LINE {
                    return Err(BadResponse("chunk line too long"));
                }
                self.line.push(b);
                continue;
            }
            let line = core::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            self.state = match self.state {
                Chunk::Size => {
                    // Extensions after `;` are ignored.
                    let digits = line.split(|&b| b == b';').next().unwrap_or(&[]).trim_ascii();
                    let size = core::str::from_utf8(digits)
                        .ok()
                        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .and_then(|s| u64::from_str_radix(s, 16).ok())
                        .ok_or(BadResponse("bad chunk size"))?;
                    if size == 0 { Chunk::Trailer } else { Chunk::Data(size) }
                }
                Chunk::End if line.is_empty() => Chunk::Size,
                Chunk::End => return Err(BadResponse("chunk longer than its size")),
                Chunk::Trailer if line.is_empty() => Chunk::Done,
                Chunk::Trailer => Chunk::Trailer,
                Chunk::Data(_) | Chunk::Done => unreachable!(),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(host: &str, port: u16, path: &str) -> Url {
        Url { tls: false, host: host.into(), port, path: path.into() }
    }

    fn secure(host: &str, port: u16, path: &str) -> Url {
        Url { tls: true, ..url(host, port, path) }
    }

    #[test]
    fn urls() {
        assert_eq!(Url::parse("example.com"), Ok(url("example.com", 80, "/")));
        assert_eq!(Url::parse("HTTP://10.0.2.2:8000/a/b?c=d#e"), Ok(url("10.0.2.2", 8000, "/a/b?c=d")));
        assert_eq!(Url::parse("host?q=1"), Ok(url("host", 80, "/?q=1")));
        assert_eq!(Url::parse("host:/x"), Ok(url("host", 80, "/x")));
        assert_eq!(Url::parse("host/redirect?to=http://other/"), Ok(url("host", 80, "/redirect?to=http://other/")));
        assert_eq!(Url::parse("https://example.com"), Ok(secure("example.com", 443, "/")));
        assert_eq!(Url::parse("HTTPS://h:8443/x?y#z"), Ok(secure("h", 8443, "/x?y")));
        assert_eq!(Url::parse("https://h:/"), Ok(secure("h", 443, "/")));
        assert_eq!(Url::parse("ftp://example.com"), Err(UrlError::Scheme("ftp".into())));
        for bad in ["", "http://", "http:///x", "a:0", "a:70000", "a:b", "u@host", "[::1]/", "a b", "a/b c", "a/\r\nX: y"] {
            assert!(matches!(Url::parse(bad), Err(UrlError::Malformed(_))), "{bad:?}");
        }
        assert_eq!(url("h", 80, "/").authority(), "h");
        assert_eq!(url("h", 8080, "/").authority(), "h:8080");
        // The port is left out only when it is the scheme's own.
        assert_eq!(secure("h", 443, "/").authority(), "h");
        assert_eq!(secure("h", 80, "/").authority(), "h:80");
        assert_eq!(url("h", 443, "/").authority(), "h:443");
    }

    #[test]
    fn redirect_targets() {
        let base = url("h", 8000, "/a/b/c?x=1");
        for (location, path) in [
            ("d", "/a/b/d"),
            ("/d/e", "/d/e"),
            ("../d", "/a/d"),
            ("./", "/a/b/"),
            ("..", "/a/"),
            ("../../../..", "/"),
            ("?y=2", "/a/b/c?y=2"),
            ("d?u=a/../b", "/a/b/d?u=a/../b"),
            ("", "/a/b/c?x=1"),
            ("#top", "/a/b/c?x=1"),
        ] {
            assert_eq!(base.join(location), Ok(url("h", 8000, path)), "{location:?}");
        }
        assert_eq!(base.join("http://other/z"), Ok(url("other", 80, "/z")));
        assert_eq!(base.join("//other:81/z"), Ok(url("other", 81, "/z")));
        assert_eq!(base.join("https://other/"), Ok(secure("other", 443, "/")));
        assert_eq!(base.join("ftp://other/"), Err(UrlError::Scheme("ftp".into())));
        // Relative references and `//host` keep the scheme of the page.
        let secure_base = secure("h", 8443, "/a/b");
        assert_eq!(secure_base.join("c"), Ok(secure("h", 8443, "/a/c")));
        assert_eq!(secure_base.join("//other/z"), Ok(secure("other", 443, "/z")));
        assert_eq!(base.join("//other/z"), Ok(url("other", 80, "/z")));
        assert!(base.join("/a b").is_err());
    }

    #[test]
    fn heads() {
        let text = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Empty:\r\n\r\nbody";
        let (head, n) = parse_head(text).unwrap().unwrap();
        assert_eq!((head.status, &text[n..]), (200, &b"body"[..]));
        assert_eq!(head.header("content-type"), Some("text/plain"));
        assert_eq!(head.header("x-empty"), Some(""));
        assert_eq!(head.lines[0], "HTTP/1.1 200 OK");
        for cut in 0..n {
            assert_eq!(parse_head(&text[..cut]), Ok(None), "{cut}");
        }
        // Bare line feeds and a status line without a reason.
        assert_eq!(parse_head(b"HTTP/1.0 404\n\n").unwrap().unwrap().0.status, 404);
        assert!(parse_head(b"SSH-2.0-x\r\n").is_err());
        assert!(parse_head(b"HTTP/1.1 OK\r\n\r\n").is_err());
        let mut long = b"HTTP/1.1 200 OK\r\n".to_vec();
        long.resize(MAX_HEAD + 100, b'a');
        assert!(parse_head(&long).is_err());
    }

    #[test]
    fn body_framing() {
        let head = |text: &str| parse_head(format!("HTTP/1.1 {text}\r\n\r\n").as_bytes()).unwrap().unwrap().0;
        let of = |text: &str| framing(false, &head(text));
        assert_eq!(of("200 OK"), Ok(Framing::Close));
        assert_eq!(of("200 OK\r\nContent-Length: 12"), Ok(Framing::Length(12)));
        assert_eq!(of("200 OK\r\nContent-Length: 12\r\ncontent-length: 12"), Ok(Framing::Length(12)));
        assert_eq!(of("200 OK\r\nTransfer-Encoding: gzip, Chunked\r\nContent-Length: 12"), Ok(Framing::Chunked));
        assert_eq!(of("200 OK\r\nTransfer-Encoding: gzip"), Ok(Framing::Close));
        for empty in ["101 Switching Protocols", "204 No Content", "304 Not Modified"] {
            assert_eq!(of(empty), Ok(Framing::Empty));
        }
        assert_eq!(framing(true, &head("200 OK\r\nContent-Length: 12")), Ok(Framing::Empty));
        for bad in ["-1", "+1", "1 2", "", "99999999999999999999999"] {
            assert!(of(&format!("200 OK\r\nContent-Length: {bad}")).is_err(), "{bad:?}");
        }
        assert!(of("200 OK\r\nContent-Length: 1\r\nContent-Length: 2").is_err());
    }

    #[test]
    fn chunked_bodies() {
        let wire = b"4\r\nWiki\r\n6;name=value\r\npedia \r\nC\r\nin \r\nchunks.\r\n0\r\nTrailer: x\r\n\r\nafter";
        let want = b"Wikipedia in \r\nchunks.";
        // Whole, and split at every pair of places.
        for step in 1..wire.len() {
            let (mut d, mut out) = (Chunked::default(), Vec::new());
            for piece in wire.chunks(step) {
                d.feed(piece, &mut out).unwrap();
            }
            assert!(d.done(), "{step}");
            assert_eq!(out, want, "{step}");
        }
        let (mut d, mut out) = (Chunked::default(), Vec::new());
        d.feed(b"3\r\nabc\r\n0\r\n", &mut out).unwrap();
        assert!(!d.done());
        for bad in [&b"x\r\n"[..], b"\r\n", b"-1\r\n", b"2\r\nabc\r\n", b"10000000000000000\r\n"] {
            assert!(Chunked::default().feed(bad, &mut Vec::new()).is_err(), "{bad:?}");
        }
        assert!(Chunked::default().feed(&[b'1'; MAX_LINE + 1], &mut Vec::new()).is_err());
    }
}
