//! Dynamic-section parsing and x86_64 relocation processing, shared by the static-PIE startup
//! code (self-relocation) and the dynamic linker `rustos-ld`. Works on memory that is already
//! loaded at `base`; it never allocates.
#![cfg_attr(not(test), no_std)]
#[cfg(test)]
extern crate std;

pub const DT_NULL: i64 = 0;
pub const DT_NEEDED: i64 = 1;
pub const DT_PLTRELSZ: i64 = 2;
pub const DT_HASH: i64 = 4;
pub const DT_STRTAB: i64 = 5;
pub const DT_SYMTAB: i64 = 6;
pub const DT_RELA: i64 = 7;
pub const DT_RELASZ: i64 = 8;
pub const DT_RELAENT: i64 = 9;
pub const DT_INIT: i64 = 12;
pub const DT_FINI: i64 = 13;
pub const DT_JMPREL: i64 = 23;
pub const DT_INIT_ARRAY: i64 = 25;
pub const DT_FINI_ARRAY: i64 = 26;
pub const DT_INIT_ARRAYSZ: i64 = 27;
pub const DT_FINI_ARRAYSZ: i64 = 28;
pub const DT_GNU_HASH: i64 = 0x6fff_fef5;

pub const R_X86_64_NONE: u32 = 0;
pub const R_X86_64_64: u32 = 1;
pub const R_X86_64_GLOB_DAT: u32 = 6;
pub const R_X86_64_JUMP_SLOT: u32 = 7;
pub const R_X86_64_RELATIVE: u32 = 8;
pub const R_X86_64_DTPMOD64: u32 = 16;
pub const R_X86_64_DTPOFF64: u32 = 17;
pub const R_X86_64_TPOFF64: u32 = 18;

/// `Elf64_Rela`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rela {
    pub offset: u64,
    pub info: u64,
    pub addend: i64,
}

impl Rela {
    pub fn kind(&self) -> u32 {
        self.info as u32
    }
    pub fn sym(&self) -> u32 {
        (self.info >> 32) as u32
    }
}

/// Addresses and sizes from a dynamic section. Addresses are link-time virtual addresses
/// (add the load base to get a pointer); 0 = absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dynamic {
    pub rela: u64,
    pub relasz: u64,
    pub jmprel: u64,
    pub pltrelsz: u64,
    pub symtab: u64,
    pub strtab: u64,
    pub hash: u64,
    pub gnu_hash: u64,
    pub init: u64,
    pub fini: u64,
    pub init_array: u64,
    pub init_arraysz: u64,
    pub fini_array: u64,
    pub fini_arraysz: u64,
}

impl Dynamic {
    /// Parse `(tag, value)` pairs up to `DT_NULL`. `DT_NEEDED` entries are ignored here; use
    /// [`needed`] to enumerate them.
    pub fn parse(entries: impl Iterator<Item = (i64, u64)>) -> Dynamic {
        let mut d = Dynamic::default();
        for (tag, val) in entries {
            match tag {
                DT_NULL => break,
                DT_RELA => d.rela = val,
                DT_RELASZ => d.relasz = val,
                DT_JMPREL => d.jmprel = val,
                DT_PLTRELSZ => d.pltrelsz = val,
                DT_SYMTAB => d.symtab = val,
                DT_STRTAB => d.strtab = val,
                DT_HASH => d.hash = val,
                DT_GNU_HASH => d.gnu_hash = val,
                DT_INIT => d.init = val,
                DT_FINI => d.fini = val,
                DT_INIT_ARRAY => d.init_array = val,
                DT_INIT_ARRAYSZ => d.init_arraysz = val,
                DT_FINI_ARRAY => d.fini_array = val,
                DT_FINI_ARRAYSZ => d.fini_arraysz = val,
                _ => {}
            }
        }
        d
    }

    /// # Safety
    /// `dynamic` must point at a `DT_NULL`-terminated array of `Elf64_Dyn` in readable memory.
    pub unsafe fn from_ptr(dynamic: *const u64) -> Dynamic {
        // SAFETY: forwarded to the caller; reads stop at DT_NULL.
        Self::parse(unsafe { entries(dynamic) })
    }
}

