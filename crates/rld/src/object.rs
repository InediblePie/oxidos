//! ELF64 x86-64 relocatable object and `ar` archive parsing.
use crate::Error;

pub const SHF_WRITE: u64 = 1;
pub const SHF_ALLOC: u64 = 2;
pub const SHF_EXEC: u64 = 4;
pub const SHF_TLS: u64 = 0x400;
pub const SHF_GNU_RETAIN: u64 = 0x20_0000;
pub const SHT_PROGBITS: u32 = 1;
pub const SHT_SYMTAB: u32 = 2;
pub const SHT_RELA: u32 = 4;
pub const SHT_NOBITS: u32 = 8;
pub const SHT_REL: u32 = 9;
pub const SHT_INIT_ARRAY: u32 = 14;
pub const SHT_FINI_ARRAY: u32 = 15;
pub const SHT_PREINIT_ARRAY: u32 = 16;
pub const SHT_GROUP: u32 = 17;
pub const SHT_X86_64_UNWIND: u32 = 0x7000_0001;

pub const SHN_UNDEF: u16 = 0;
pub const SHN_ABS: u16 = 0xfff1;
pub const SHN_COMMON: u16 = 0xfff2;
pub const SHN_XINDEX: u16 = 0xffff;

pub const STB_LOCAL: u8 = 0;
pub const STB_WEAK: u8 = 2;
pub const STT_SECTION: u8 = 3;
pub const STT_FILE: u8 = 4;
pub const STT_TLS: u8 = 6;

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub ty: u32,
    pub flags: u64,
    pub align: u64,
    pub off: usize,
    pub size: usize,
    pub link: u32,
    pub info: u32,
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub info: u8,
    pub other: u8,
    pub shndx: u16,
    pub value: u64,
    pub size: u64,
}

impl Symbol {
    pub fn bind(&self) -> u8 {
        self.info >> 4
    }
    pub fn kind(&self) -> u8 {
        self.info & 15
    }
    pub fn is_undef(&self) -> bool {
        self.shndx == SHN_UNDEF
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Rel {
    pub offset: u64,
    pub sym: u32,
    pub ty: u32,
    pub addend: i64,
}

#[derive(Debug)]
pub struct Group {
    pub signature: String,
    pub members: Vec<u32>,
}

#[derive(Debug)]
pub struct Object<'a> {
    pub name: String,
    pub data: &'a [u8],
    pub sections: Vec<Section>,
    pub symbols: Vec<Symbol>,
    /// Relocations, indexed by the section they apply to.
    pub relocs: Vec<Vec<Rel>>,
    pub groups: Vec<Group>,
}

fn rd<const N: usize>(d: &[u8], at: usize) -> Result<[u8; N], Error> {
    d.get(at..at + N).and_then(|s| s.try_into().ok()).ok_or_else(|| Error::new("truncated ELF file"))
}
fn u16_at(d: &[u8], at: usize) -> Result<u16, Error> {
    Ok(u16::from_le_bytes(rd(d, at)?))
}
fn u32_at(d: &[u8], at: usize) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(rd(d, at)?))
}
fn u64_at(d: &[u8], at: usize) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(rd(d, at)?))
}

fn cstr(d: &[u8], at: usize) -> String {
    let s = d.get(at..).unwrap_or(&[]);
    let n = s.iter().position(|&b| b == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..n]).into_owned()
}

