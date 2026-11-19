//! ustar (tar) archives: the iterator the kernel reads the initramfs with, and (feature `alloc`)
//! the writer xtask packs it with, so building an image needs no host `tar`.
#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symbolic link; `Entry::data` is its target.
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    /// Path with any leading `./` and trailing `/` removed (may be empty for the root).
    pub path: &'a str,
    pub kind: Kind,
    pub mode: u32,
    pub data: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    BadChecksum,
    BadNumber,
    BadName,
}

pub struct Archive<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Archive<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Archive { data, pos: 0 }
    }
}

fn field(h: &[u8], start: usize, len: usize) -> &[u8] {
    let f = &h[start..start + len];
    let end = f.iter().position(|&b| b == 0).unwrap_or(len);
    &f[..end]
}

fn octal(f: &[u8]) -> Result<u64, Error> {
    let mut v = 0u64;
    let mut seen = false;
    for &b in f {
        match b {
            b'0'..=b'7' => {
                v = v.checked_mul(8).ok_or(Error::BadNumber)? + (b - b'0') as u64;
                seen = true;
            }
            b' ' if !seen => {}
            b' ' | 0 => break,
            _ => return Err(Error::BadNumber),
        }
    }
    Ok(v)
}

impl<'a> Iterator for Archive<'a> {
    type Item = Result<Entry<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let rest = self.data.get(self.pos..)?;
        if rest.len() < 512 {
            return None;
        }
        let h = &rest[..512];
        if h.iter().all(|&b| b == 0) {
            return None; // end-of-archive marker
        }
        let r = (|| {
            let stored = octal(&h[148..156])?;
            let sum: u64 = h.iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u64 }).sum();
            if sum != stored {
                return Err(Error::BadChecksum);
            }
            let size = octal(&h[124..136])? as usize;
            let mode = octal(&h[100..108])? as u32;
            let name = core::str::from_utf8(field(h, 0, 100)).map_err(|_| Error::BadName)?;
            let prefix = core::str::from_utf8(field(h, 345, 155)).map_err(|_| Error::BadName)?;
            let kind = match h[156] {
                b'0' | 0 => Kind::File,
                b'5' => Kind::Dir,
                b'2' => Kind::Symlink,
                _ => Kind::Other,
            };
            let body_start = 512;
            let body_end = body_start + size;
            if body_end > rest.len() {
                return Err(Error::Truncated);
            }
            let data = if kind == Kind::Symlink { field(h, 157, 100) } else { &rest[body_start..body_end] };
            self.pos += body_start + size.div_ceil(512) * 512;
            // `prefix/name` is only representable without allocation if prefix is empty;
            // the initramfs builder keeps paths under 100 bytes.
            let path = if prefix.is_empty() { name } else { return Err(Error::BadName) };
            let path = path.trim_start_matches("./").trim_end_matches('/');
            let path = if path == "." { "" } else { path };
            Ok(Entry { path, kind, mode, data })
        })();
        if r.is_err() {
            self.pos = self.data.len(); // stop after an error
        }
        Some(r)
    }
}

/// Writes a ustar archive in memory. Entries are written in the order given; ownership is root,
/// the modification time is 0 (images are reproducible). Paths must be relative and shorter than
/// 100 bytes (the reader does not support the `prefix` field).
#[cfg(feature = "alloc")]
#[derive(Default)]
pub struct Builder {
    out: alloc::vec::Vec<u8>,
}

#[cfg(feature = "alloc")]
impl Builder {
    pub fn new() -> Builder {
        Builder::default()
    }

    fn header(&mut self, path: &str, typ: u8, mode: u32, size: usize) -> Result<(), Error> {
        self.header_link(path, typ, mode, size, "")
    }

    fn header_link(&mut self, path: &str, typ: u8, mode: u32, size: usize, link: &str) -> Result<(), Error> {
        if path.is_empty() || path.len() >= 100 || path.starts_with('/') || link.len() >= 100 {
            return Err(Error::BadName);
        }
        let mut h = [0u8; 512];
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        let put = |h: &mut [u8; 512], at: usize, width: usize, v: u64| {
            // `width - 1` octal digits and a NUL.
            let mut n = v;
            for i in (0..width - 1).rev() {
                h[at + i] = b'0' + (n & 7) as u8;
                n >>= 3;
            }
        };
        h[..path.len()].copy_from_slice(path.as_bytes());
        put(&mut h, 100, 8, (mode & 0o7777) as u64);
        put(&mut h, 108, 8, 0); // uid
        put(&mut h, 116, 8, 0); // gid
        if size as u64 >= 1 << 33 {
            return Err(Error::BadNumber);
        }
        put(&mut h, 124, 12, size as u64);
        put(&mut h, 136, 12, 0); // mtime
        h[156] = typ;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[265..269].copy_from_slice(b"root");
        h[297..301].copy_from_slice(b"root");
        h[148..156].fill(b' ');
        let sum: u64 = h.iter().map(|&b| b as u64).sum();
        put(&mut h, 148, 7, sum);
        h[155] = b' ';
        self.out.extend_from_slice(&h);
        Ok(())
    }

