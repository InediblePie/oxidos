use crate::object::*;
use crate::{Error, Input, Options};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

const PAGE: u64 = 4096;

const R_NONE: u32 = 0;
const R_64: u32 = 1;
const R_PC32: u32 = 2;
const R_PLT32: u32 = 4;
const R_GLOB_DAT: u32 = 6;
const R_GOTPCREL: u32 = 9;
const R_32: u32 = 10;
const R_32S: u32 = 11;
const R_DTPMOD64: u32 = 16;
const R_DTPOFF64: u32 = 17;
const R_TPOFF64: u32 = 18;
const R_TLSGD: u32 = 19;
const R_TLSLD: u32 = 20;
const R_DTPOFF32: u32 = 21;
const R_GOTTPOFF: u32 = 22;
const R_TPOFF32: u32 = 23;
const R_PC64: u32 = 24;
const R_GOTOFF64: u32 = 25;
const R_GOTPC32: u32 = 26;
const R_SIZE32: u32 = 32;
const R_SIZE64: u32 = 33;
const R_GOTPCRELX: u32 = 41;
const R_REX_GOTPCRELX: u32 = 42;
const R_RELATIVE: u32 = 8;

const STT_OBJECT: u8 = 1;
const PLT_ENTRY: u64 = 16;

fn align_up(v: u64, a: u64) -> u64 {
    let a = a.max(1);
    v.div_ceil(a) * a
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Out {
    Rodata = 0,
    Text,
    Tdata,
    Tbss,
    Init,
    Fini,
    Data,
    Bss,
}
const NOUT: usize = 8;

fn classify(s: &Section) -> Option<Out> {
    if s.flags & SHF_ALLOC == 0 || s.ty == SHT_GROUP || s.ty == SHT_X86_64_UNWIND || s.ty == SHT_PREINIT_ARRAY {
        return None;
    }
    if s.name == ".eh_frame" {
        return None;
    }
    Some(match s.ty {
        SHT_INIT_ARRAY => Out::Init,
        SHT_FINI_ARRAY => Out::Fini,
        _ if s.flags & SHF_TLS != 0 => {
            if s.ty == SHT_NOBITS { Out::Tbss } else { Out::Tdata }
        }
        _ if s.flags & SHF_WRITE != 0 => {
            if s.ty == SHT_NOBITS { Out::Bss } else { Out::Data }
        }
        _ if s.flags & SHF_EXEC != 0 => Out::Text,
        _ => Out::Rodata,
    })
}

/// A resolved symbol identity (used as a GOT key too).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Sym {
    Def(usize, u32),
    Named(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    Abs,
    Addr,
    Tls,
    /// Provided by a shared library (or left for the loader in a shared object).
    Import,
    /// Undefined weak: value 0.
    Zero,
}

/// Kinds of GOT entries.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum G {
    /// The symbol's address.
    Norm,
    /// Initial-exec: the thread-pointer offset.
    Ie,
    /// General-dynamic: a `tls_index` pair (module, offset).
    Gd,
    /// Local-dynamic: a `tls_index` pair (module, 0).
    Ld,
}

impl G {
    fn slots(self) -> usize {
        if matches!(self, G::Gd | G::Ld) { 2 } else { 1 }
    }
}

#[derive(Default, Clone, Copy)]
struct OutSec {
    addr: u64,
    size: u64,
    align: u64,
}

struct Lib {
    lib: SharedLib,
    used: Cell<bool>,
}

struct Import {
    weak: bool,
    ty: u8,
    idx: u32,
}

struct DynRel {
    off: u64,
    ty: u32,
    sym: u32,
    addend: i64,
}

struct Linker<'a> {
    objs: Vec<Object<'a>>,
    dropped: Vec<Vec<bool>>,
    globals: BTreeMap<String, (usize, u32, bool)>,
    comdats: BTreeSet<String>,
    live: Vec<Vec<bool>>,
    placed: Vec<Vec<Option<(Out, u64)>>>,
    out: [OutSec; NOUT],
    tbss_start: u64,
    linker_syms: BTreeMap<&'static str, u64>,
    libs: Vec<Lib>,
    shared: bool,
    no_undefined: bool,
    muldefs: bool,
    got: BTreeMap<(Sym, G), (usize, K)>,
    got_addr: u64,
    plt: BTreeMap<String, usize>,
    plt_addr: u64,
    imports: BTreeMap<String, Import>,
    /// Linker-script mode: absolute addresses of placed input sections, and symbols the script defines.
    script_mode: bool,
    fixed: Vec<Vec<Option<u64>>>,
    script_syms: BTreeMap<String, u64>,
}

const LINKER_SYMS: [&str; 17] = [
    "__ehdr_start", "_DYNAMIC", "_GLOBAL_OFFSET_TABLE_", "__init_array_start", "__init_array_end", "__fini_array_start", "__fini_array_end",
    "__preinit_array_start", "__preinit_array_end", "__bss_start", "_edata", "edata", "_end", "end", "_etext", "etext", "__executable_start",
];

fn pattern_matches(pat: &str, name: &str) -> bool {
    match pat.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => pat == name,
    }
}

impl<'a> Linker<'a> {
    fn add_object(&mut self, obj: Object<'a>) -> Result<(), Error> {
        let o = self.objs.len();
        let mut dropped = vec![false; obj.sections.len()];
        for g in &obj.groups {
            if !self.comdats.insert(g.signature.clone()) {
                for &m in &g.members {
                    dropped[m as usize] = true;
                }
            }
        }
        for (i, s) in obj.symbols.iter().enumerate() {
            if s.bind() == STB_LOCAL || s.is_undef() {
                continue;
            }
            if s.shndx == SHN_COMMON {
                return Err(Error::new(format!("{}: common symbol {} (compile with -fno-common)", obj.name, s.name)));
            }
            if s.shndx != SHN_ABS && dropped[s.shndx as usize] {
                continue;
            }
            let weak = s.bind() == STB_WEAK;
            match self.globals.get(&s.name) {
                None => {
                    self.globals.insert(s.name.clone(), (o, i as u32, weak));
                }
                Some(&(po, _, pweak)) => {
                    if pweak && !weak {
                        self.globals.insert(s.name.clone(), (o, i as u32, false));
                    } else if !pweak && !weak && !self.muldefs {
                        return Err(Error::new(format!("duplicate symbol {} (in {} and {})", s.name, self.objs[po].name, obj.name)));
                    }
                }
            }
        }
        self.dropped.push(dropped);
        self.objs.push(obj);
        Ok(())
    }

    fn lib_has(&self, name: &str) -> bool {
        self.libs.iter().any(|l| l.lib.syms.contains_key(name))
    }

    /// First library defining `name`; marks it as needed.
    fn lib_sym(&self, name: &str) -> Option<u8> {
        self.libs.iter().find_map(|l| {
            l.lib.syms.get(name).map(|&(ty, _)| {
                l.used.set(true);
                ty
            })
        })
    }

    fn resolve(&self, o: usize, idx: u32) -> Sym {
        let s = &self.objs[o].symbols[idx as usize];
        if s.bind() == STB_LOCAL {
            return Sym::Def(o, idx);
        }
        match self.globals.get(&s.name) {
            Some(&(go, gi, _)) => Sym::Def(go, gi),
            None => Sym::Named(s.name.clone()),
        }
    }

    /// Resolve a relocation's symbol and classify it (independent of the layout).
    fn sym_info(&self, o: usize, idx: u32) -> Result<(Sym, K), Error> {
        let key = self.resolve(o, idx);
        let k = match &key {
            Sym::Def(go, gi) => {
                let s = &self.objs[*go].symbols[*gi as usize];
                if *gi == 0 || s.shndx == SHN_ABS {
                    K::Abs
                } else {
                    let sh = s.shndx as usize;
                    if self.dropped[*go][sh] || !self.live[*go][sh] {
                        return Err(Error::new(format!("{}: reference to discarded section of symbol {}", self.objs[o].name, s.name)));
                    }
                    if s.kind() == STT_TLS || self.objs[*go].sections[sh].flags & SHF_TLS != 0 { K::Tls } else { K::Addr }
                }
            }
            Sym::Named(n) => {
                if LINKER_SYMS.contains(&n.as_str()) || self.script_syms.contains_key(n) {
                    K::Addr
                } else if self.lib_sym(n).is_some() {
                    K::Import
                } else if self.shared && !self.no_undefined {
                    K::Import
                } else if self.objs[o].symbols[idx as usize].bind() == STB_WEAK {
                    if std::env::var_os("RLD_LIST_UNDEFINED").is_some() {
                        list_undefined(&format!("rld: undefined weak symbol {n}"));
                    }
                    K::Zero
                } else if std::env::var_os("RLD_LIST_UNDEFINED").is_some() {
                    // Debug aid: print every undefined symbol (the output is unusable, they resolve to 0).
                    list_undefined(&format!("rld: undefined symbol {n}"));
                    K::Zero
                } else {
                    return Err(Error::new(format!("{}: undefined symbol {n}", self.objs[o].name)));
                }
            }
        };
        Ok((key, k))
    }