impl<'a> Object<'a> {
    pub fn parse(name: &str, data: &'a [u8]) -> Result<Self, Error> {
        let e = |m: &str| Error::new(format!("{name}: {m}"));
        if data.len() < 64 || &data[..4] != b"\x7fELF" || data[4] != 2 || data[5] != 1 {
            return Err(e("not a little-endian ELF64 file"));
        }
        if u16_at(data, 16)? != 1 {
            return Err(e("not a relocatable object (ET_REL)"));
        }
        if u16_at(data, 18)? != 62 {
            return Err(e("not an x86-64 object"));
        }
        let shoff = u64_at(data, 40)? as usize;
        let shentsize = u16_at(data, 58)? as usize;
        let shnum = u16_at(data, 60)? as usize;
        let shstrndx = u16_at(data, 62)? as usize;
        if shoff == 0 || shentsize != 64 || shnum == 0 {
            return Err(e("no section headers"));
        }
        let mut raw = Vec::new();
        for i in 0..shnum {
            let b = shoff + i * 64;
            raw.push((
                u32_at(data, b)?,
                Section {
                    name: String::new(),
                    ty: u32_at(data, b + 4)?,
                    flags: u64_at(data, b + 8)?,
                    off: u64_at(data, b + 24)? as usize,
                    size: u64_at(data, b + 32)? as usize,
                    link: u32_at(data, b + 40)?,
                    info: u32_at(data, b + 44)?,
                    align: u64_at(data, b + 48)?.max(1),
                },
            ));
        }
        let strtab = raw.get(shstrndx).ok_or_else(|| e("bad shstrndx"))?.1.clone();
        let mut sections: Vec<Section> = Vec::new();
        for (nm, mut s) in raw {
            s.name = cstr(data, strtab.off + nm as usize);
            if s.ty != SHT_NOBITS && s.off.checked_add(s.size).is_none_or(|end| end > data.len()) {
                return Err(e(&format!("section {} out of file bounds", s.name)));
            }
            sections.push(s);
        }
        // Symbols.
        let mut symbols = Vec::new();
        if let Some(st) = sections.iter().find(|s| s.ty == SHT_SYMTAB) {
            let strs = sections.get(st.link as usize).ok_or_else(|| e("bad symtab link"))?;
            for i in 0..st.size / 24 {
                let b = st.off + i * 24;
                let shndx = u16_at(data, b + 6)?;
                if shndx == SHN_XINDEX {
                    return Err(e("SHN_XINDEX is not supported"));
                }
                symbols.push(Symbol {
                    name: cstr(data, strs.off + u32_at(data, b)? as usize),
                    info: data[b + 4],
                    other: data[b + 5],
                    shndx,
                    value: u64_at(data, b + 8)?,
                    size: u64_at(data, b + 16)?,
                });
            }
        }
        let mut relocs = vec![Vec::new(); sections.len()];
        let mut groups = Vec::new();
        for s in &sections {
            match s.ty {
                SHT_REL => return Err(e("SHT_REL relocations are not supported")),
                SHT_RELA => {
                    let target = s.info as usize;
                    if target >= sections.len() {
                        return Err(e("bad relocation section target"));
                    }
                    for i in 0..s.size / 24 {
                        let b = s.off + i * 24;
                        let info = u64_at(data, b + 8)?;
                        relocs[target].push(Rel {
                            offset: u64_at(data, b)?,
                            sym: (info >> 32) as u32,
                            ty: info as u32,
                            addend: u64_at(data, b + 16)? as i64,
                        });
                    }
                }
                SHT_GROUP => {
                    let sig = symbols.get(s.info as usize).ok_or_else(|| e("bad group signature"))?;
                    // Flags word first (1 = COMDAT), then member section indices.
                    let mut members = Vec::new();
                    for i in 1..s.size / 4 {
                        members.push(u32_at(data, s.off + i * 4)?);
                    }
                    groups.push(Group { signature: sig.name.clone(), members });
                }
                _ => {}
            }
        }
        Ok(Object { name: name.to_string(), data, sections, symbols, relocs, groups })
    }

    pub fn section_data(&self, i: usize) -> &'a [u8] {
        let s = &self.sections[i];
        if s.ty == SHT_NOBITS { &[] } else { &self.data[s.off..s.off + s.size] }
    }
}

/// Members of a GNU `ar` archive as `(name, data)`. Symbol and long-name tables are consumed.
pub fn archive_members<'a>(name: &str, d: &'a [u8]) -> Result<Vec<(String, &'a [u8])>, Error> {
    let e = |m: &str| Error::new(format!("{name}: {m}"));
    if !d.starts_with(b"!<arch>\n") {
        return Err(e("not an archive"));
    }
    let mut out = Vec::new();
    let mut longnames: &[u8] = &[];
    let mut at = 8;
    while at + 60 <= d.len() {
        let h = &d[at..at + 60];
        if &h[58..60] != b"`\n" {
            return Err(e("bad member header"));
        }
        let raw = std::str::from_utf8(&h[0..16]).map_err(|_| e("bad member name"))?.trim_end();
        let size: usize = std::str::from_utf8(&h[48..58]).ok().and_then(|s| s.trim().parse().ok()).ok_or_else(|| e("bad member size"))?;
        let body = d.get(at + 60..at + 60 + size).ok_or_else(|| e("truncated member"))?;
        at += 60 + size + (size & 1);
        if raw == "/" || raw == "/SYM64/" {
            continue;
        }
        if raw == "//" {
            longnames = body;
            continue;
        }
        let nm = if let Some(n) = raw.strip_prefix('/') {
            let off: usize = n.parse().map_err(|_| e("bad long name"))?;
            let s = longnames.get(off..).ok_or_else(|| e("bad long name"))?;
            let end = s.iter().position(|&b| b == b'\n').unwrap_or(s.len());
            String::from_utf8_lossy(&s[..end]).trim_end_matches('/').to_string()
        } else {
            raw.trim_end_matches('/').to_string()
        };
        out.push((nm, body));
    }
    Ok(out)
}