/// Iterate the `(tag, value)` pairs of a dynamic section, including the terminating `DT_NULL`.
///
/// # Safety
/// `dynamic` must point at a `DT_NULL`-terminated array of `Elf64_Dyn` in readable memory.
pub unsafe fn entries(dynamic: *const u64) -> impl Iterator<Item = (i64, u64)> {
    let mut i = 0usize;
    let mut done = false;
    core::iter::from_fn(move || {
        if done {
            return None;
        }
        // SAFETY: the caller guarantees the array is readable up to DT_NULL.
        let (tag, val) = unsafe { (dynamic.add(i).read() as i64, dynamic.add(i + 1).read()) };
        i += 2;
        done = tag == DT_NULL;
        Some((tag, val))
    })
}

/// `DT_NEEDED` string-table offsets, in order.
///
/// # Safety
/// As for [`entries`].
pub unsafe fn needed(dynamic: *const u64) -> impl Iterator<Item = u64> {
    // SAFETY: forwarded to the caller.
    unsafe { entries(dynamic) }.filter(|&(t, _)| t == DT_NEEDED).map(|(_, v)| v)
}

#[derive(Debug, PartialEq, Eq)]
pub enum RelocError {
    /// A relocation type this pass cannot do without symbol resolution.
    Unsupported(u32),
    BadSize,
}

/// Apply every `R_X86_64_RELATIVE` (and `NONE`) in a `Rela` table at `table`/`size`; the
/// only relocations a static-PIE needs before it can call anything. Any other type is an error.
///
/// # Safety
/// `table` must point at `size` bytes of relocation entries, and every `offset + base` of a
/// RELATIVE entry must be a writable, 8-byte-aligned location inside the loaded image.
pub unsafe fn apply_relative(base: u64, table: *const Rela, size: u64) -> Result<(), RelocError> {
    if size % core::mem::size_of::<Rela>() as u64 != 0 {
        return Err(RelocError::BadSize);
    }
    for i in 0..(size / core::mem::size_of::<Rela>() as u64) as usize {
        // SAFETY: in bounds by the caller's contract.
        let r = unsafe { table.add(i).read_unaligned() };
        match r.kind() {
            R_X86_64_NONE => {}
            R_X86_64_RELATIVE => {
                let target = base.wrapping_add(r.offset) as *mut u64;
                // SAFETY: the caller guarantees the target is writable image memory.
                unsafe { target.write_unaligned(base.wrapping_add(r.addend as u64)) };
            }
            k => return Err(RelocError::Unsupported(k)),
        }
    }
    Ok(())
}

/// Relocate the running program against itself (static-PIE). `base` is the load bias and
/// `dynamic` the biased address of `PT_DYNAMIC`, both from `abi::StartInfo`. A no-op when
/// `dynamic` is 0 (a fixed-address executable).
///
/// # Safety
/// Must run before any code that reads a relocated pointer (statics holding addresses,
/// vtables, `&'static` data), and `dynamic` must be the program's real dynamic section.
pub unsafe fn relocate_self(base: u64, dynamic: u64) -> Result<(), RelocError> {
    if dynamic == 0 {
        return Ok(());
    }
    // SAFETY: the caller passes the program's own dynamic section.
    let d = unsafe { Dynamic::from_ptr(dynamic as *const u64) };
    // SAFETY: `rela`/`jmprel` tables lie inside the loaded image and are patched in place.
    unsafe {
        if d.rela != 0 {
            apply_relative(base, base.wrapping_add(d.rela) as *const Rela, d.relasz)?;
        }
        if d.jmprel != 0 {
            apply_relative(base, base.wrapping_add(d.jmprel) as *const Rela, d.pltrelsz)?;
        }
    }
    Ok(())
}


pub const SHN_UNDEF: u16 = 0;
pub const STB_GLOBAL: u8 = 1;
pub const STB_WEAK: u8 = 2;
pub const STT_TLS: u8 = 6;