    fn tls_off(&self, o: usize, si: usize, symval: u64) -> u64 {
        match self.placed[o][si] {
            Some((Out::Tbss, off)) => self.tbss_start + off + symval,
            Some((_, off)) => off + symval,
            None => 0,
        }
    }

    /// Link-time value of a resolved symbol (address, absolute value, or TLS offset).
    fn value(&self, key: &Sym, k: K) -> u64 {
        match (key, k) {
            (_, K::Zero | K::Import) => 0,
            (Sym::Named(n), _) => *self.linker_syms.get(n.as_str()).or_else(|| self.script_syms.get(n)).unwrap_or(&0),
            (Sym::Def(o, i), _) => {
                let s = &self.objs[*o].symbols[*i as usize];
                match k {
                    K::Abs => s.value,
                    K::Addr => match self.fixed.get(*o).and_then(|v| v[s.shndx as usize]) {
                        Some(a) => a + s.value,
                        None => match self.placed[*o][s.shndx as usize] {
                            Some((out, off)) => self.out[out as usize].addr + off + s.value,
                            None => 0,
                        },
                    },
                    K::Tls => self.tls_off(*o, s.shndx as usize, s.value),
                    _ => 0,
                }
            }
        }
    }

    fn tls_blk(&self) -> (u64, u64) {
        let align = self.out[Out::Tdata as usize].align.max(self.out[Out::Tbss as usize].align).max(1);
        let memsz = self.tbss_start + self.out[Out::Tbss as usize].size;
        (align, align_up(memsz, align))
    }

    fn tpoff(&self, off: u64) -> i64 {
        off as i64 - self.tls_blk().1 as i64
    }

    fn got_slot_addr(&self, key: &Sym, g: G) -> u64 {
        self.got_addr + 8 * self.got[&(key.clone(), g)].0 as u64
    }
}

/// A `GOTPCRELX` load or call of a symbol with a link-time-known address can use the address
/// directly: `mov x@GOTPCREL(%rip),%r` becomes `lea x(%rip),%r`, `call *x@GOTPCREL(%rip)`
/// becomes `addr32 call x`. Returns the new opcode bytes to write at `offset-2`.
fn got_relax(obj: &Object, sec: usize, r: &Rel, k: K) -> Option<[u8; 2]> {
    if !matches!(r.ty, R_GOTPCRELX | R_REX_GOTPCRELX) || !matches!(k, K::Addr | K::Abs) || r.offset < 2 {
        return None;
    }
    let d = obj.section_data(sec);
    let at = r.offset as usize;
    match (d.get(at - 2)?, d.get(at - 1)?) {
        (0x8b, modrm) => Some([0x8d, *modrm]),
        (0xff, 0x15) => Some([0x67, 0xe8]),
        _ => None,
    }
}

/// Relocation offsets whose instruction is rewritten away by a TLS relaxation (executables
/// only; a shared object keeps the `__tls_get_addr` call).
fn tls_skips(rels: &[Rel], shared: bool) -> BTreeSet<u64> {
    let mut s = BTreeSet::new();
    if shared {
        return s;
    }
    for r in rels {
        match r.ty {
            R_TLSLD => {
                s.insert(r.offset + 5);
            }
            R_TLSGD => {
                s.insert(r.offset + 8);
            }
            _ => {}
        }
    }
    s
}

/// Does a relocation against `K::Import` go through a PLT stub?
fn wants_plt(ty: u32) -> bool {
    matches!(ty, R_PC32 | R_PLT32)
}

/// One CIE or FDE of an input `.eh_frame`.
struct EhRec {
    o: usize,
    sec: usize,
    off: usize,
    len: usize,
    /// For an FDE: index (into the record list) of its CIE.
    cie: Option<usize>,
    /// Relocations inside the record, with section-relative offsets.
    relocs: Vec<Rel>,
    /// For an FDE: the (object, section) of the function it describes.
    target: Option<(usize, usize)>,
    /// For an FDE: link-time address = symbol + this addend (resolved later).
    pc_reloc: Option<Rel>,
}

fn parse_eh(lk: &Linker, o: usize, sec: usize, recs: &mut Vec<EhRec>) -> Result<(), Error> {
    let obj = &lk.objs[o];
    let d = obj.section_data(sec);
    let bad = |m: &str| Error::new(format!("{}: .eh_frame: {m}", obj.name));
    let mut by_off: BTreeMap<usize, usize> = BTreeMap::new();
    let mut at = 0;
    let first = recs.len();
    while at + 4 <= d.len() {
        let len = u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        if len == 0 {
            break;
        }
        if len == 0xffff_ffff || at + 4 + len > d.len() || len < 4 {
            return Err(bad("unsupported or corrupt record length"));
        }
        let id = u32::from_le_bytes(d[at + 4..at + 8].try_into().unwrap()) as usize;
        let total = 4 + len;
        let cie = if id == 0 {
            None
        } else {
            let c = (at + 4).checked_sub(id).ok_or_else(|| bad("bad CIE pointer"))?;
            Some(*by_off.get(&c).ok_or_else(|| bad("FDE refers to an unknown CIE"))?)
        };
        by_off.insert(at, recs.len());
        recs.push(EhRec { o, sec, off: at, len: total, cie, relocs: Vec::new(), target: None, pc_reloc: None });
        at += total;
    }
    for r in &obj.relocs[sec] {
        let idx = recs[first..].iter().rposition(|x| (r.offset as usize) >= x.off).map(|i| i + first);
        let Some(i) = idx else { return Err(bad("relocation outside any record")) };
        if r.offset as usize >= recs[i].off + recs[i].len {
            return Err(bad("relocation outside any record"));
        }
        if recs[i].cie.is_some() && r.offset as usize == recs[i].off + 8 {
            if r.ty != R_PC32 {
                return Err(bad("FDE pc_begin must be a 32-bit pc-relative reference"));
            }
            recs[i].pc_reloc = Some(*r);
            if let Sym::Def(go, gi) = lk.resolve(o, r.sym) {
                let sh = lk.objs[go].symbols[gi as usize].shndx;
                if sh != SHN_ABS && sh != SHN_UNDEF {
                    recs[i].target = Some((go, sh as usize));
                }
            }
        }
        recs[i].relocs.push(*r);
    }
    Ok(())
}

struct StrTab {
    data: Vec<u8>,
    seen: BTreeMap<String, u32>,
}

impl StrTab {
    fn new() -> Self {
        StrTab { data: vec![0], seen: BTreeMap::new() }
    }
    fn add(&mut self, s: &str) -> u32 {
        if let Some(&o) = self.seen.get(s) {
            return o;
        }
        let o = self.data.len() as u32;
        self.data.extend_from_slice(s.as_bytes());
        self.data.push(0);
        self.seen.insert(s.to_string(), o);
        o
    }
}

