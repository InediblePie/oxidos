//! The data types of RFC 4251 section 5: byte, boolean, uint32, string, mpint, name-list.

use crate::Error;

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }

    pub fn byte(&mut self, b: u8) -> &mut Self {
        self.buf.push(b);
        self
    }

    pub fn boolean(&mut self, b: bool) -> &mut Self {
        self.byte(b as u8)
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn raw(&mut self, data: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(data);
        self
    }

    pub fn string(&mut self, data: &[u8]) -> &mut Self {
        self.u32(data.len() as u32).raw(data)
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.string(s.as_bytes())
    }

    /// A non-negative integer from its big-endian bytes (leading zeros dropped, a zero byte put
    /// in front when the top bit is set so that it does not read as negative).
    pub fn mpint(&mut self, be: &[u8]) -> &mut Self {
        let start = be.iter().position(|&b| b != 0).unwrap_or(be.len());
        let digits = &be[start..];
        if digits.first().is_some_and(|b| b & 0x80 != 0) {
            self.u32(digits.len() as u32 + 1).byte(0).raw(digits)
        } else {
            self.string(digits)
        }
    }

    pub fn name_list(&mut self, names: &[&str]) -> &mut Self {
        self.string(names.join(",").as_bytes())
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub fn byte(&mut self) -> Result<u8, Error> {
        let b = *self.data.get(self.pos).ok_or(Error::Malformed)?;
        self.pos += 1;
        Ok(b)
    }

    pub fn boolean(&mut self) -> Result<bool, Error> {
        Ok(self.byte()? != 0)
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        let b = self.data.get(self.pos..self.pos + 4).ok_or(Error::Malformed)?;
        self.pos += 4;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn raw(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).ok_or(Error::Malformed)?;
        let b = self.data.get(self.pos..end).ok_or(Error::Malformed)?;
        self.pos = end;
        Ok(b)
    }

    pub fn string(&mut self) -> Result<&'a [u8], Error> {
        let n = self.u32()? as usize;
        self.raw(n)
    }

    pub fn str(&mut self) -> Result<&'a str, Error> {
        core::str::from_utf8(self.string()?).map_err(|_| Error::Malformed)
    }

    pub fn name_list(&mut self) -> Result<Vec<&'a str>, Error> {
        let s = self.str()?;
        Ok(if s.is_empty() { Vec::new() } else { s.split(',').collect() })
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpint_follows_rfc_4251_examples() {
        let enc = |be: &[u8]| {
            let mut w = Writer::new();
            w.mpint(be);
            w.finish()
        };
        assert_eq!(enc(&[]), [0, 0, 0, 0]);
        assert_eq!(enc(&[0, 0, 0]), [0, 0, 0, 0]);
        assert_eq!(enc(&[0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7]), [0, 0, 0, 8, 0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7]);
        assert_eq!(enc(&[0x80]), [0, 0, 0, 2, 0, 0x80]);
        assert_eq!(enc(&[0, 0, 0x80, 1]), [0, 0, 0, 3, 0, 0x80, 1]);
    }

    #[test]
    fn round_trip() {
        let mut w = Writer::new();
        w.byte(7).boolean(true).u32(0xdeadbeef).str("héllo").name_list(&["a", "b"]).name_list(&[]).string(b"\x00\x01");
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        assert_eq!((r.byte(), r.boolean(), r.u32()), (Ok(7), Ok(true), Ok(0xdeadbeef)));
        assert_eq!(r.str(), Ok("héllo"));
        assert_eq!(r.name_list(), Ok(vec!["a", "b"]));
        assert_eq!(r.name_list(), Ok(vec![]));
        assert_eq!(r.string(), Ok(&b"\x00\x01"[..]));
        assert!(r.is_empty());
        assert_eq!(r.byte(), Err(Error::Malformed));
    }

    #[test]
    fn truncated_and_oversized_fields_are_errors() {
        assert_eq!(Reader::new(&[0, 0, 0, 5, 1, 2]).string(), Err(Error::Malformed));
        assert_eq!(Reader::new(&[0xff, 0xff, 0xff, 0xff]).string(), Err(Error::Malformed));
        assert_eq!(Reader::new(&[0, 0, 0, 2, 0xff, 0xfe]).str(), Err(Error::Malformed));
        assert_eq!(Reader::new(&[1, 2]).u32(), Err(Error::Malformed));
    }
}