/// `Elf64_Sym`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sym {
    pub name: u32,
    pub info: u8,
    pub other: u8,
    pub shndx: u16,
    pub value: u64,
    pub size: u64,
}

impl Sym {
    pub fn bind(&self) -> u8 {
        self.info >> 4
    }
    pub fn kind(&self) -> u8 {
        self.info & 0xF
    }
    pub fn is_defined(&self) -> bool {
        self.shndx != SHN_UNDEF
    }
}

/// The GNU symbol hash.
pub fn gnu_hash(name: &[u8]) -> u32 {
    name.iter().fold(5381u32, |h, &c| h.wrapping_mul(33).wrapping_add(c as u32))
}

/// The classic SysV ELF hash.
pub fn sysv_hash(name: &[u8]) -> u32 {
    let mut h = 0u32;
    for &c in name {
        h = (h << 4).wrapping_add(c as u32);
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

/// A loaded object: its load base plus its parsed dynamic section.
#[derive(Clone, Copy, Debug)]
pub struct Object {
    pub base: u64,
    pub dynamic: Dynamic,
}

/// Length of the NUL-terminated string at `p` (without the NUL).
///
/// # Safety
/// `p` must point at a NUL-terminated string in readable memory.
pub unsafe fn c_len(p: *const u8) -> usize {
    let mut n = 0;
    // SAFETY: the caller guarantees termination.
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    n
}

impl Object {
    /// # Safety
    /// `base` is the load bias of an object whose dynamic section is `dynamic` (a biased pointer).
    pub unsafe fn new(base: u64, dynamic: u64) -> Object {
        // SAFETY: forwarded to the caller.
        Object { base, dynamic: unsafe { Dynamic::from_ptr(dynamic as *const u64) } }
    }

    fn at(&self, vaddr: u64) -> u64 {
        self.base.wrapping_add(vaddr)
    }

    /// The NUL-terminated string at string-table offset `off`.
    ///
    /// # Safety
    /// The object must be fully mapped and `off` a valid offset.
    pub unsafe fn string(&self, off: u64) -> &'static [u8] {
        let p = self.at(self.dynamic.strtab + off) as *const u8;
        // SAFETY: per the contract; the object outlives the program.
        unsafe { core::slice::from_raw_parts(p, c_len(p)) }
    }

    /// The symbol at index `i`.
    ///
    /// # Safety
    /// The object must be fully mapped and `i` a valid index.
    pub unsafe fn sym(&self, i: u32) -> Sym {
        // SAFETY: per the contract.
        unsafe { (self.at(self.dynamic.symtab) as *const Sym).add(i as usize).read_unaligned() }
    }

    /// Find a defined, global or weak symbol called `name`.
    ///
    /// # Safety
    /// The object must be fully mapped with valid hash/symbol/string tables.
    pub unsafe fn lookup(&self, name: &[u8]) -> Option<Sym> {
        let d = &self.dynamic;
        let matches = |i: u32| -> Option<Sym> {
            // SAFETY: indices come from the object's own hash table.
            let s = unsafe { self.sym(i) };
            // SAFETY: as above.
            (s.is_defined() && matches!(s.bind(), STB_GLOBAL | STB_WEAK) && unsafe { self.string(s.name as u64) } == name).then_some(s)
        };
        if d.symtab == 0 || d.strtab == 0 {
            return None;
        }
        if d.gnu_hash != 0 {
            let t = self.at(d.gnu_hash) as *const u32;
            // SAFETY: GNU hash layout: 4 header words, `bloom_size` u64 words, buckets, chains.
            unsafe {
                let (nb, symoff, bloom) = (t.read() as usize, t.add(1).read(), t.add(2).read() as usize);
                if nb == 0 {
                    return None;
                }
                let buckets = t.add(4).byte_add(bloom * 8);
                let chains = buckets.add(nb);
                let h = gnu_hash(name);
                let mut i = buckets.add(h as usize % nb).read();
                if i < symoff {
                    return None; // empty bucket (0) or malformed
                }
                loop {
                    let ch = chains.add((i - symoff) as usize).read();
                    if (ch | 1) == (h | 1) {
                        if let Some(s) = matches(i) {
                            return Some(s);
                        }
                    }
                    if ch & 1 != 0 {
                        return None;
                    }
                    i += 1;
                }
            }
        }
        if d.hash != 0 {
            let t = self.at(d.hash) as *const u32;
            // SAFETY: SysV layout: nbucket, nchain, buckets[nbucket], chains[nchain].
            unsafe {
                let (nb, nc) = (t.read(), t.add(1).read());
                if nb == 0 {
                    return None;
                }
                let buckets = t.add(2);
                let chains = buckets.add(nb as usize);
                let mut i = buckets.add((sysv_hash(name) % nb) as usize).read();
                while i != 0 && i < nc {
                    if let Some(s) = matches(i) {
                        return Some(s);
                    }
                    i = chains.add(i as usize).read();
                }
            }
        }
        None
    }

    /// Number of entries in the dynamic symbol table (from the SysV hash's `nchain`, or the end
    /// of the last GNU hash chain).
    ///
    /// # Safety
    /// As for `lookup`.
    pub unsafe fn symbol_count(&self) -> u32 {
        let d = &self.dynamic;
        if d.hash != 0 {
            // SAFETY: SysV layout: nbucket, nchain, ...
            return unsafe { (self.at(d.hash) as *const u32).add(1).read() };
        }
        if d.gnu_hash == 0 {
            return 0;
        }
        let t = self.at(d.gnu_hash) as *const u32;
        // SAFETY: GNU hash layout (see `lookup`); every chain ends with an odd entry.
        unsafe {
            let (nb, symoff, bloom) = (t.read() as usize, t.add(1).read(), t.add(2).read() as usize);
            let buckets = t.add(4).byte_add(bloom * 8);
            let chains = buckets.add(nb);
            let last = (0..nb).map(|b| buckets.add(b).read()).max().unwrap_or(0);
            if last < symoff {
                return symoff;
            }
            let mut i = last;
            while chains.add((i - symoff) as usize).read() & 1 == 0 {
                i += 1;
            }
            i + 1
        }
    }

    /// The defined function or object symbol with the highest address `<= addr` (biased), for
    /// `dladdr`. Returns its name and absolute address.
    ///
    /// # Safety
    /// As for `lookup`.
    pub unsafe fn nearest_symbol(&self, addr: u64) -> Option<(&'static [u8], u64)> {
        let mut best: Option<(u32, u64)> = None;
        // SAFETY: indices below `symbol_count` are valid.
        for i in 1..unsafe { self.symbol_count() } {
            let s = unsafe { self.sym(i) };
            if !s.is_defined() || !matches!(s.kind(), STT_FUNC | STT_OBJECT) || s.value == 0 {
                continue;
            }
            let a = self.at(s.value);
            if a <= addr && best.is_none_or(|(_, b)| a > b) {
                best = Some((i, a));
            }
        }
        // SAFETY: as above.
        best.map(|(i, a)| (unsafe { self.string(self.sym(i).name as u64) }, a))
    }
}

pub const STT_OBJECT: u8 = 1;
pub const STT_FUNC: u8 = 2;
pub const PT_LOAD: u32 = 1;
pub const PT_DYNAMIC: u32 = 2;
pub const PT_TLS: u32 = 7;

/// `Elf64_Phdr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Phdr {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

/// The program headers at `phdr` (in memory, `phnum` entries).
///
/// # Safety
/// `phdr` must point at `phnum` readable `Elf64_Phdr`s.
pub unsafe fn phdrs(phdr: u64, phnum: u64) -> &'static [Phdr] {
    if phdr == 0 {
        return &[];
    }
    // SAFETY: per the contract.
    unsafe { core::slice::from_raw_parts(phdr as *const Phdr, phnum as usize) }
}

