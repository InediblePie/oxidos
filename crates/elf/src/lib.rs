//! Minimal ELF64 (little-endian x86_64) program-header parser: static executables (`ET_EXEC`),
//! position-independent executables and shared objects (`ET_DYN`).
#![no_std]

#[derive(Debug, PartialEq, Eq)]
pub enum ElfError {
    TooShort,
    BadMagic,
    Unsupported(&'static str),
    BadSegment,
}

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub vaddr: u64,
    pub offset: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}

/// Thread-local storage template (`PT_TLS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tls {
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

/// `e_type`: fixed-address executable or position-independent (PIE / shared object).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exec,
    Dyn,
}

pub struct Elf<'a> {
    data: &'a [u8],
    /// Size of the whole file; `data` may be only a prefix of it (see `parse_prefix`).
    file_len: u64,
    pub entry: u64,
    pub kind: Kind,
    pub phoff: usize,
    pub phnum: usize,
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
fn u64_at(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

impl<'a> Elf<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, ElfError> {
        Self::parse_prefix(data, data.len() as u64)
    }

    /// Parse from the first bytes of a file of `file_len` bytes. The program headers and
    /// `PT_INTERP` must lie inside `data`; segment contents are not accessed through `data`
    /// (the loader reads them from the file), so huge programs need not be held in memory.
    pub fn parse_prefix(data: &'a [u8], file_len: u64) -> Result<Self, ElfError> {
        if data.len() < 64 {
            return Err(ElfError::TooShort);
        }
        if &data[..4] != b"\x7fELF" {
            return Err(ElfError::BadMagic);
        }
        if data[4] != 2 {
            return Err(ElfError::Unsupported("not 64-bit"));
        }
        if data[5] != 1 {
            return Err(ElfError::Unsupported("not little-endian"));
        }
        let kind = match u16_at(data, 16) {
            2 => Kind::Exec,
            3 => Kind::Dyn,
            _ => return Err(ElfError::Unsupported("not ET_EXEC or ET_DYN")),
        };
        if u16_at(data, 18) != 62 {
            return Err(ElfError::Unsupported("not x86_64"));
        }
        let phentsize = u16_at(data, 54) as usize;
        if phentsize != 56 {
            return Err(ElfError::Unsupported("unexpected phentsize"));
        }
        let phoff = u64_at(data, 32) as usize;
        let phnum = u16_at(data, 56) as usize;
        let end = phoff.checked_add(phnum * 56).ok_or(ElfError::TooShort)?;
        if end > data.len() {
            return Err(ElfError::TooShort);
        }
        Ok(Elf { data, file_len, entry: u64_at(data, 24), kind, phoff, phnum })
    }

    /// Loadable segments, validated to lie within the file.
    pub fn segments(&self) -> impl Iterator<Item = Result<Segment, ElfError>> + '_ {
        (0..self.phnum).filter_map(move |i| {
            let o = self.phoff + i * 56;
            if u32_at(self.data, o) != 1 {
                return None; // not PT_LOAD
            }
            let seg = Segment {
                flags: u32_at(self.data, o + 4),
                offset: u64_at(self.data, o + 8),
                vaddr: u64_at(self.data, o + 16),
                filesz: u64_at(self.data, o + 32),
                memsz: u64_at(self.data, o + 40),
            };
            let in_file = seg.offset.checked_add(seg.filesz).is_some_and(|e| e <= self.file_len);
            if !in_file || seg.filesz > seg.memsz || seg.vaddr.checked_add(seg.memsz).is_none() {
                return Some(Err(ElfError::BadSegment));
            }
            Some(Ok(seg))
        })
    }

    /// The `PT_TLS` template, if the program has thread-local storage.
    pub fn tls(&self) -> Option<Tls> {
        (0..self.phnum).find_map(|i| {
            let o = self.phoff + i * 56;
            (u32_at(self.data, o) == 7).then(|| Tls {
                vaddr: u64_at(self.data, o + 16),
                filesz: u64_at(self.data, o + 32),
                memsz: u64_at(self.data, o + 40),
                align: u64_at(self.data, o + 48).max(1),
            })
        })
    }

    /// Lowest and one-past-highest virtual address of the `PT_LOAD` segments (page aligned
    /// outwards): the span a loader must reserve to place a `ET_DYN` object at some base.
    pub fn span(&self) -> Result<(u64, u64), ElfError> {
        let mut lo = u64::MAX;
        let mut hi = 0u64;
        for s in self.segments() {
            let s = s?;
            if s.memsz == 0 {
                continue;
            }
            lo = lo.min(s.vaddr & !0xFFF);
            hi = hi.max((s.vaddr + s.memsz + 0xFFF) & !0xFFF);
        }
        if lo > hi { Err(ElfError::BadSegment) } else { Ok((lo, hi)) }
    }

    fn phdr(&self, ty: u32) -> Option<usize> {
        (0..self.phnum).map(|i| self.phoff + i * 56).find(|&o| u32_at(self.data, o) == ty)
    }

    /// `PT_INTERP`: the path of the program interpreter (dynamic linker), without the NUL.
    pub fn interp(&self) -> Result<Option<&'a [u8]>, ElfError> {
        let Some(o) = self.phdr(3) else { return Ok(None) };
        let (off, sz) = (u64_at(self.data, o + 8), u64_at(self.data, o + 32));
        let end = off.checked_add(sz).filter(|&e| e <= self.data.len() as u64).ok_or(ElfError::BadSegment)?;
        let b = &self.data[off as usize..end as usize];
        Ok(Some(b.strip_suffix(&[0]).unwrap_or(b)))
    }

    /// `PT_DYNAMIC` as (vaddr, memsz), before any load bias.
    pub fn dynamic(&self) -> Option<(u64, u64)> {
        self.phdr(2).map(|o| (u64_at(self.data, o + 16), u64_at(self.data, o + 40)))
    }

    /// Virtual address of the program header table once loaded (from `PT_PHDR`, else derived
    /// from the segment that contains file offset `phoff`), before any load bias.
    pub fn phdr_vaddr(&self) -> Option<u64> {
        if let Some(o) = self.phdr(6) {
            return Some(u64_at(self.data, o + 16));
        }
        self.segments().flatten().find(|s| (s.offset..s.offset + s.filesz).contains(&(self.phoff as u64))).map(|s| s.vaddr + (self.phoff as u64 - s.offset))
    }

    pub fn segment_data(&self, s: &Segment) -> &'a [u8] {
        &self.data[s.offset as usize..(s.offset + s.filesz) as usize]
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn build(segs: &[(u32, u64, u64, u64, u64, u32)], body: &[u8]) -> Vec<u8> {
        // segs: (type, offset, vaddr, filesz, memsz, flags)
        let mut v = std::vec![0u8; 64 + 56 * segs.len()];
        v[..4].copy_from_slice(b"\x7fELF");
        v[4] = 2;
        v[5] = 1;
        v[16..18].copy_from_slice(&2u16.to_le_bytes());
        v[18..20].copy_from_slice(&62u16.to_le_bytes());
        v[24..32].copy_from_slice(&0x401000u64.to_le_bytes());
        v[32..40].copy_from_slice(&64u64.to_le_bytes());
        v[54..56].copy_from_slice(&56u16.to_le_bytes());
        v[56..58].copy_from_slice(&(segs.len() as u16).to_le_bytes());
        for (i, s) in segs.iter().enumerate() {
            let o = 64 + 56 * i;
            v[o..o + 4].copy_from_slice(&s.0.to_le_bytes());
            v[o + 4..o + 8].copy_from_slice(&s.5.to_le_bytes());
            v[o + 8..o + 16].copy_from_slice(&s.1.to_le_bytes());
            v[o + 16..o + 24].copy_from_slice(&s.2.to_le_bytes());
            v[o + 32..o + 40].copy_from_slice(&s.3.to_le_bytes());
            v[o + 40..o + 48].copy_from_slice(&s.4.to_le_bytes());
        }
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn parses_load_segments_and_skips_others() {
        let off = 64 + 56 * 2;
        let f = build(&[(1, off as u64, 0x400000, 4, 8, PF_R | PF_X), (4, 0, 0, 0, 0, 0)], b"abcd");
        let e = Elf::parse(&f).unwrap();
        assert_eq!(e.entry, 0x401000);
        let segs: Vec<_> = e.segments().collect::<Result<_, _>>().unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].vaddr, 0x400000);
        assert_eq!(segs[0].memsz, 8);
        assert_eq!(e.segment_data(&segs[0]), b"abcd");
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(Elf::parse(b"short").err(), Some(ElfError::TooShort));
        let mut f = build(&[], b"");
        f[0] = 0;
        assert_eq!(Elf::parse(&f).err(), Some(ElfError::BadMagic));
        let mut f = build(&[], b"");
        f[18] = 3;
        assert!(matches!(Elf::parse(&f), Err(ElfError::Unsupported(_))));
    }

    #[test]
    fn finds_tls_template() {
        let f = build(&[(1, 64, 0x400000, 0, 0, PF_R), (7, 0, 0x500000, 16, 48, PF_R)], b"");
        let e = Elf::parse(&f).unwrap();
        let t = e.tls().unwrap();
        assert_eq!((t.vaddr, t.filesz, t.memsz), (0x500000, 16, 48));
        let f = build(&[(1, 64, 0x400000, 0, 0, PF_R)], b"");
        assert!(Elf::parse(&f).unwrap().tls().is_none());
    }

    #[test]
    fn accepts_et_dyn_and_reports_span() {
        let off = 64 + 56 * 2;
        let mut f = build(&[(1, off as u64, 0x1000, 4, 0x2100, PF_R), (1, off as u64, 0x4000, 4, 4, PF_R)], b"abcd");
        f[16] = 3;
        let e = Elf::parse(&f).unwrap();
        assert_eq!(e.kind, Kind::Dyn);
        assert_eq!(e.span().unwrap(), (0x1000, 0x5000));
        assert_eq!(e.interp().unwrap(), None);
        assert_eq!(e.dynamic(), None);
    }

    #[test]
    fn finds_interp_and_dynamic() {
        let off = 64 + 56 * 3;
        let mut f = build(&[(1, 0, 0, 0xF0, 0x300, PF_R), (3, off as u64, 0, 8, 8, PF_R), (2, 0, 0x2000, 0, 0x40, PF_R)], b"/lib/ld\0\0");
        f[16] = 3;
        let e = Elf::parse(&f).unwrap();
        assert_eq!(e.interp().unwrap(), Some(&b"/lib/ld"[..]));
        assert_eq!(e.dynamic(), Some((0x2000, 0x40)));
        // no PT_PHDR: derived from the segment covering the table
        assert_eq!(e.phdr_vaddr(), Some(64));
    }

    #[test]
    fn rejects_segment_outside_file() {
        let f = build(&[(1, 10_000, 0x400000, 4, 4, PF_R)], b"");
        let e = Elf::parse(&f).unwrap();
        assert_eq!(e.segments().next().unwrap().err(), Some(ElfError::BadSegment));
        let f = build(&[(1, 64, 0x400000, 8, 4, PF_R)], b"12345678");
        let e = Elf::parse(&f).unwrap();
        assert_eq!(e.segments().next().unwrap().err(), Some(ElfError::BadSegment));
    }
}