    /// A directory entry (`path` without a trailing slash).
    pub fn dir(&mut self, path: &str, mode: u32) -> Result<(), Error> {
        self.header(&alloc::format!("{path}/"), b'5', mode, 0)
    }

    /// A regular file.
    pub fn file(&mut self, path: &str, mode: u32, data: &[u8]) -> Result<(), Error> {
        self.header(path, b'0', mode, data.len())?;
        self.out.extend_from_slice(data);
        self.out.resize(self.out.len().div_ceil(512) * 512, 0);
        Ok(())
    }

    /// A symbolic link `path` -> `target` (shorter than 100 bytes).
    pub fn symlink(&mut self, path: &str, target: &str) -> Result<(), Error> {
        if target.is_empty() {
            return Err(Error::BadName);
        }
        self.header_link(path, b'2', 0o777, 0, target)
    }

    /// The archive, with its end marker (two zero blocks).
    pub fn finish(mut self) -> alloc::vec::Vec<u8> {
        self.out.resize(self.out.len() + 1024, 0);
        self.out
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn header(name: &str, typ: u8, size: usize) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000755");
        let sz = std::format!("{size:011o}");
        h[124..135].copy_from_slice(sz.as_bytes());
        h[156] = typ;
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].fill(b' ');
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        let s = std::format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(s.as_bytes());
        h
    }

    fn archive(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut v = Vec::new();
        for (n, t, d) in entries {
            v.extend_from_slice(&header(n, *t, d.len()));
            v.extend_from_slice(d);
            v.resize(v.len().div_ceil(512) * 512, 0);
        }
        v.resize(v.len() + 1024, 0);
        v
    }

    #[test]
    fn iterates_files_and_dirs() {
        let a = archive(&[("./", b'5', b""), ("./bin/", b'5', b""), ("./bin/hello", b'0', b"hi there"), ("etc/motd", b'0', &[7u8; 600])]);
        let e: Vec<_> = Archive::new(&a).collect::<Result<_, _>>().unwrap();
        assert_eq!(e.len(), 4);
        assert_eq!((e[0].path, e[0].kind), ("", Kind::Dir));
        assert_eq!((e[1].path, e[1].kind), ("bin", Kind::Dir));
        assert_eq!((e[2].path, e[2].data), ("bin/hello", &b"hi there"[..]));
        assert_eq!(e[3].data.len(), 600);
        assert_eq!(e[2].mode, 0o755);
    }

    #[test]
    fn detects_corruption() {
        let mut a = archive(&[("f", b'0', b"x")]);
        a[3] ^= 0xff;
        assert_eq!(Archive::new(&a).next().unwrap().err(), Some(Error::BadChecksum));
    }

    #[test]
    fn detects_truncation() {
        let a = archive(&[("f", b'0', &[1u8; 2000])]);
        assert_eq!(Archive::new(&a[..1000]).next().unwrap().err(), Some(Error::Truncated));
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn builder_output_reads_back() {
        let mut b = Builder::new();
        b.dir("bin", 0o755).unwrap();
        b.file("bin/hello", 0o755, b"hi there").unwrap();
        b.file("etc/motd", 0o644, &[7u8; 600]).unwrap();
        b.symlink("bin/ls", "box").unwrap();
        assert_eq!(b.dir(&"x".repeat(100), 0o755), Err(Error::BadName));
        assert_eq!(b.file("/abs", 0o644, b""), Err(Error::BadName));
        let a = b.finish();
        assert_eq!(a.len() % 512, 0);
        let e: Vec<_> = Archive::new(&a).collect::<Result<_, _>>().unwrap();
        assert_eq!(e.len(), 4);
        assert_eq!((e[3].path, e[3].kind, e[3].data), ("bin/ls", Kind::Symlink, &b"box"[..]));
        assert_eq!((e[0].path, e[0].kind, e[0].mode), ("bin", Kind::Dir, 0o755));
        assert_eq!((e[1].path, e[1].data, e[1].mode), ("bin/hello", &b"hi there"[..], 0o755));
        assert_eq!((e[2].path, e[2].data.len(), e[2].mode), ("etc/motd", 600, 0o644));
    }

    #[test]
    fn empty_archive() {
        assert!(Archive::new(&[0u8; 1024]).next().is_none());
        assert!(Archive::new(&[]).next().is_none());
    }
}