/// The biased address of `PT_DYNAMIC` of a loaded object, if it has one.
///
/// # Safety
/// As for `phdrs`.
pub unsafe fn dynamic_from_phdrs(base: u64, phdr: u64, phnum: u64) -> Option<u64> {
    // SAFETY: forwarded.
    unsafe { phdrs(phdr, phnum) }.iter().find(|p| p.kind == PT_DYNAMIC).map(|p| base.wrapping_add(p.vaddr))
}

/// `struct dl_phdr_info` (glibc layout, which LLVM's libunwind expects).
#[repr(C)]
pub struct DlPhdrInfo {
    pub addr: u64,
    pub name: *const u8,
    pub phdr: *const Phdr,
    pub phnum: u16,
    pub adds: u64,
    pub subs: u64,
    pub tls_modid: usize,
    pub tls_data: *mut u8,
}

/// `dl_iterate_phdr` callback.
pub type DlIterateCallback = unsafe extern "C" fn(*mut DlPhdrInfo, usize, *mut u8) -> i32;

/// `Dl_info` for `dladdr`.
#[repr(C)]
pub struct DlInfo {
    pub fname: *const u8,
    pub fbase: u64,
    pub sname: *const u8,
    pub saddr: u64,
}

/// What a runtime linked into a program (std, the C library) does for `dl_iterate_phdr`: when an
/// interpreter loaded the program, the interpreter knows every object, so the call goes to its
/// own `dl_iterate_phdr`; a static program is the only object and is reported from `si`.
///
/// # Safety
/// `si` must be the running program's `StartInfo` (ABI v8 or later); `cb` a valid callback.
pub unsafe fn iterate_phdr(si: &abi_view::StartView, cb: DlIterateCallback, data: *mut u8) -> i32 {
    // SAFETY: the interpreter's headers and dynamic section are mapped while the program runs.
    unsafe {
        if let Some(f) = interp_symbol(si, b"dl_iterate_phdr") {
            let f: unsafe extern "C" fn(DlIterateCallback, *mut u8) -> i32 = core::mem::transmute(f);
            return f(cb, data);
        }
        if si.phdr == 0 {
            return 0;
        }
        let tls = phdrs(si.phdr, si.phnum).iter().any(|p| p.kind == PT_TLS);
        let mut info = DlPhdrInfo {
            addr: si.load_base,
            name: b"\0".as_ptr(),
            phdr: si.phdr as *const Phdr,
            phnum: si.phnum as u16,
            adds: 1,
            subs: 0,
            tls_modid: tls as usize,
            tls_data: core::ptr::null_mut(),
        };
        cb(&mut info, core::mem::size_of::<DlPhdrInfo>(), data)
    }
}