fn sysv_hash(name: &[u8]) -> u32 {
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

pub fn link(inputs: &[Input], opts: &Options) -> Result<Vec<u8>, Error> {
    let mut lk = Linker {
        objs: Vec::new(),
        dropped: Vec::new(),
        globals: BTreeMap::new(),
        comdats: BTreeSet::new(),
        live: Vec::new(),
        placed: Vec::new(),
        out: [OutSec::default(); NOUT],
        tbss_start: 0,
        linker_syms: BTreeMap::new(),
        libs: Vec::new(),
        shared: opts.shared,
        no_undefined: opts.no_undefined,
        muldefs: opts.muldefs,
        got: BTreeMap::new(),
        got_addr: 0,
        plt: BTreeMap::new(),
        plt_addr: 0,
        imports: BTreeMap::new(),
        script_mode: false,
        fixed: Vec::new(),
        script_syms: BTreeMap::new(),
    };
    let script = match &opts.script {
        Some(t) => Some(crate::script::parse(t)?),
        None => None,
    };
    if let Some(sc) = &script {
        for n in sc.symbols() {
            lk.script_syms.insert(n, 0);
        }
    }
    // 1. Load objects and shared libraries; collect archive members.
    let mut members: Vec<Option<Object>> = Vec::new();
    for inp in inputs {
        if inp.data.starts_with(b"!<arch>\n") {
            for (n, d) in archive_members(&inp.name, inp.data)? {
                if d.starts_with(b"\x7fELF") {
                    let obj = Object::parse(&format!("{}({})", inp.name, n), d)?;
                    if inp.whole_archive {
                        lk.add_object(obj)?;
                    } else {
                        members.push(Some(obj));
                    }
                }
            }
        } else if inp.data.len() > 18 && inp.data.starts_with(b"\x7fELF") && inp.data[16] == 3 {
            lk.libs.push(Lib { lib: SharedLib::parse(&inp.name, inp.data)?, used: Cell::new(false) });
        } else {
            let obj = Object::parse(&inp.name, inp.data)?;
            lk.add_object(obj)?;
        }
    }
    let entry_name: Option<String> = match (&opts.entry, opts.shared) {
        (Some(e), _) => Some(e.clone()),
        (None, false) => Some(script.as_ref().and_then(|sc| sc.entry.clone()).unwrap_or_else(|| "_start".to_string())),
        (None, true) => None,
    };
    // 2. Pull archive members that define something still needed, until nothing changes.
    loop {
        let mut needed = BTreeSet::new();
        for o in &lk.objs {
            for s in &o.symbols {
                if s.is_undef() && s.bind() != STB_LOCAL && s.bind() != STB_WEAK && !s.name.is_empty() && !lk.globals.contains_key(&s.name) && !lk.lib_has(&s.name) {
                    needed.insert(s.name.clone());
                }
            }
        }
        if let Some(e) = &entry_name {
            if !lk.globals.contains_key(e) {
                needed.insert(e.clone());
            }
        }
        // As lld does: a needed symbol is taken from the first member (in command-line order)
        // that defines it, and once a member is loaded its definitions are no longer needed, so
        // a later member defining the same symbol (rlibc's panic handler next to std's) is not
        // loaded on its account.
        let mut changed = false;
        for m in members.iter_mut() {
            let defines = |_ob: &Object, s: &crate::object::Symbol| !s.is_undef() && s.bind() != STB_LOCAL && s.shndx != SHN_ABS && s.shndx != crate::object::SHN_COMMON;
            let hit = m.as_ref().is_some_and(|ob| ob.symbols.iter().any(|s| defines(ob, s) && needed.contains(&s.name)));
            if hit {
                let ob = m.take().unwrap();
                for s in ob.symbols.iter().filter(|s| defines(&ob, s)) {
                    needed.remove(&s.name);
                }
                lk.add_object(ob)?;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let entry_sym = match &entry_name {
        None => None,
        Some(e) => Some(*lk.globals.get(e).ok_or_else(|| Error::new(format!("undefined entry symbol {e}")))?),
    };

    // 3. Exported dynamic symbols.
    let mut exports: BTreeMap<String, (usize, u32)> = BTreeMap::new();
    if opts.shared || opts.export_dynamic {
        for (name, &(o, i, _)) in &lk.globals {
            let s = &lk.objs[o].symbols[i as usize];
            if s.other & 3 == 1 || s.other & 3 == 2 || s.shndx == SHN_ABS {
                continue; // hidden / internal / absolute
            }
            if (s.shndx as usize) < lk.objs[o].sections.len() && classify(&lk.objs[o].sections[s.shndx as usize]).is_none() {
                continue; // lives in a section that is not loaded (rustc's `rust_metadata_*`)
            }
            let wanted = match (&opts.exports, opts.shared) {
                (Some(pats), true) => pats.iter().any(|p| pattern_matches(p, name)),
                _ => true,
            };
            if wanted {
                exports.insert(name.clone(), (o, i));
            }
        }
    }

    // 4a. Unwind records (`.eh_frame`): kept only for live functions.
    let mut eh: Vec<EhRec> = Vec::new();
    for o in 0..lk.objs.len() {
        for sec in 0..lk.objs[o].sections.len() {
            if lk.objs[o].sections[sec].name == ".eh_frame" && !lk.dropped[o][sec] {
                parse_eh(&lk, o, sec, &mut eh)?;
            }
        }
    }
    let mut fde_by_sec: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for (i, r) in eh.iter().enumerate() {
        if let (Some(_), Some(t)) = (r.cie, r.target) {
            fde_by_sec.entry(t).or_default().push(i);
        }
    }
    // 4. Section garbage collection.
    lk.live = lk.objs.iter().map(|o| vec![false; o.sections.len()]).collect();
    let mut work: Vec<(usize, usize)> = Vec::new();
    {
        let mark = |lk: &mut Linker, o: usize, s: usize, work: &mut Vec<(usize, usize)>| {
            if !lk.live[o][s] && !lk.dropped[o][s] && classify(&lk.objs[o].sections[s]).is_some() {
                lk.live[o][s] = true;
                work.push((o, s));
            }
        };
        if opts.gc_sections {
            if let Some((eo, ei, _)) = entry_sym {
                let es = lk.objs[eo].symbols[ei as usize].shndx;
                if es != SHN_ABS {
                    mark(&mut lk, eo, es as usize, &mut work);
                }
            }
            for &(o, i) in exports.values() {
                let sh = lk.objs[o].symbols[i as usize].shndx;
                mark(&mut lk, o, sh as usize, &mut work);
            }
            for o in 0..lk.objs.len() {
                for s in 0..lk.objs[o].sections.len() {
                    let sec = &lk.objs[o].sections[s];
                    if matches!(sec.ty, SHT_INIT_ARRAY | SHT_FINI_ARRAY) || sec.flags & SHF_GNU_RETAIN != 0 || script.as_ref().is_some_and(|sc| sc.keeps(&sec.name)) {
                        mark(&mut lk, o, s, &mut work);
                    }
                }
            }
            while let Some((o, s)) = work.pop() {
                // The unwind info of a live function keeps its personality and LSDA alive.
                let mut eh_rels: Vec<(usize, Rel)> = Vec::new();
                for &fi in fde_by_sec.get(&(o, s)).map(|v| v.as_slice()).unwrap_or(&[]) {
                    let f = &eh[fi];
                    for r in &f.relocs {
                        if r.offset as usize != f.off + 8 {
                            eh_rels.push((f.o, *r));
                        }
                    }
                    if let Some(c) = f.cie {
                        eh_rels.extend(eh[c].relocs.iter().map(|r| (eh[c].o, *r)));
                    }
                }
                let mut targets: Vec<(usize, usize)> = eh_rels
                    .iter()
                    .filter_map(|(eo, r)| match lk.resolve(*eo, r.sym) {
                        Sym::Def(go, gi) => {
                            let sh = lk.objs[go].symbols[gi as usize].shndx;
                            (gi != 0 && sh != SHN_ABS && sh != SHN_UNDEF).then_some((go, sh as usize))
                        }
                        Sym::Named(_) => None,
                    })
                    .collect();
                targets.extend(lk.objs[o].relocs[s]
                    .iter()
                    .filter_map(|r| match lk.resolve(o, r.sym) {
                        Sym::Def(go, gi) => {
                            let sh = lk.objs[go].symbols[gi as usize].shndx;
                            (gi != 0 && sh != SHN_ABS && sh != SHN_UNDEF).then_some((go, sh as usize))
                        }
                        Sym::Named(_) => None,
                    }));
                for (go, gs) in targets {
                    mark(&mut lk, go, gs, &mut work);
                }
            }
        } else {
            for o in 0..lk.objs.len() {
                for s in 0..lk.objs[o].sections.len() {
                    mark(&mut lk, o, s, &mut work);
                }
            }
        }
    }

    // 5. Plan: dynamic relocations, GOT entries, PLT stubs and imports from the live relocations.
    let mut nrel = 0usize;
    let mut got_keys: BTreeMap<(Sym, G), K> = BTreeMap::new();
    let mut plt_names: BTreeSet<String> = BTreeSet::new();
    let mut import_info: BTreeMap<String, (bool, u8)> = BTreeMap::new();
    for o in 0..lk.objs.len() {
        for s in 0..lk.objs[o].sections.len() {
            if !lk.live[o][s] {
                continue;
            }
            let rels = &lk.objs[o].relocs[s];
            let skip = tls_skips(rels, opts.shared);
            for r in rels {
                if skip.contains(&r.offset) || r.ty == R_NONE {
                    continue;
                }
                let (key, k) = lk.sym_info(o, r.sym)?;
                if k == K::Import {
                    let Sym::Named(name) = &key else { unreachable!() };
                    let weak = lk.objs[o].symbols[r.sym as usize].bind() == STB_WEAK;
                    let ty = lk.libs.iter().find_map(|l| l.lib.syms.get(name).map(|x| x.0)).unwrap_or(0);
                    let e = import_info.entry(name.clone()).or_insert((true, ty));
                    e.0 &= weak;
                    if wants_plt(r.ty) {
                        if ty == STT_OBJECT {
                            return Err(Error::new(format!("{}: pc-relative reference to data symbol {name} of a shared library (needs a copy relocation; use -fPIE/GOT access)", lk.objs[o].name)));
                        }
                        plt_names.insert(name.clone());
                        got_keys.insert((key.clone(), G::Norm), K::Import);
                    }
                }
                match r.ty {
                    R_64 => {
                        if matches!(k, K::Addr | K::Import) {
                            nrel += 1;
                        }
                    }
                    R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX => {
                        if got_relax(&lk.objs[o], s, r, k).is_none() {
                            got_keys.insert((key, G::Norm), k);
                        }
                    }
                    R_GOTTPOFF => {
                        if opts.shared || k != K::Tls {
                            return Err(Error::new(format!("{}: initial-exec TLS access needs a static TLS block (not allowed in shared objects)", lk.objs[o].name)));
                        }
                        got_keys.insert((key, G::Ie), k);
                    }
                    R_TLSGD if opts.shared => {
                        if k != K::Tls {
                            return Err(Error::new(format!("{}: TLS relocation against a non-TLS symbol", lk.objs[o].name)));
                        }
                        got_keys.insert((key, G::Gd), k);
                    }
                    R_TLSLD if opts.shared => {
                        got_keys.insert((Sym::Named(String::new()), G::Ld), K::Tls);
                    }
                    R_TLSGD | R_TLSLD if k == K::Import => {
                        return Err(Error::new(format!("{}: TLS symbol imported from a shared library", lk.objs[o].name)));
                    }
                    R_TPOFF32 | R_TPOFF64 if opts.shared => {
                        return Err(Error::new(format!("{}: local-exec TLS access in a shared object (build libraries general-dynamic)", lk.objs[o].name)));
                    }
                    _ => {}
                }
            }
        }
    }
    for ((_, g), k) in &got_keys {
        match g {
            G::Norm if matches!(k, K::Addr | K::Import) => nrel += 1,
            G::Gd | G::Ld => nrel += 1,
            _ => {}
        }
    }
    {
        let mut slot = 0;
        for (key, k) in got_keys {
            let w = key.1.slots();
            lk.got.insert(key, (slot, k));
            slot += w;
        }
    }
    for (i, n) in plt_names.iter().enumerate() {
        lk.plt.insert(n.clone(), i);
    }
    // Dynamic symbol indices: null, exports, imports.
    for (i, (name, (weak, ty))) in import_info.into_iter().enumerate() {
        lk.imports.insert(name, Import { weak, ty, idx: (1 + exports.len() + i) as u32 });
    }
    if let Some(sc) = &script {
        return link_script(lk, sc, entry_sym);
    }
    let needed_libs: Vec<&Lib> = lk.libs.iter().filter(|l| l.used.get()).collect();
    let dynamic_mode = opts.shared || opts.interp.is_some() || !exports.is_empty() || !lk.imports.is_empty() || !needed_libs.is_empty();

    // 6. Place sections into output sections.
    lk.placed = lk.objs.iter().map(|o| vec![None; o.sections.len()]).collect();
    for o in 0..lk.objs.len() {
        for s in 0..lk.objs[o].sections.len() {
            if !lk.live[o][s] {
                continue;
            }
            let sec = &lk.objs[o].sections[s];
            let k = classify(sec).unwrap();
            let os = &mut lk.out[k as usize];
            os.align = os.align.max(sec.align);
            let off = align_up(os.size, sec.align);
            os.size = off + sec.size as u64;
            lk.placed[o][s] = Some((k, off));
        }
    }
    let has_tls = lk.out[Out::Tdata as usize].size + lk.out[Out::Tbss as usize].size > 0;
    lk.tbss_start = align_up(lk.out[Out::Tdata as usize].size, lk.out[Out::Tbss as usize].align);

    // 6b. Which unwind records survive, and where they go in the output `.eh_frame`.
    let mut kept_cie: BTreeSet<usize> = BTreeSet::new();
    let mut kept: Vec<usize> = Vec::new();
    for (i, r) in eh.iter().enumerate() {
        if let (Some(c), Some((to, ts))) = (r.cie, r.target) {
            if lk.live[to][ts] && !lk.dropped[to][ts] {
                kept_cie.insert(c);
                kept.push(i);
            }
        }
    }
    let mut eh_plan: Vec<(usize, u64)> = Vec::new(); // record index, offset in .eh_frame
    let mut eh_size = 0u64;
    for (i, r) in eh.iter().enumerate() {
        if kept_cie.contains(&i) || kept.binary_search(&i).is_ok() {
            eh_plan.push((i, eh_size));
            eh_size += r.len as u64;
        }
    }
    let nfde = kept.len();
    if nfde > 0 {
        eh_size += 4; // terminator
    }
    let has_eh = nfde > 0;

    // 7. Dynamic symbol/string/hash tables (sizes only depend on names).
    let mut dynstr = StrTab::new();
    let needed_offs: Vec<u32> = needed_libs.iter().map(|l| dynstr.add(&l.lib.soname)).collect();
    let soname_off = opts.soname.as_ref().filter(|_| opts.shared).map(|s| dynstr.add(s));
    let nsyms = if dynamic_mode { 1 + exports.len() + lk.imports.len() } else { 0 };
    let mut dynsym_names: Vec<u32> = vec![0];
    if dynamic_mode {
        for n in exports.keys() {
            dynsym_names.push(dynstr.add(n));
        }
        for n in lk.imports.keys() {
            dynsym_names.push(dynstr.add(n));
        }
    }
    let nbucket = (nsyms / 2).max(1);

    // 8. Layout. File offset == virtual address everywhere.
    let has_interp = opts.interp.is_some() && !opts.shared;
    let nph = 5 + has_tls as usize + has_interp as usize + 1 + (nfde > 0) as usize;
    let mut cur = 64 + 56 * nph as u64;
    let interp_off = cur;
    if has_interp {
        cur += opts.interp.as_ref().unwrap().len() as u64 + 1;
    }
    let (mut dynsym_off, mut hash_off, mut dynstr_off) = (0, 0, 0);
    if dynamic_mode {
        dynsym_off = align_up(cur, 8);
        hash_off = align_up(dynsym_off + 24 * nsyms as u64, 8);
        dynstr_off = hash_off + 4 * (2 + nbucket + nsyms) as u64;
        cur = dynstr_off + dynstr.data.len() as u64;
    }
    let rela_off = align_up(cur, 8);
    cur = rela_off + 24 * nrel as u64;
    let rod = &mut lk.out[Out::Rodata as usize];
    rod.addr = align_up(cur, rod.align);
    cur = rod.addr + rod.size;
    let eh_addr = align_up(cur, 8);
    let hdr_addr = align_up(eh_addr + eh_size, 4);
    let hdr_size = if has_eh { 12 + 8 * nfde as u64 } else { 0 };
    if has_eh {
        cur = hdr_addr + hdr_size;
    }
    let seg1_end = cur;
    lk.plt_addr = align_up(cur, PAGE);
    let txt = &mut lk.out[Out::Text as usize];
    txt.addr = align_up(lk.plt_addr + PLT_ENTRY * lk.plt.len() as u64, txt.align);
    cur = txt.addr + txt.size;
    let seg2 = (lk.plt_addr, cur);
    let rw_start = align_up(cur, PAGE);
    cur = rw_start;
    {
        let td = &mut lk.out[Out::Tdata as usize];
        td.addr = align_up(cur, td.align);
        cur = td.addr + td.size;
    }
    let tls_start = lk.out[Out::Tdata as usize].addr;
    lk.out[Out::Tbss as usize].addr = tls_start + lk.tbss_start;
    for k in [Out::Init, Out::Fini, Out::Data] {
        let os = &mut lk.out[k as usize];
        os.addr = align_up(cur, os.align);
        cur = os.addr + os.size;
    }
    let init = lk.out[Out::Init as usize];
    let fini = lk.out[Out::Fini as usize];
    let mut dyn_entries: Vec<(i64, u64)> = Vec::new();
    for o in &needed_offs {
        dyn_entries.push((1, *o as u64));
    }
    if let Some(o) = soname_off {
        dyn_entries.push((14, o as u64));
    }
    if dynamic_mode {
        dyn_entries.extend([(4, hash_off), (5, dynstr_off), (6, dynsym_off), (10, dynstr.data.len() as u64), (11, 24)]);
    }
    dyn_entries.extend([(7, rela_off), (8, 24 * nrel as u64), (9, 24)]);
    // RELACOUNT is patched below once the RELATIVE count is known.
    let relacount_at = dyn_entries.len();
    dyn_entries.push((0x6fff_fff9, 0));
    dyn_entries.push((0x6fff_fffb, if opts.shared { 0 } else { 0x0800_0000 }));
    if init.size > 0 {
        dyn_entries.push((25, init.addr));
        dyn_entries.push((27, init.size));
    }
    if fini.size > 0 {
        dyn_entries.push((26, fini.addr));
        dyn_entries.push((28, fini.size));
    }
    dyn_entries.push((0, 0));
    let dynamic_addr = align_up(cur, 8);
    cur = dynamic_addr + 16 * dyn_entries.len() as u64;
    lk.got_addr = align_up(cur, 8);
    let got_slots: usize = lk.got.iter().map(|((_, g), _)| g.slots()).sum();
    cur = lk.got_addr + 8 * got_slots as u64;
    let rw_file_end = cur;
    {
        let b = &mut lk.out[Out::Bss as usize];
        b.addr = align_up(cur, b.align);
        cur = b.addr + b.size;
    }
    let image_end = cur;
    let bss = lk.out[Out::Bss as usize];
    let td = lk.out[Out::Tdata as usize];

    let e = lk.out[Out::Text as usize];
    for (n, v) in [
        ("__ehdr_start", 0),
        ("__executable_start", 0),
        ("_DYNAMIC", dynamic_addr),
        ("_GLOBAL_OFFSET_TABLE_", lk.got_addr),
        ("__init_array_start", init.addr),
        ("__init_array_end", init.addr + init.size),
        ("__fini_array_start", fini.addr),
        ("__fini_array_end", fini.addr + fini.size),
        ("__preinit_array_start", init.addr),
        ("__preinit_array_end", init.addr),
        ("__bss_start", bss.addr),
        ("_edata", rw_file_end),
        ("edata", rw_file_end),
        ("_end", image_end),
        ("end", image_end),
        ("_etext", e.addr + e.size),
        ("etext", e.addr + e.size),
    ] {
        lk.linker_syms.insert(n, v);
    }

    // 9. Emit.
    let mut buf = vec![0u8; rw_file_end as usize];
    let mut dynrels: Vec<DynRel> = Vec::new();
    for o in 0..lk.objs.len() {
        for s in 0..lk.objs[o].sections.len() {
            let Some((k, off)) = lk.placed[o][s] else { continue };
            let obj = &lk.objs[o];
            let base = lk.out[k as usize].addr + off;
            if matches!(k, Out::Bss | Out::Tbss) {
                continue;
            }
            let d = obj.section_data(s);
            buf[base as usize..base as usize + d.len()].copy_from_slice(d);
            let rels = &obj.relocs[s];
            let skip = tls_skips(rels, opts.shared);
            for r in rels {
                if skip.contains(&r.offset) {
                    continue;
                }
                apply(&lk, &mut buf, &mut dynrels, o, s, base, 0, r)?;
            }
        }
    }
    // .eh_frame and its binary-search header.
    if has_eh {
        let new_off: BTreeMap<usize, u64> = eh_plan.iter().copied().collect();
        let mut table: Vec<(i64, u64)> = Vec::new(); // (function address, FDE address)
        for &(i, off) in &eh_plan {
            let r = &eh[i];
            let obj = &lk.objs[r.o];
            let at = (eh_addr + off) as usize;
            let src = &obj.section_data(r.sec)[r.off..r.off + r.len];
            buf[at..at + r.len].copy_from_slice(src);
            if let Some(c) = r.cie {
                let field = off + 4;
                let cie_off = new_off[&c];
                buf[at + 4..at + 8].copy_from_slice(&((field - cie_off) as u32).to_le_bytes());
            }
            for rel in &r.relocs {
                let local = Rel { offset: off + (rel.offset - r.off as u64), ..*rel };
                apply(&lk, &mut buf, &mut dynrels, r.o, r.sec, eh_addr, 0, &local)?;
            }
            if let Some(pc) = r.pc_reloc {
                let (key, k) = lk.sym_info(r.o, pc.sym)?;
                table.push((lk.value(&key, k) as i64 + pc.addend, eh_addr + off));
            }
        }
        // (terminator is the zero word already in the buffer)
        table.sort();
        let h = hdr_addr as usize;
        buf[h..h + 4].copy_from_slice(&[1, 0x1b, 0x03, 0x3b]);
        buf[h + 4..h + 8].copy_from_slice(&((eh_addr as i64 - (hdr_addr as i64 + 4)) as i32).to_le_bytes());
        buf[h + 8..h + 12].copy_from_slice(&(nfde as u32).to_le_bytes());
        for (i, (pc, fde)) in table.iter().enumerate() {
            let b = h + 12 + i * 8;
            buf[b..b + 4].copy_from_slice(&((*pc - hdr_addr as i64) as i32).to_le_bytes());
            buf[b + 4..b + 8].copy_from_slice(&((*fde as i64 - hdr_addr as i64) as i32).to_le_bytes());
        }
    }
    // PLT stubs: `jmp *slot(%rip)`.
    for (name, &i) in &lk.plt {
        let at = lk.plt_addr + PLT_ENTRY * i as u64;
        let slot = lk.got_slot_addr(&Sym::Named(name.clone()), G::Norm);
        let b = at as usize;
        buf[b..b + PLT_ENTRY as usize].fill(0xcc);
        buf[b] = 0xff;
        buf[b + 1] = 0x25;
        buf[b + 2..b + 6].copy_from_slice(&((slot as i64 - (at as i64 + 6)) as i32).to_le_bytes());
    }
    // GOT.
    for ((key, g), &(slot, k)) in &lk.got {
        let at = lk.got_addr + 8 * slot as u64;
        let v = lk.value(key, k);
        let put = |buf: &mut [u8], at: u64, v: u64| buf[at as usize..at as usize + 8].copy_from_slice(&v.to_le_bytes());
        match g {
            G::Norm => {
                put(&mut buf, at, v);
                match (k, key) {
                    (K::Addr, _) => dynrels.push(DynRel { off: at, ty: R_RELATIVE, sym: 0, addend: v as i64 }),
                    (K::Import, Sym::Named(n)) => dynrels.push(DynRel { off: at, ty: R_GLOB_DAT, sym: lk.imports[n].idx, addend: 0 }),
                    _ => {}
                }
            }
            G::Ie => put(&mut buf, at, lk.tpoff(v) as u64),
            G::Gd => {
                dynrels.push(DynRel { off: at, ty: R_DTPMOD64, sym: 0, addend: 0 });
                put(&mut buf, at + 8, v);
            }
            G::Ld => dynrels.push(DynRel { off: at, ty: R_DTPMOD64, sym: 0, addend: 0 }),
        }
    }
    if dynrels.len() != nrel {
        return Err(Error::new(format!("internal error: counted {nrel} dynamic relocations, produced {}", dynrels.len())));
    }
    dynrels.sort_by_key(|r| (r.ty != R_RELATIVE, r.off));
    let nrelative = dynrels.iter().filter(|r| r.ty == R_RELATIVE).count();
    dyn_entries[relacount_at].1 = nrelative as u64;
    for (i, r) in dynrels.iter().enumerate() {
        let b = rela_off as usize + i * 24;
        buf[b..b + 8].copy_from_slice(&r.off.to_le_bytes());
        buf[b + 8..b + 16].copy_from_slice(&((r.sym as u64) << 32 | r.ty as u64).to_le_bytes());
        buf[b + 16..b + 24].copy_from_slice(&(r.addend as u64).to_le_bytes());
    }
    for (i, (tag, val)) in dyn_entries.iter().enumerate() {
        let b = dynamic_addr as usize + i * 16;
        buf[b..b + 8].copy_from_slice(&(*tag as u64).to_le_bytes());
        buf[b + 8..b + 16].copy_from_slice(&val.to_le_bytes());
    }
    if has_interp {
        let p = opts.interp.as_ref().unwrap().as_bytes();
        buf[interp_off as usize..interp_off as usize + p.len()].copy_from_slice(p);
    }
    if dynamic_mode {
        // .dynsym
        let mut syms: Vec<(u8, u8, u16, u64, u64)> = vec![(0, 0, 0, 0, 0)]; // info, other, shndx, value, size
        for (_, &(o, i)) in &exports {
            let s = &lk.objs[o].symbols[i as usize];
            let sec = s.shndx as usize;
            if !lk.live[o][sec] || lk.placed[o][sec].is_none() {
                return Err(Error::new(format!("{}: exported symbol {} is in a discarded section", lk.objs[o].name, s.name)));
            }
            let k = if s.kind() == STT_TLS || lk.objs[o].sections[sec].flags & SHF_TLS != 0 { K::Tls } else { K::Addr };
            syms.push((s.info, 0, 1, lk.value(&Sym::Def(o, i), k), s.size));
        }
        for (_, im) in &lk.imports {
            syms.push((((if im.weak { STB_WEAK } else { 1 }) << 4) | im.ty, 0, 0, 0, 0));
        }
        for (i, (info, other, shndx, value, size)) in syms.iter().enumerate() {
            let b = dynsym_off as usize + i * 24;
            buf[b..b + 4].copy_from_slice(&dynsym_names[i].to_le_bytes());
            buf[b + 4] = *info;
            buf[b + 5] = *other;
            buf[b + 6..b + 8].copy_from_slice(&shndx.to_le_bytes());
            buf[b + 8..b + 16].copy_from_slice(&value.to_le_bytes());
            buf[b + 16..b + 24].copy_from_slice(&size.to_le_bytes());
        }
        // .hash (SysV)
        let names: Vec<&str> = std::iter::once("").chain(exports.keys().map(|s| s.as_str())).chain(lk.imports.keys().map(|s| s.as_str())).collect();
        let mut buckets = vec![0u32; nbucket];
        let mut chains = vec![0u32; nsyms];
        for i in 1..nsyms {
            if syms[i].2 == 0 {
                continue; // undefined symbols are not looked up in this object
            }
            let h = sysv_hash(names[i].as_bytes()) as usize % nbucket;
            chains[i] = buckets[h];
            buckets[h] = i as u32;
        }
        let mut b = hash_off as usize;
        for v in [nbucket as u32, nsyms as u32].into_iter().chain(buckets).chain(chains) {
            buf[b..b + 4].copy_from_slice(&v.to_le_bytes());
            b += 4;
        }
        buf[dynstr_off as usize..dynstr_off as usize + dynstr.data.len()].copy_from_slice(&dynstr.data);
    }

    // ELF header and program headers.
    let entry = match entry_sym {
        Some((eo, ei, _)) => lk.value(&Sym::Def(eo, ei), K::Addr),
        None => 0,
    };
    let mut ph: Vec<[u64; 6]> = Vec::new(); // type|flags<<32, off(=vaddr), filesz, memsz, align
    let mut push = |ty: u32, flags: u32, off: u64, filesz: u64, memsz: u64, align: u64| {
        ph.push([ty as u64 | (flags as u64) << 32, off, filesz, memsz, align, 0]);
    };
    push(6, 4, 64, 56 * nph as u64, 56 * nph as u64, 8); // PHDR
    if has_interp {
        push(3, 4, interp_off, opts.interp.as_ref().unwrap().len() as u64 + 1, opts.interp.as_ref().unwrap().len() as u64 + 1, 1);
    }
    push(1, 4, 0, seg1_end, seg1_end, PAGE);
    push(1, 5, seg2.0, seg2.1 - seg2.0, seg2.1 - seg2.0, PAGE);
    push(1, 6, rw_start, rw_file_end - rw_start, image_end - rw_start, PAGE);
    if has_tls {
        let (talign, _) = lk.tls_blk();
        let memsz = lk.tbss_start + lk.out[Out::Tbss as usize].size;
        push(7, 4, td.addr, td.size, memsz, talign);
    }
    if has_eh {
        push(0x6474_e550, 4, hdr_addr, hdr_size, hdr_size, 4); // PT_GNU_EH_FRAME
    }
    push(2, 6, dynamic_addr, 16 * dyn_entries.len() as u64, 16 * dyn_entries.len() as u64, 8);
    push(0x6474_e551, 6, 0, 0, 0, 16); // GNU_STACK
    debug_assert_eq!(ph.len(), nph);
    buf[..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2;
    buf[5] = 1;
    buf[6] = 1;
    buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    buf[18..20].copy_from_slice(&62u16.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..32].copy_from_slice(&entry.to_le_bytes());
    buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&56u16.to_le_bytes());
    buf[56..58].copy_from_slice(&(nph as u16).to_le_bytes());
    for (i, p) in ph.iter().enumerate() {
        let b = 64 + i * 56;
        buf[b..b + 4].copy_from_slice(&(p[0] as u32).to_le_bytes());
        buf[b + 4..b + 8].copy_from_slice(&((p[0] >> 32) as u32).to_le_bytes());
        for (j, v) in [p[1], p[1], p[1], p[2], p[3], p[4]].iter().enumerate() {
            buf[b + 8 + j * 8..b + 16 + j * 8].copy_from_slice(&v.to_le_bytes());
        }
    }
    // rustc reads a crate's metadata from the section named `.rustc` of the file, so keep those
    // (not loaded) sections and describe them with a minimal section header table.
    let mut keep: Vec<(usize, usize)> = Vec::new();
    for (o, obj) in lk.objs.iter().enumerate() {
        for (si, sec) in obj.sections.iter().enumerate() {
            if sec.name == ".rustc" && sec.flags & SHF_ALLOC == 0 && sec.ty != SHT_NOBITS {
                keep.push((o, si));
            }
        }
    }
    if !keep.is_empty() {
        let mut shstr: Vec<u8> = vec![0];
        let rustc_name = shstr.len() as u32;
        shstr.extend_from_slice(b".rustc\0");
        let shstrtab_name = shstr.len() as u32;
        shstr.extend_from_slice(b".shstrtab\0");
        let mut hdrs: Vec<[u8; 64]> = vec![[0u8; 64]];
        let mut shdr = |name: u32, ty: u32, off: usize, size: usize, align: u64| {
            let mut h = [0u8; 64];
            h[0..4].copy_from_slice(&name.to_le_bytes());
            h[4..8].copy_from_slice(&ty.to_le_bytes());
            h[24..32].copy_from_slice(&(off as u64).to_le_bytes());
            h[32..40].copy_from_slice(&(size as u64).to_le_bytes());
            h[48..56].copy_from_slice(&align.to_le_bytes());
            h
        };
        for &(o, si) in &keep {
            let sec = &lk.objs[o].sections[si];
            while buf.len() % 8 != 0 {
                buf.push(0);
            }
            let off = buf.len();
            buf.extend_from_slice(&lk.objs[o].data[sec.off..sec.off + sec.size]);
            hdrs.push(shdr(rustc_name, 1, off, sec.size, 1));
        }
        let str_off = buf.len();
        buf.extend_from_slice(&shstr);
        hdrs.push(shdr(shstrtab_name, 3, str_off, shstr.len(), 1));
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
        let sh_off = buf.len();
        for h in &hdrs {
            buf.extend_from_slice(h);
        }
        buf[40..48].copy_from_slice(&(sh_off as u64).to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes());
        buf[60..62].copy_from_slice(&(hdrs.len() as u16).to_le_bytes());
        buf[62..64].copy_from_slice(&((hdrs.len() - 1) as u16).to_le_bytes());
    }
    Ok(buf)
}

/// `base` is the address of the section's first byte; `bias` is what to subtract from an address
/// to get an index into `buf` (0 when file offsets equal addresses).
fn apply(lk: &Linker, buf: &mut [u8], dynrels: &mut Vec<DynRel>, o: usize, sec: usize, base: u64, bias: u64, r: &Rel) -> Result<(), Error> {
    let obj = &lk.objs[o];
    let p = base + r.offset;
    let pi = (p - bias) as usize;
    let a = r.addend;
    let bad = |what: &str| Error::new(format!("{}: relocation {} ({what}) at {:#x}", obj.name, r.ty, r.offset));
    let (key, k) = if r.ty == R_NONE { (Sym::Named(String::new()), K::Abs) } else { lk.sym_info(o, r.sym)? };
    let s = lk.value(&key, k);
    let w32 = |buf: &mut [u8], at: usize, v: i64, signed: bool| -> Result<(), Error> {
        let ok = if signed { i32::try_from(v).is_ok() } else { u32::try_from(v).is_ok() };
        if !ok {
            return Err(bad("value does not fit in 32 bits"));
        }
        buf[at..at + 4].copy_from_slice(&(v as i32).to_le_bytes());
        Ok(())
    };
    let sv = s as i64;
    let pv = p as i64;
    match r.ty {
        R_NONE => {}
        R_64 => {
            match k {
                K::Tls => return Err(bad("absolute 64-bit reference to a TLS symbol")),
                K::Addr if lk.script_mode => {}
                K::Addr => dynrels.push(DynRel { off: p, ty: R_RELATIVE, sym: 0, addend: sv + a }),
                K::Import => {
                    let Sym::Named(n) = &key else { unreachable!() };
                    dynrels.push(DynRel { off: p, ty: R_64, sym: lk.imports[n].idx, addend: a });
                }
                _ => {}
            }
            buf[pi..pi + 8].copy_from_slice(&((sv + a) as u64).to_le_bytes());
        }
        R_PC32 | R_PLT32 => {
            if k == K::Tls {
                return Err(bad("pc-relative reference to a TLS symbol"));
            }
            let target = match (&key, k) {
                (Sym::Named(n), K::Import) => lk.plt_addr as i64 + (PLT_ENTRY * lk.plt[n] as u64) as i64,
                _ => sv,
            };
            w32(buf, pi, target + a - pv, true)?
        }
        R_PC64 => buf[pi..pi + 8].copy_from_slice(&((sv + a - pv) as u64).to_le_bytes()),
        R_GOTPCRELX | R_REX_GOTPCRELX if got_relax(obj, sec, r, k).is_some() => {
            let op = got_relax(obj, sec, r, k).unwrap();
            buf[pi - 2..pi].copy_from_slice(&op);
            w32(buf, pi, sv + a - pv, true)?
        }
        R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX => w32(buf, pi, lk.got_slot_addr(&key, G::Norm) as i64 + a - pv, true)?,
        R_GOTTPOFF => w32(buf, pi, lk.got_slot_addr(&key, G::Ie) as i64 + a - pv, true)?,
        R_32 => w32(buf, pi, sv + a, false).and_then(|_| if k == K::Abs || lk.script_mode { Ok(()) } else { Err(bad("32-bit absolute address in a PIE (use -fPIE)")) })?,
        R_32S => w32(buf, pi, sv + a, true).and_then(|_| if k == K::Abs || lk.script_mode { Ok(()) } else { Err(bad("32-bit absolute address in a PIE (use -fPIE)")) })?,
        R_GOTOFF64 => buf[pi..pi + 8].copy_from_slice(&((sv + a - lk.got_addr as i64) as u64).to_le_bytes()),
        R_GOTPC32 => w32(buf, pi, lk.got_addr as i64 + a - pv, true)?,
        R_SIZE32 | R_SIZE64 => {
            let size = match &key {
                Sym::Def(go, gi) => lk.objs[*go].symbols[*gi as usize].size as i64,
                _ => 0,
            };
            if r.ty == R_SIZE32 { w32(buf, pi, size + a, true)? } else { buf[pi..pi + 8].copy_from_slice(&((size + a) as u64).to_le_bytes()) }
        }
        R_TPOFF32 | R_DTPOFF32 | R_TPOFF64 | R_DTPOFF64 => {
            if k != K::Tls {
                return Err(bad("TLS relocation against a non-TLS symbol"));
            }
            // In a shared object DTPOFF is the offset inside the module's TLS block; in an
            // executable (module 1, local-exec) it is the thread-pointer offset.
            let v = if lk.shared { s as i64 + a } else { lk.tpoff(s) + a };
            if matches!(r.ty, R_TPOFF32 | R_DTPOFF32) { w32(buf, pi, v, true)? } else { buf[pi..pi + 8].copy_from_slice(&(v as u64).to_le_bytes()) }
        }
        R_TLSLD if lk.shared => w32(buf, pi, lk.got_slot_addr(&Sym::Named(String::new()), G::Ld) as i64 + a - pv, true)?,
        R_TLSGD if lk.shared => w32(buf, pi, lk.got_slot_addr(&key, G::Gd) as i64 + a - pv, true)?,
        R_TLSLD => {
            // lea x@tlsld(%rip),%rdi; call __tls_get_addr@plt  ->  mov %fs:0,%rax (padded)
            if pi < 3 || buf[pi - 3..pi] != [0x48, 0x8d, 0x3d] || buf[pi + 4] != 0xe8 {
                return Err(bad("unrecognised TLS local-dynamic sequence"));
            }
            buf[pi - 3..pi + 9].copy_from_slice(&[0x66, 0x66, 0x66, 0x64, 0x48, 0x8b, 0x04, 0x25, 0, 0, 0, 0]);
        }
        R_TLSGD => {
            // data16 lea x@tlsgd(%rip),%rdi; data16 data16 rex64 call __tls_get_addr@plt
            //   ->  mov %fs:0,%rax; lea x@tpoff(%rax),%rax
            if k != K::Tls {
                return Err(bad("TLS relocation against a non-TLS symbol"));
            }
            if pi < 4 || buf[pi - 4..pi] != [0x66, 0x48, 0x8d, 0x3d] || buf[pi + 7] != 0xe8 {
                return Err(bad("unrecognised TLS general-dynamic sequence"));
            }
            buf[pi - 4..pi + 5].copy_from_slice(&[0x64, 0x48, 0x8b, 0x04, 0x25, 0, 0, 0, 0]);
            buf[pi + 5..pi + 8].copy_from_slice(&[0x48, 0x8d, 0x80]);
            w32(buf, pi + 8, lk.tpoff(s) + a + 4, true)?;
        }
        t => return Err(Error::new(format!("{}: unsupported relocation type {t}", obj.name))),
    }
    Ok(())
}

/// `RLD_LIST_UNDEFINED=FILE` (debug aid): append a line to FILE (and stderr), since rustc hides the
/// linker's output when the link succeeds.
fn list_undefined(line: &str) {
    use std::io::Write;
    eprintln!("{line}");
    if let Some(p) = std::env::var_os("RLD_LIST_UNDEFINED") {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// One output section of a linker-script link.
struct SecOut {
    name: String,
    addr: u64,
    size: u64,
    align: u64,
    nobits: bool,
    /// 0: ordinary, 1: `.tdata`-like, 2: `.tbss`-like (takes no address space).
    tls: u8,
    perm: u32,
    phdrs: Vec<String>,
    members: Vec<(usize, usize, u64)>, // object, section, offset inside the output section
}

/// Fixed-address output laid out by a linker script (`-T`): `ET_EXEC`, no dynamic section, no GOT.
fn link_script(mut lk: Linker, sc: &crate::script::Script, entry_sym: Option<(usize, u32, bool)>) -> Result<Vec<u8>, Error> {
    use crate::script::{glob, Item};
    if !lk.plt.is_empty() || !lk.imports.is_empty() || lk.libs.iter().any(|l| l.used.get()) {
        return Err(Error::new("linker script mode: PLT and shared libraries are not supported"));
    }
    if lk.got.keys().any(|(_, g)| matches!(g, G::Gd | G::Ld)) {
        return Err(Error::new("linker script mode: general-dynamic TLS is not supported"));
    }
    // The GOT (absolute addresses, no dynamic relocations) goes at the end of the `.data` output section.
    let got_slots: usize = lk.got.keys().map(|(_, g)| g.slots()).sum();
    let mut got_off: Option<u64> = None;
    if got_slots > 0 && !sc.items.iter().any(|i| matches!(i, Item::Section(s) if s.name == ".data")) {
        return Err(Error::new("linker script mode: the code needs a GOT but the script has no .data output section to hold it"));
    }
    lk.script_mode = true;
    lk.fixed = lk.objs.iter().map(|o| vec![None; o.sections.len()]).collect();

    // 1. Walk the script: advance `.`, define symbols, collect input sections per output section.
    let mut taken: Vec<Vec<bool>> = lk.objs.iter().map(|o| vec![false; o.sections.len()]).collect();
    let mut syms: BTreeMap<String, u64> = lk.script_syms.clone();
    let mut dot = 0u64;
    let mut secs: Vec<SecOut> = Vec::new();
    let mut last_phdrs: Vec<String> = Vec::new();
    for item in &sc.items {
        match item {
            Item::Assign(lhs, e) => {
                let v = e.eval(dot, &syms)?;
                if lhs == "." {
                    dot = v;
                } else {
                    syms.insert(lhs.clone(), v);
                }
            }
            Item::Section(spec) => {
                let discard = spec.name == "/DISCARD/";
                let mut members: Vec<(usize, usize, u64)> = Vec::new();
                for st in &spec.inputs {
                    for o in 0..lk.objs.len() {
                        for s in 0..lk.objs[o].sections.len() {
                            if taken[o][s] || !lk.live[o][s] {
                                continue;
                            }
                            let sec = &lk.objs[o].sections[s];
                            if classify(sec).is_none() && !(discard && sec.flags & SHF_ALLOC != 0) {
                                continue;
                            }
                            if st.pats.iter().any(|p| glob(p, &sec.name)) {
                                taken[o][s] = true;
                                members.push((o, s, 0));
                            }
                        }
                    }
                }
                if discard {
                    for (o, s, _) in members {
                        lk.live[o][s] = false;
                    }
                    continue;
                }
                let wants_got = got_slots > 0 && spec.name == ".data";
                if members.is_empty() && !wants_got {
                    continue;
                }
                let (mut size, mut align, mut nobits_all, mut tls_any, mut perm) = (0u64, 1u64, true, false, 4u32);
                for m in members.iter_mut() {
                    let sec = &lk.objs[m.0].sections[m.1];
                    align = align.max(sec.align);
                    size = align_up(size, sec.align) ;
                    m.2 = size;
                    size += sec.size as u64;
                    nobits_all &= sec.ty == SHT_NOBITS;
                    tls_any |= sec.flags & SHF_TLS != 0;
                    if sec.flags & SHF_EXEC != 0 {
                        perm |= 1;
                    }
                    if sec.flags & SHF_WRITE != 0 {
                        perm |= 2;
                    }
                }
                if wants_got {
                    nobits_all = false;
                    perm |= 2;
                    align = align.max(8);
                    size = align_up(size, 8);
                    got_off = Some(size);
                    size += 8 * got_slots as u64;
                }
                let tls = if !tls_any { 0 } else if nobits_all { 2 } else { 1 };
                let phdrs = if spec.phdrs.is_empty() { last_phdrs.clone() } else { spec.phdrs.clone() };
                last_phdrs = phdrs.clone();
                secs.push(SecOut { name: spec.name.clone(), addr: 0, size, align, nobits: nobits_all, tls, perm, phdrs, members });
                let i = secs.len() - 1;
                if tls == 2 {
                    // `.tbss` follows the initialised TLS data but takes no address space.
                    let (start, tsize) = match secs.iter().find(|s| s.tls == 1) {
                        Some(td) => (td.addr, td.size),
                        None => (dot, 0),
                    };
                    secs[i].addr = align_up(start + tsize, align);
                } else {
                    secs[i].addr = align_up(dot, align);
                    dot = secs[i].addr + size;
                    if let Some(off) = got_off {
                        if spec.name == ".data" {
                            lk.got_addr = secs[i].addr + off;
                        }
                    }
                }
            }
        }
    }
    // Sections no statement placed (orphans) are an error rather than a silent drop.
    for o in 0..lk.objs.len() {
        for s in 0..lk.objs[o].sections.len() {
            if lk.live[o][s] && !taken[o][s] && classify(&lk.objs[o].sections[s]).is_some() {
                return Err(Error::new(format!("{}: the linker script does not place section {}", lk.objs[o].name, lk.objs[o].sections[s].name)));
            }
        }
    }

    // 2. TLS bookkeeping (local-exec offsets are relative to the end of the TLS block).
    let tdata = secs.iter().position(|s| s.tls == 1);
    let tbss = secs.iter().position(|s| s.tls == 2);
    if let Some(i) = tdata {
        lk.out[Out::Tdata as usize] = OutSec { addr: secs[i].addr, size: secs[i].size, align: secs[i].align };
        for &(o, s, off) in &secs[i].members {
            lk.placed[o][s] = Some((Out::Tdata, off));
        }
    }
    if let Some(i) = tbss {
        let td_size = tdata.map_or(0, |t| secs[t].size);
        let start = tdata.map_or(secs[i].addr, |t| secs[t].addr);
        lk.out[Out::Tbss as usize] = OutSec { addr: secs[i].addr, size: secs[i].size, align: secs[i].align };
        lk.tbss_start = align_up(td_size, secs[i].align);
        debug_assert_eq!(start + lk.tbss_start, secs[i].addr);
        for &(o, s, off) in &secs[i].members {
            lk.placed[o][s] = Some((Out::Tbss, off));
        }
    }
    for sec in &secs {
        for &(o, s, off) in &sec.members {
            lk.fixed[o][s] = Some(sec.addr + off);
        }
    }

    // 3. Segments.
    struct Seg {
        flags: u32,
        first: usize,
        last: usize,
    }
    let mut segs: Vec<Seg> = Vec::new();
    let loadable: Vec<usize> = (0..secs.len()).filter(|&i| secs[i].tls != 2).collect();
    if sc.phdrs.is_empty() {
        for &i in &loadable {
            match segs.last_mut() {
                Some(g) if g.flags == secs[i].perm => g.last = i,
                _ => segs.push(Seg { flags: secs[i].perm, first: i, last: i }),
            }
        }
    } else {
        for ph in sc.phdrs.iter().filter(|p| p.ty == "PT_LOAD") {
            let mine: Vec<usize> = loadable.iter().copied().filter(|&i| secs[i].phdrs.iter().any(|n| *n == ph.name)).collect();
            if let (Some(&f), Some(&l)) = (mine.first(), mine.last()) {
                let perm = mine.iter().fold(0, |a, &i| a | secs[i].perm);
                segs.push(Seg { flags: ph.flags.unwrap_or(perm), first: f, last: l });
            }
        }
        for &i in &loadable {
            if !sc.phdrs.iter().any(|p| p.ty == "PT_LOAD" && secs[i].phdrs.iter().any(|n| *n == p.name)) {
                return Err(Error::new(format!("output section {} is not assigned to any PT_LOAD segment", secs[i].name)));
            }
        }
    }
    let has_tls = tdata.is_some() || tbss.is_some();
    let nph = segs.len() + has_tls as usize + 1;
    let mut cur = 64 + 56 * nph as u64;
    let mut seg_info: Vec<[u64; 5]> = Vec::new(); // file offset, vaddr, filesz, memsz, flags
    for g in &segs {
        let vaddr = secs[g.first].addr;
        let end = secs[g.last].addr + secs[g.last].size;
        let file_end = (g.first..=g.last).filter(|&i| secs[i].tls != 2 && !secs[i].nobits).map(|i| secs[i].addr + secs[i].size).max().unwrap_or(vaddr);
        let foff = align_up(cur, PAGE) + vaddr % PAGE;
        let filesz = file_end.saturating_sub(vaddr);
        cur = foff + filesz;
        seg_info.push([foff, vaddr, filesz, end - vaddr, g.flags as u64]);
    }
    // File offset of an address inside a segment.
    let file_of = |addr: u64| -> Option<u64> {
        seg_info.iter().find(|s| addr >= s[1] && addr < s[1] + s[3].max(1)).map(|s| s[0] + (addr - s[1]))
    };

    // 4. Linker-defined symbols.
    let image_start = secs.iter().find(|s| s.tls != 2).map_or(0, |s| s.addr);
    let image_end = loadable.iter().map(|&i| secs[i].addr + secs[i].size).max().unwrap_or(0);
    let data_end = loadable.iter().filter(|&&i| !secs[i].nobits).map(|&i| secs[i].addr + secs[i].size).max().unwrap_or(0);
    let bss_start = loadable.iter().find(|&&i| secs[i].nobits).map_or(image_end, |&i| secs[i].addr);
    let text_end = loadable.iter().filter(|&&i| secs[i].perm & 1 != 0).map(|&i| secs[i].addr + secs[i].size).max().unwrap_or(0);
    for (n, v) in [("__executable_start", image_start), ("__bss_start", bss_start), ("_edata", data_end), ("edata", data_end), ("_end", image_end), ("end", image_end), ("_etext", text_end), ("etext", text_end)] {
        lk.linker_syms.insert(n, v);
    }
    lk.script_syms = syms;

    // 5. Emit.
    let mut buf = vec![0u8; cur as usize];
    let mut dynrels: Vec<DynRel> = Vec::new();
    for sec in &secs {
        if sec.nobits || sec.tls == 2 {
            continue;
        }
        for &(o, s, off) in &sec.members {
            if lk.objs[o].sections[s].ty == SHT_NOBITS {
                continue;
            }
            let base = sec.addr + off;
            let fo = file_of(base).ok_or_else(|| Error::new(format!("{}: section {} lies outside every segment", lk.objs[o].name, lk.objs[o].sections[s].name)))?;
            let d = lk.objs[o].section_data(s);
            buf[fo as usize..fo as usize + d.len()].copy_from_slice(d);
            let rels = &lk.objs[o].relocs[s];
            let skip = tls_skips(rels, false);
            for r in rels {
                if skip.contains(&r.offset) {
                    continue;
                }
                apply(&lk, &mut buf, &mut dynrels, o, s, base, base - fo, r)?;
            }
        }
    }
    // GOT slots hold absolute addresses.
    for ((key, g), &(slot, k)) in &lk.got {
        let at = lk.got_addr + 8 * slot as u64;
        let v = lk.value(key, k);
        let v = if *g == G::Ie { lk.tpoff(v) as u64 } else { v };
        let fo = file_of(at).ok_or_else(|| Error::new("GOT lies outside every segment"))? as usize;
        buf[fo..fo + 8].copy_from_slice(&v.to_le_bytes());
    }
    debug_assert!(dynrels.is_empty());

    // ELF header and program headers.
    let entry = match entry_sym {
        Some((eo, ei, _)) => lk.value(&Sym::Def(eo, ei), K::Addr),
        None => 0,
    };
    buf[..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2;
    buf[5] = 1;
    buf[6] = 1;
    buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    buf[18..20].copy_from_slice(&62u16.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[24..32].copy_from_slice(&entry.to_le_bytes());
    buf[32..40].copy_from_slice(&64u64.to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&56u16.to_le_bytes());
    buf[56..58].copy_from_slice(&(nph as u16).to_le_bytes());
    // (type, flags, offset, vaddr, filesz, memsz, align)
    let mut ph: Vec<(u32, u32, u64, u64, u64, u64, u64)> = Vec::new();
    for s in &seg_info {
        ph.push((1, s[4] as u32, s[0], s[1], s[2], s[3], PAGE));
    }
    if has_tls {
        let (talign, _) = lk.tls_blk();
        let memsz = lk.tbss_start + lk.out[Out::Tbss as usize].size;
        let (addr, filesz) = match tdata {
            Some(i) => (secs[i].addr, secs[i].size),
            None => (secs[tbss.unwrap()].addr, 0),
        };
        ph.push((7, 4, file_of(addr).unwrap_or(0), addr, filesz, memsz, talign));
    }
    ph.push((0x6474_e551, 6, 0, 0, 0, 0, 16)); // GNU_STACK
    for (i, p) in ph.iter().enumerate() {
        let b = 64 + i * 56;
        buf[b..b + 4].copy_from_slice(&p.0.to_le_bytes());
        buf[b + 4..b + 8].copy_from_slice(&p.1.to_le_bytes());
        for (j, v) in [p.2, p.3, p.3, p.4, p.5, p.6].iter().enumerate() {
            buf[b + 8 + j * 8..b + 16 + j * 8].copy_from_slice(&v.to_le_bytes());
        }
    }
    Ok(buf)
}