/// A shared library given on the link line: its soname and the dynamic symbols it defines.
#[derive(Debug)]
pub struct SharedLib {
    pub soname: String,
    /// name -> (symbol type, size)
    pub syms: std::collections::BTreeMap<String, (u8, u64)>,
}

impl SharedLib {
    pub fn parse(name: &str, d: &[u8]) -> Result<Self, Error> {
        let e = |m: &str| Error::new(format!("{name}: {m}"));
        if d.len() < 64 || &d[..4] != b"\x7fELF" || d[4] != 2 || u16_at(d, 16)? != 3 {
            return Err(e("not a shared object"));
        }
        let phoff = u64_at(d, 32)? as usize;
        let phnum = u16_at(d, 56)? as usize;
        let mut loads = Vec::new(); // (vaddr, off, filesz)
        let mut dynamic = None;
        for i in 0..phnum {
            let b = phoff + i * 56;
            let (ty, off, va, fsz) = (u32_at(d, b)?, u64_at(d, b + 8)?, u64_at(d, b + 16)?, u64_at(d, b + 32)?);
            match ty {
                1 => loads.push((va, off, fsz)),
                2 => dynamic = Some(off as usize),
                _ => {}
            }
        }
        let off_of = |va: u64| -> Result<usize, Error> {
            loads.iter().find(|&&(v, _, f)| va >= v && va < v + f).map(|&(v, o, _)| (va - v + o) as usize).ok_or_else(|| e("address outside the loaded segments"))
        };
        let dynoff = dynamic.ok_or_else(|| e("no PT_DYNAMIC"))?;
        let (mut symtab, mut strtab, mut hash, mut gnu_hash, mut soname_off) = (0u64, 0u64, 0u64, 0u64, None);
        let mut i = 0;
        loop {
            let (tag, val) = (u64_at(d, dynoff + i * 16)?, u64_at(d, dynoff + i * 16 + 8)?);
            match tag {
                0 => break,
                4 => hash = val,
                5 => strtab = val,
                6 => symtab = val,
                14 => soname_off = Some(val),
                0x6fff_fef5 => gnu_hash = val,
                _ => {}
            }
            i += 1;
        }
        if symtab == 0 || strtab == 0 {
            return Err(e("no dynamic symbol table"));
        }
        let nsyms = if hash != 0 {
            u32_at(d, off_of(hash)? + 4)? as usize
        } else if gnu_hash != 0 {
            let h = off_of(gnu_hash)?;
            let (nb, symoff, bloom) = (u32_at(d, h)? as usize, u32_at(d, h + 4)? as usize, u32_at(d, h + 8)? as usize);
            let buckets = h + 16 + bloom * 8;
            let chains = buckets + nb * 4;
            let mut max = 0usize;
            for b in 0..nb {
                max = max.max(u32_at(d, buckets + b * 4)? as usize);
            }
            if max < symoff {
                symoff
            } else {
                let mut idx = max;
                while u32_at(d, chains + (idx - symoff) * 4)? & 1 == 0 {
                    idx += 1;
                }
                idx + 1
            }
        } else {
            return Err(e("no DT_HASH or DT_GNU_HASH"));
        };
        let (so, st) = (off_of(symtab)?, off_of(strtab)?);
        let mut syms = std::collections::BTreeMap::new();
        for k in 1..nsyms {
            let b = so + k * 24;
            let (info, shndx) = (*d.get(b + 4).ok_or_else(|| e("truncated"))?, u16_at(d, b + 6)?);
            if shndx == SHN_UNDEF || (info >> 4) == STB_LOCAL {
                continue;
            }
            syms.insert(cstr(d, st + u32_at(d, b)? as usize), (info & 15, u64_at(d, b + 16)?));
        }
        let soname = match soname_off {
            Some(o) => cstr(d, st + o as usize),
            None => name.rsplit('/').next().unwrap_or(name).to_string(),
        };
        Ok(SharedLib { soname, syms })
    }
}