/// The address of `name` exported by the program's interpreter (`ld-rustos.so`), if one ran.
///
/// # Safety
/// As for `iterate_phdr`.
pub unsafe fn interp_symbol(si: &abi_view::StartView, name: &[u8]) -> Option<u64> {
    if si.interp_base == 0 {
        return None;
    }
    // SAFETY: forwarded; the interpreter stays mapped.
    unsafe {
        let d = dynamic_from_phdrs(si.interp_base, si.interp_phdr, si.interp_phnum)?;
        let o = Object::new(si.interp_base, d);
        o.lookup(name).map(|s| si.interp_base.wrapping_add(s.value))
    }
}

/// The `StartInfo` fields this crate needs, so it does not depend on `abi` (std embeds a copy of
/// this file next to its own copy of `abi`). Built with `StartView::from` by the callers.
pub mod abi_view {
    #[derive(Clone, Copy, Debug, Default)]
    pub struct StartView {
        pub load_base: u64,
        pub phdr: u64,
        pub phnum: u64,
        pub interp_base: u64,
        pub interp_phdr: u64,
        pub interp_phnum: u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_count_and_nearest_symbol() {
        let strtab = b"\0foo\0bar\0baz\0";
        let syms = [
            Sym::default(),
            Sym { name: 1, info: (STB_GLOBAL << 4) | STT_FUNC, other: 0, shndx: 1, value: 0x100, size: 0x20 },
            Sym { name: 5, info: (STB_GLOBAL << 4) | STT_FUNC, other: 0, shndx: 1, value: 0x200, size: 0x10 },
            Sym { name: 9, info: (STB_GLOBAL << 4) | STT_OBJECT, other: 0, shndx: 0, value: 0x150, size: 8 }, // undefined
        ];
        let table: [u32; 7] = [1, 4, 1, 0, 2, 3, 0];
        let o = Object { base: 0x1000, dynamic: Dynamic { hash: table.as_ptr() as u64 - 0x1000, symtab: syms.as_ptr() as u64 - 0x1000, strtab: strtab.as_ptr() as u64 - 0x1000, ..Default::default() } };
        unsafe {
            assert_eq!(o.symbol_count(), 4);
            assert_eq!(o.nearest_symbol(0x1110), Some((&b"foo"[..], 0x1100)));
            assert_eq!(o.nearest_symbol(0x1205), Some((&b"bar"[..], 0x1200)));
            assert_eq!(o.nearest_symbol(0x10ff), None);
        }
        // GNU hash: symoffset 1, one bucket starting at 1, chain of 3 ending at index 3.
        let words: std::vec::Vec<u32> = std::vec![1, 1, 1, 0, u32::MAX, u32::MAX, 1, 2, 4, 7];
        let g = Object { base: 0, dynamic: Dynamic { gnu_hash: words.as_ptr() as u64, symtab: syms.as_ptr() as u64, strtab: strtab.as_ptr() as u64, ..Default::default() } };
        assert_eq!(unsafe { g.symbol_count() }, 4);
    }

    #[test]
    fn finds_dynamic_and_reports_a_static_program() {
        let ph = [
            Phdr { kind: PT_LOAD, vaddr: 0, ..Default::default() },
            Phdr { kind: PT_DYNAMIC, vaddr: 0x300, ..Default::default() },
        ];
        assert_eq!(unsafe { dynamic_from_phdrs(0x10000, ph.as_ptr() as u64, 2) }, Some(0x10300));
        assert_eq!(unsafe { dynamic_from_phdrs(0x10000, ph.as_ptr() as u64, 1) }, None);
        unsafe extern "C" fn cb(info: *mut DlPhdrInfo, size: usize, data: *mut u8) -> i32 {
            unsafe {
                assert_eq!(size, core::mem::size_of::<DlPhdrInfo>());
                *(data as *mut u64) = (*info).addr + (*info).phnum as u64;
            }
            5
        }
        let si = abi_view::StartView { load_base: 0x4000, phdr: ph.as_ptr() as u64, phnum: 2, ..Default::default() };
        let mut out = 0u64;
        assert_eq!(unsafe { iterate_phdr(&si, cb, &mut out as *mut u64 as *mut u8) }, 5);
        assert_eq!(out, 0x4002);
    }

    #[test]
    fn parses_dynamic_entries() {
        let raw: [u64; 8] = [DT_RELA as u64, 0x100, DT_RELASZ as u64, 48, DT_NEEDED as u64, 7, DT_NULL as u64, 0];
        let d = unsafe { Dynamic::from_ptr(raw.as_ptr()) };
        assert_eq!((d.rela, d.relasz), (0x100, 48));
        let n: std::vec::Vec<u64> = unsafe { needed(raw.as_ptr()) }.collect();
        assert_eq!(n, [7]);
    }

    #[test]
    fn relative_relocations_use_base_and_addend() {
        // An "image" of 4 words; word 1 and 3 get relocated.
        let mut image = [0u64; 4];
        let base = image.as_mut_ptr() as u64;
        let rela = [
            Rela { offset: 8, info: R_X86_64_RELATIVE as u64, addend: 0x40 },
            Rela { offset: 0, info: 0, addend: 0 },
            Rela { offset: 24, info: R_X86_64_RELATIVE as u64, addend: 0x80 },
        ];
        unsafe { apply_relative(base, rela.as_ptr(), 72).unwrap() };
        assert_eq!(image, [0, base + 0x40, 0, base + 0x80]);
    }

    #[test]
    fn rejects_symbolic_relocations_and_bad_sizes() {
        let rela = [Rela { offset: 0, info: ((5u64) << 32) | R_X86_64_GLOB_DAT as u64, addend: 0 }];
        assert_eq!(unsafe { apply_relative(0, rela.as_ptr(), 24) }, Err(RelocError::Unsupported(R_X86_64_GLOB_DAT)));
        assert_eq!(unsafe { apply_relative(0, rela.as_ptr(), 23) }, Err(RelocError::BadSize));
    }

    #[test]
    fn relocate_self_follows_the_dynamic_section() {
        // Layout in one buffer: [target word][rela entry (3 words)][dynamic (6 words)].
        let mut img = [0u64; 10];
        let base = img.as_mut_ptr() as u64;
        img[1..4].copy_from_slice(&[0, R_X86_64_RELATIVE as u64, 0x10]);
        img[4..10].copy_from_slice(&[DT_RELA as u64, 8, DT_RELASZ as u64, 24, DT_NULL as u64, 0]);
        unsafe { relocate_self(base, base + 32).unwrap() };
        assert_eq!(img[0], base + 0x10);
        unsafe { relocate_self(0, 0).unwrap() };
    }

    /// Build a GNU-hash image: symtab [null, "alpha", "beta"], strtab, one bucket.
    #[test]
    fn gnu_hash_lookup_finds_symbols() {
        let strtab = b"\0alpha\0beta\0";
        let syms = [
            Sym::default(),
            Sym { name: 1, info: (STB_GLOBAL << 4) | 2, other: 0, shndx: 1, value: 0x100, size: 8 },
            Sym { name: 7, info: (STB_GLOBAL << 4) | 1, other: 0, shndx: 1, value: 0x200, size: 4 },
        ];
        let (ha, hb) = (gnu_hash(b"alpha"), gnu_hash(b"beta"));
        // header: nbuckets=1 symoffset=1 bloom_size=1 shift=0; bloom=[all ones]; bucket[0]=1; chain
        let mut words: std::vec::Vec<u32> = std::vec![1, 1, 1, 0, u32::MAX, u32::MAX, 1];
        words.push(ha & !1);
        words.push(hb | 1);
        let dynv: [u64; 0] = [];
        let _ = dynv;
        let o = Object {
            base: 0,
            dynamic: Dynamic {
                gnu_hash: words.as_ptr() as u64,
                symtab: syms.as_ptr() as u64,
                strtab: strtab.as_ptr() as u64,
                ..Default::default()
            },
        };
        unsafe {
            assert_eq!(o.lookup(b"alpha").unwrap().value, 0x100);
            assert_eq!(o.lookup(b"beta").unwrap().value, 0x200);
            assert!(o.lookup(b"gamma").is_none());
        }
    }

    #[test]
    fn sysv_hash_lookup_finds_symbols() {
        let strtab = b"\0foo\0bar\0";
        let syms = [
            Sym::default(),
            Sym { name: 1, info: STB_GLOBAL << 4, other: 0, shndx: 1, value: 0x10, size: 0 },
            Sym { name: 5, info: STB_WEAK << 4, other: 0, shndx: 0, value: 0x20, size: 0 }, // undefined
        ];
        // one bucket: chain 1 -> 2 -> 0
        let table: [u32; 6] = [1, 3, 1, 0, 2, 0];
        let o = Object {
            base: 0,
            dynamic: Dynamic { hash: table.as_ptr() as u64, symtab: syms.as_ptr() as u64, strtab: strtab.as_ptr() as u64, ..Default::default() },
        };
        unsafe {
            assert_eq!(o.lookup(b"foo").unwrap().value, 0x10);
            assert!(o.lookup(b"bar").is_none(), "undefined symbols never match");
        }
    }

    #[test]
    fn hashes_match_known_values() {
        assert_eq!(gnu_hash(b""), 5381);
        assert_eq!(gnu_hash(b"printf"), 0x156b2bb8);
        assert_eq!(sysv_hash(b"printf"), 0x077905a6);
    }
}
