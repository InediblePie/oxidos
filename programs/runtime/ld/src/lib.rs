//! `ld-rustos.so`: the program interpreter and run-time dynamic linker (ADR 0007).
//!
//! The kernel maps this object next to a program that has `PT_INTERP` and starts at `_start`
//! with the usual registers (`rdi=argc rsi=argv rdx=envp rcx=&StartInfo`). We relocate
//! ourselves, load the `DT_NEEDED` libraries from `/lib`, relocate everything (eager
//! binding), run the libraries' initialisers and jump to the program's entry point with the
//! registers and stack untouched. The object stays mapped and exports `dlopen`, `dlsym`,
//! `dlclose`, `dlerror`, `__tls_get_addr`, and `dl_iterate_phdr`/`dladdr` over every loaded
//! object (the program, this interpreter, the libraries). Runtimes linked into the program
//! (std, the C library) forward their own `dl_iterate_phdr` here (`dynlink::iterate_phdr`), so
//! unwinders see shared libraries.
//!
//! No allocator and no libc: state lives in static tables guarded by a spin lock.
#![no_std]
#![allow(static_mut_refs)]

use abi::{StartInfo, sys};
use core::arch::{asm, global_asm};
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};
use dynlink::{Object, Rela, Sym};

const MAX_OBJS: usize = 32;
/// Longest library name or path `dlopen` accepts (cargo puts proc-macros in deep directories).
const MAX_NAME: usize = 256;
const MAX_DEPS: usize = 12;
const MAX_SEGS: usize = 8;
const LIB_DIR: &[u8] = b"/lib/";
const SELF_NAME: &[u8] = b"ld-rustos.so";

// ---- syscalls --------------------------------------------------------------------------

unsafe fn sc(n: u64, a: [u64; 6]) -> i64 {
    let ret: i64;
    // SAFETY: forwarded to the callers, which pass valid pointers.
    unsafe {
        asm!("syscall", inlateout("rax") n as i64 => ret,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("r10") a[3], in("r8") a[4], in("r9") a[5],
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    ret
}

fn exit(code: i32) -> ! {
    // SAFETY: exit takes no pointers.
    unsafe { sc(sys::EXIT, [code as u64, 0, 0, 0, 0, 0]) };
    loop {}
}

fn map(len: u64, prot: u32) -> Result<u64, ()> {
    // SAFETY: anonymous mapping, no pointers.
    let r = unsafe { sc(sys::MAP, [len, prot as u64, 0, 0, 0, 0]) };
    if r < 0 { Err(()) } else { Ok(r as u64) }
}

fn unmap(addr: u64, len: u64) {
    // SAFETY: only called for ranges we mapped.
    unsafe { sc(sys::UNMAP, [addr, len, 0, 0, 0, 0]) };
}

fn protect(addr: u64, len: u64, prot: u32) {
    // SAFETY: only called for ranges we mapped.
    unsafe { sc(sys::MPROTECT, [addr, len, prot as u64, 0, 0, 0]) };
}

// ---- error reporting -------------------------------------------------------------------

static mut ERR: [u8; 192] = [0; 192];
static mut ERR_LEN: usize = 0;
static mut ERR_PENDING: bool = false;

/// Record an error message made of `parts`.
fn set_err(parts: &[&[u8]]) {
    // SAFETY: callers hold the loader lock (or run single-threaded at start-up).
    unsafe {
        let mut n = 0;
        for p in parts {
            let k = p.len().min(ERR.len() - 1 - n);
            ERR[n..n + k].copy_from_slice(&p[..k]);
            n += k;
        }
        ERR[n] = 0;
        ERR_LEN = n;
        ERR_PENDING = true;
    }
}

fn fatal() -> ! {
    // SAFETY: start-up is single-threaded; write takes a valid buffer.
    unsafe {
        for part in [&b"ld-rustos: "[..], &ERR[..ERR_LEN], &b"\n"[..]] {
            sc(sys::WRITE, [2, part.as_ptr() as u64, part.len() as u64, 0, 0, 0]);
        }
    }
    exit(127)
}

type Res<T> = Result<T, ()>;

// ---- loaded objects --------------------------------------------------------------------

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Tls {
    /// Address of the initialisation image (biased), its length, the total size and alignment (kept for the record).
    image: u64,
    filesz: u64,
    memsz: u64,
    align: u64,
}

#[derive(Clone, Copy)]
struct Obj {
    used: bool,
    relocated: bool,
    /// Loaded at start-up (never unloaded).
    pinned: bool,
    refs: u32,
    base: u64,
    map_start: u64,
    map_len: u64,
    obj: Object,
    name: [u8; MAX_NAME],
    name_len: usize,
    nsegs: usize,
    segs: [(u64, u64, u32); MAX_SEGS],
    tls: Option<Tls>,
    module: usize,
    deps: [u8; MAX_DEPS],
    ndeps: usize,
    /// Program header table in memory (biased) and its entry count, for `dl_iterate_phdr`.
    phdr: u64,
    phnum: u16,
}

const EMPTY: Obj = Obj {
    used: false,
    relocated: false,
    pinned: false,
    refs: 0,
    base: 0,
    map_start: 0,
    map_len: 0,
    obj: Object { base: 0, dynamic: dynlink::Dynamic { rela: 0, relasz: 0, jmprel: 0, pltrelsz: 0, symtab: 0, strtab: 0, hash: 0, gnu_hash: 0, init: 0, fini: 0, init_array: 0, init_arraysz: 0, fini_array: 0, fini_arraysz: 0 } },
    name: [0; MAX_NAME],
    name_len: 0,
    nsegs: 0,
    segs: [(0, 0, 0); MAX_SEGS],
    tls: None,
    module: 0,
    deps: [0; MAX_DEPS],
    ndeps: 0,
    phdr: 0,
    phnum: 0,
};

static mut OBJS: [Obj; MAX_OBJS] = [EMPTY; MAX_OBJS];
/// `dl_phdr_info.dlpi_adds/subs`: objects loaded / unloaded so far (unwinders cache on them).
static mut ADDS: u64 = 0;
static mut SUBS: u64 = 0;
/// Program's TLS (module 1) lives in the static block just below the thread pointer.
static mut PROG_TLS_BLOCK: u64 = 0;
static LOCK: AtomicBool = AtomicBool::new(false);

fn lock() {
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
    }
}
fn unlock() {
    LOCK.store(false, Ordering::Release);
}

fn objs() -> &'static mut [Obj; MAX_OBJS] {
    // SAFETY: access is serialised by LOCK / single-threaded start-up.
    unsafe { &mut OBJS }
}

fn find_by_name(name: &[u8]) -> Option<usize> {
    objs().iter().position(|o| o.used && &o.name[..o.name_len] == name)
}

fn module_in_use(m: usize) -> bool {
    m == 1 || objs().iter().any(|o| o.used && o.module == m)
}

fn alloc_module() -> Res<usize> {
    // Module ids index the per-thread vector; 1 is the program.
    (2..MAX_OBJS).find(|&m| !module_in_use(m)).ok_or(())
}

// ---- loading ---------------------------------------------------------------------------

/// Read a whole file into a fresh anonymous mapping: (address, mapped length, file length).
fn read_file(path: &[u8]) -> Res<(u64, u64, u64)> {
    // SAFETY: the path slice is valid for the call.
    let fd = unsafe { sc(sys::OPEN, [path.as_ptr() as u64, path.len() as u64, abi::open::READ as u64, 0, 0, 0]) };
    if fd < 0 {
        set_err(&[b"cannot open ", path]);
        return Err(());
    }
    let mut st = abi::Stat::default();
    // SAFETY: `st` is a valid out-pointer.
    if unsafe { sc(sys::FSTAT, [fd as u64, &mut st as *mut _ as u64, 0, 0, 0, 0]) } < 0 || st.size < 64 {
        // SAFETY: closing our own handle.
        unsafe { sc(sys::CLOSE, [fd as u64, 0, 0, 0, 0, 0]) };
        set_err(&[b"cannot stat ", path]);
        return Err(());
    }
    let len = st.size.next_multiple_of(4096);
    let buf = map(len, abi::prot::READ | abi::prot::WRITE).map_err(|_| set_err(&[b"out of memory"]))?;
    let mut got = 0u64;
    while got < st.size {
        // SAFETY: `buf..buf+len` is our mapping.
        let n = unsafe { sc(sys::READ, [fd as u64, buf + got, st.size - got, 0, 0, 0]) };
        if n <= 0 {
            break;
        }
        got += n as u64;
    }
    // SAFETY: closing our own handle.
    unsafe { sc(sys::CLOSE, [fd as u64, 0, 0, 0, 0, 0]) };
    if got != st.size {
        unmap(buf, len);
        set_err(&[b"short read of ", path]);
        return Err(());
    }
    Ok((buf, len, st.size))
}

/// Load `name` (and, recursively, its dependencies) if not loaded yet. Returns its slot.
/// `init_order` collects slots in dependency-first order for the initialisers.
fn load_tree(name: &[u8], init_order: &mut [usize; MAX_OBJS], n_init: &mut usize) -> Res<usize> {
    if let Some(i) = find_by_name(name) {
        objs()[i].refs += 1;
        return Ok(i);
    }
    if name.is_empty() || name.len() >= MAX_NAME {
        set_err(&[b"bad library name"]);
        return Err(());
    }
    let mut path = [0u8; MAX_NAME + 64];
    let plen = if name.contains(&b'/') {
        if name.len() > path.len() {
            set_err(&[b"path too long"]);
            return Err(());
        }
        path[..name.len()].copy_from_slice(name);
        name.len()
    } else {
        path[..LIB_DIR.len()].copy_from_slice(LIB_DIR);
        path[LIB_DIR.len()..LIB_DIR.len() + name.len()].copy_from_slice(name);
        LIB_DIR.len() + name.len()
    };
    let path = &path[..plen];
    let (buf, buf_len, file_len) = read_file(path)?;
    // SAFETY: `buf` holds `file_len` initialised bytes.
    let image = unsafe { core::slice::from_raw_parts(buf as *const u8, file_len as usize) };
    let r = map_object(name, path, image);
    unmap(buf, buf_len);
    let idx = r?;
    // Dependencies after registering this object, so cycles terminate.
    let dynamic = objs()[idx].obj;
    // SAFETY: the object is mapped; its dynamic section was parsed by `map_object`.
    let dyn_ptr = unsafe { find_dynamic_ptr(idx) };
    let mut deps = [0usize; MAX_DEPS];
    let mut nd = 0;
    // SAFETY: valid dynamic section of a mapped object.
    for off in unsafe { dynlink::needed(dyn_ptr as *const u64) } {
        // SAFETY: `off` indexes the object's string table.
        let dep = unsafe { dynamic.string(off) };
        if nd == MAX_DEPS {
            set_err(&[b"too many dependencies in ", name]);
            return Err(());
        }
        deps[nd] = load_tree(dep, init_order, n_init).map_err(|_| ())?;
        nd += 1;
    }
    let o = &mut objs()[idx];
    o.ndeps = nd;
    for i in 0..nd {
        o.deps[i] = deps[i] as u8;
    }
    o.refs += 1;
    init_order[*n_init] = idx;
    *n_init += 1;
    Ok(idx)
}

static mut DYN_PTRS: [u64; MAX_OBJS] = [0; MAX_OBJS];

unsafe fn find_dynamic_ptr(idx: usize) -> u64 {
    // SAFETY: written by map_object / start-up under the same lock.
    unsafe { DYN_PTRS[idx] }
}

fn free_slot() -> Res<usize> {
    objs().iter().position(|o| !o.used).ok_or_else(|| set_err(&[b"too many loaded objects"]))
}

/// Map a shared object's segments (still read/write) and register it.
fn map_object(name: &[u8], path: &[u8], image: &[u8]) -> Res<usize> {
    let e = elf::Elf::parse(image).map_err(|_| set_err(&[b"not a valid ELF file: ", path]))?;
    if e.kind != elf::Kind::Dyn || e.dynamic().is_none() {
        set_err(&[b"not a shared object: ", path]);
        return Err(());
    }
    let (lo, hi) = e.span().map_err(|_| set_err(&[b"bad segments in ", path]))?;
    let len = hi - lo;
    let start = map(len, abi::prot::READ | abi::prot::WRITE).map_err(|_| set_err(&[b"out of memory loading ", path]))?;
    let base = start.wrapping_sub(lo);
    let slot = free_slot()?;
    let mut o = EMPTY;
    o.used = true;
    o.base = base;
    o.map_start = start;
    o.map_len = len;
    o.name[..name.len()].copy_from_slice(name);
    o.name_len = name.len();
    for seg in e.segments() {
        let seg = seg.map_err(|_| set_err(&[b"bad segment in ", path]))?;
        if seg.memsz == 0 {
            continue;
        }
        // SAFETY: the destination lies inside our fresh mapping; the source was validated by `segments`.
        unsafe { core::ptr::copy_nonoverlapping(e.segment_data(&seg).as_ptr(), (base + seg.vaddr) as *mut u8, seg.filesz as usize) };
        if o.nsegs < MAX_SEGS {
            let first = (base + seg.vaddr) & !0xFFF;
            let end = (base + seg.vaddr + seg.memsz).next_multiple_of(4096);
            let mut prot = abi::prot::READ;
            if seg.flags & elf::PF_W != 0 {
                prot |= abi::prot::WRITE;
            }
            if seg.flags & elf::PF_X != 0 {
                prot |= abi::prot::EXEC;
            }
            o.segs[o.nsegs] = (first, end - first, prot);
            o.nsegs += 1;
        }
    }
    if let Some(v) = e.phdr_vaddr() {
        o.phdr = base + v;
        o.phnum = e.phnum as u16;
    }
    if let Some(t) = e.tls() {
        o.tls = Some(Tls { image: base + t.vaddr, filesz: t.filesz, memsz: t.memsz, align: t.align });
        o.module = alloc_module()?;
    }
    let (dv, _) = e.dynamic().unwrap();
    let dyn_ptr = base + dv;
    // SAFETY: the dynamic section was just copied into the mapping.
    o.obj = unsafe { Object::new(base, dyn_ptr) };
    // SAFETY: serialised by the loader lock.
    unsafe {
        DYN_PTRS[slot] = dyn_ptr;
        ADDS += 1;
    }
    objs()[slot] = o;
    Ok(slot)
}

// ---- relocation ------------------------------------------------------------------------

/// Resolve symbol `idx` of object `from`; returns (defining slot, symbol).
fn resolve(from: usize, idx: u32) -> Res<Option<(usize, Sym)>> {
    let f = objs()[from].obj;
    // SAFETY: `idx` comes from a relocation of a fully mapped object.
    let s = unsafe { f.sym(idx) };
    if s.bind() == 0 && s.is_defined() {
        return Ok(Some((from, s))); // local symbol
    }
    // SAFETY: as above.
    let name = unsafe { f.string(s.name as u64) };
    for (i, o) in objs().iter().enumerate() {
        if !o.used {
            continue;
        }
        // SAFETY: every used object is fully mapped.
        if let Some(d) = unsafe { o.obj.lookup(name) } {
            return Ok(Some((i, d)));
        }
    }
    if s.bind() == dynlink::STB_WEAK {
        return Ok(None);
    }
    set_err(&[b"undefined symbol: ", name]);
    Err(())
}

fn relocate(idx: usize) -> Res<()> {
    let o = objs()[idx];
    let d = o.obj.dynamic;
    for (table, size) in [(d.rela, d.relasz), (d.jmprel, d.pltrelsz)] {
        if table == 0 {
            continue;
        }
        let rels = (o.base + table) as *const Rela;
        for i in 0..(size / 24) as usize {
            // SAFETY: the table lies inside the mapped object.
            let r = unsafe { rels.add(i).read_unaligned() };
            let loc = (o.base + r.offset) as *mut u64;
            let value: u64 = match r.kind() {
                dynlink::R_X86_64_NONE => continue,
                dynlink::R_X86_64_RELATIVE => o.base.wrapping_add(r.addend as u64),
                dynlink::R_X86_64_64 | dynlink::R_X86_64_GLOB_DAT | dynlink::R_X86_64_JUMP_SLOT => match resolve(idx, r.sym())? {
                    Some((di, s)) => {
                        let v = objs()[di].base.wrapping_add(s.value);
                        if r.kind() == dynlink::R_X86_64_64 { v.wrapping_add(r.addend as u64) } else { v }
                    }
                    None => 0,
                },
                dynlink::R_X86_64_DTPMOD64 => {
                    if r.sym() == 0 {
                        if o.module == 0 { 1 } else { o.module as u64 }
                    } else {
                        match resolve(idx, r.sym())? {
                            Some((di, _)) => if objs()[di].module == 0 { 1 } else { objs()[di].module as u64 },
                            None => 0,
                        }
                    }
                }
                dynlink::R_X86_64_DTPOFF64 => match r.sym() {
                    0 => r.addend as u64,
                    sy => match resolve(idx, sy)? {
                        Some((_, s)) => s.value.wrapping_add(r.addend as u64),
                        None => 0,
                    },
                },
                k => {
                    set_err(&[b"unsupported relocation type in ", &o.name[..o.name_len]]);
                    let _ = k;
                    return Err(());
                }
            };
            // SAFETY: `loc` is a writable word of the object (still mapped read/write).
            unsafe { loc.write_unaligned(value) };
        }
    }
    objs()[idx].relocated = true;
    Ok(())
}

/// Apply the final page protections of a freshly relocated object.
fn seal(idx: usize) {
    let o = objs()[idx];
    for &(addr, len, prot) in &o.segs[..o.nsegs] {
        if prot != abi::prot::READ | abi::prot::WRITE {
            protect(addr, len, prot);
        }
    }
}

fn call_init(idx: usize) {
    let o = objs()[idx];
    let d = o.obj.dynamic;
    // SAFETY: init functions are code in the (now executable) object.
    unsafe {
        if d.init != 0 {
            let f: extern "C" fn() = core::mem::transmute(o.base + d.init);
            f();
        }
        let arr = (o.base + d.init_array) as *const u64;
        if d.init_array != 0 {
            for i in 0..(d.init_arraysz / 8) as usize {
                let f: extern "C" fn() = core::mem::transmute(arr.add(i).read());
                f();
            }
        }
    }
}

fn call_fini(idx: usize) {
    let o = objs()[idx];
    let d = o.obj.dynamic;
    // SAFETY: as for `call_init`; finalisers run in reverse array order, then DT_FINI.
    unsafe {
        let arr = (o.base + d.fini_array) as *const u64;
        if d.fini_array != 0 {
            for i in (0..(d.fini_arraysz / 8) as usize).rev() {
                let f: extern "C" fn() = core::mem::transmute(arr.add(i).read());
                f();
            }
        }
        if d.fini != 0 {
            let f: extern "C" fn() = core::mem::transmute(o.base + d.fini);
            f();
        }
    }
}

/// Relocate, seal and initialise the objects listed (dependencies first).
fn finish(order: &[usize]) -> Res<()> {
    for &i in order {
        if !objs()[i].relocated {
            relocate(i)?;
        }
    }
    for &i in order {
        if objs()[i].map_len != 0 {
            seal(i); // the program and the interpreter were mapped by the kernel
        }
    }
    for &i in order {
        // The program's own initialisers belong to its start-up code.
        if i != 0 {
            call_init(i);
        }
    }
    Ok(())
}

// ---- thread-local storage --------------------------------------------------------------

fn read_tp() -> u64 {
    let tp: u64;
    // SAFETY: fs:0 holds the thread pointer once TLS is set up (we do that at start-up).
    unsafe { asm!("mov {}, fs:0", out(reg) tp, options(nostack, readonly, preserves_flags)) };
    tp
}

/// Build the bootstrap TCB (with the program's static TLS block, as `std` lays it out) so TLS
/// works in libraries' initialisers and in programs without their own TLS set-up.
fn bootstrap_tls(info: &StartInfo) {
    let align = info.tls_align.max(1);
    let blk = info.tls_memsz.next_multiple_of(align);
    let tp_align = align.max(8);
    let size = (blk + tp_align + 16).next_multiple_of(4096);
    let Ok(base) = map(size, abi::prot::READ | abi::prot::WRITE) else {
        set_err(&[b"out of memory for TLS"]);
        fatal()
    };
    let tp = (base + blk).next_multiple_of(tp_align);
    // SAFETY: inside the fresh zeroed mapping.
    unsafe {
        if info.tls_filesz > 0 {
            core::ptr::copy_nonoverlapping(info.tls_addr as *const u8, (tp - blk) as *mut u8, info.tls_filesz as usize);
        }
        (tp as *mut u64).write(tp);
        PROG_TLS_BLOCK = blk;
        sc(sys::SET_FS_BASE, [tp, 0, 0, 0, 0, 0]);
    }
}

#[repr(C)]
pub struct TlsIndex {
    module: u64,
    offset: u64,
}

/// General-dynamic TLS access. The per-thread vector lives at `tp+8` (the word after the
/// self-pointer); blocks of modules above 1 are allocated on first use.
///
/// # Safety
/// `ti` must be a pointer to a valid `TlsIndex` produced by the linker.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __tls_get_addr(ti: *const TlsIndex) -> *mut u8 {
    // SAFETY: per the contract and the TCB layout described above.
    unsafe {
        let (module, offset) = ((*ti).module as usize, (*ti).offset);
        let tp = read_tp();
        if module == 1 {
            return (tp - PROG_TLS_BLOCK + offset) as *mut u8;
        }
        let slot = (tp + 8) as *mut u64;
        let mut dtv = slot.read() as *mut u64;
        if dtv.is_null() {
            let Ok(p) = map(4096, abi::prot::READ | abi::prot::WRITE) else { exit(127) };
            dtv = p as *mut u64;
            slot.write(p);
        }
        let mut block = dtv.add(module).read();
        if block == 0 {
            let Some(t) = objs().iter().find(|o| o.used && o.module == module).and_then(|o| o.tls) else { exit(127) };
            let Ok(p) = map(t.memsz.next_multiple_of(4096).max(4096), abi::prot::READ | abi::prot::WRITE) else { exit(127) };
            core::ptr::copy_nonoverlapping(t.image as *const u8, p as *mut u8, t.filesz as usize);
            block = p;
            dtv.add(module).write(block);
        }
        (block + offset) as *mut u8
    }
}

// ---- entry -----------------------------------------------------------------------------

global_asm!(
    ".globl _start",
    ".type _start,@function",
    "_start:",
    "mov r12, rdi",
    "mov r13, rsi",
    "mov r14, rdx",
    "mov r15, rcx",
    "lea r8, [rip + _DYNAMIC]",
    "sub rsp, 8",
    "call ld_main",
    "add rsp, 8",
    "mov rdi, r12",
    "mov rsi, r13",
    "mov rdx, r14",
    "mov rcx, r15",
    "jmp rax",
);

/// Runs on the program's stack; returns the program entry point.
///
/// # Safety
/// Only called from `_start` with the kernel's `StartInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ld_main(_argc: u64, _argv: u64, _envp: u64, info: *const StartInfo, own_dyn: u64) -> u64 {
    // SAFETY: the kernel passes a valid StartInfo; `_DYNAMIC` is our own dynamic section.
    unsafe {
        let info = &*info;
        if dynlink::relocate_self(info.interp_base, own_dyn).is_err() {
            exit(127);
        }
        let mut order = [0usize; MAX_OBJS];
        let mut n = 0;
        // 0 = program, 1 = this interpreter.
        let mut p = EMPTY;
        p.used = true;
        p.pinned = true;
        p.relocated = false;
        p.base = info.load_base;
        p.obj = Object::new(info.load_base, info.dynamic);
        p.module = 0;
        p.refs = 1;
        p.phdr = info.phdr;
        p.phnum = info.phnum as u16;
        OBJS[0] = p;
        DYN_PTRS[0] = info.dynamic;
        let mut me = EMPTY;
        me.used = true;
        me.pinned = true;
        me.relocated = true;
        me.base = info.interp_base;
        me.obj = Object::new(info.interp_base, own_dyn);
        me.name[..SELF_NAME.len()].copy_from_slice(SELF_NAME);
        me.name_len = SELF_NAME.len();
        me.refs = 1;
        me.phdr = info.interp_phdr;
        me.phnum = info.interp_phnum as u16;
        OBJS[1] = me;
        ADDS = 2;
        DYN_PTRS[1] = own_dyn;

        bootstrap_tls(info);

        for off in dynlink::needed(info.dynamic as *const u64) {
            let name = OBJS[0].obj.string(off);
            if load_tree(name, &mut order, &mut n).is_err() {
                fatal();
            }
        }
        // The program is relocated together with the libraries (its text is already
        // protected; relocation targets such as the GOT lie in writable segments), and all
        // of it before any initialiser runs.
        order[n] = 0;
        n += 1;
        if finish(&order[..n]).is_err() {
            fatal();
        }
        for o in OBJS.iter_mut().filter(|o| o.used) {
            o.pinned = true; // start-up libraries are never unloaded
        }
        info.entry
    }
}

// ---- dlopen & friends ------------------------------------------------------------------

fn cstr<'a>(p: *const c_char) -> &'a [u8] {
    // SAFETY: C string supplied by the caller.
    unsafe { core::slice::from_raw_parts(p as *const u8, dynlink::c_len(p as *const u8)) }
}

/// Open a shared object. `path == NULL` returns a handle for the main program.
///
/// # Safety
/// `path` must be NULL or a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlopen(path: *const c_char, _flags: c_int) -> *mut c_void {
    lock();
    // SAFETY: the loader lock is held.
    unsafe { ERR_PENDING = false };
    let r = (|| -> Res<usize> {
        if path.is_null() {
            return Ok(0);
        }
        let mut order = [0usize; MAX_OBJS];
        let mut n = 0;
        let idx = load_tree(cstr(path), &mut order, &mut n)?;
        let fresh: &[usize] = &order[..n];
        finish(fresh)?;
        Ok(idx)
    })();
    unlock();
    match r {
        Ok(i) => (i + 1) as *mut c_void,
        Err(()) => core::ptr::null_mut(),
    }
}

/// Look up `name` in `handle` (and its dependencies), or in the global scope when `handle`
/// is NULL (`RTLD_DEFAULT`).
///
/// # Safety
/// `name` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void {
    lock();
    let name = cstr(name);
    let mut found = core::ptr::null_mut();
    let in_obj = |i: usize| -> Option<*mut c_void> {
        let o = &objs()[i];
        // SAFETY: used objects are fully mapped.
        unsafe { o.obj.lookup(name) }.map(|s| o.base.wrapping_add(s.value) as *mut c_void)
    };
    if handle.is_null() {
        found = (0..MAX_OBJS).filter(|&i| objs()[i].used).find_map(in_obj).unwrap_or(found);
    } else {
        let h = handle as usize - 1;
        if h < MAX_OBJS && objs()[h].used {
            let mut stack = [0usize; MAX_OBJS];
            let mut seen = [false; MAX_OBJS];
            let mut sp = 1;
            stack[0] = h;
            seen[h] = true;
            while sp > 0 && found.is_null() {
                sp -= 1;
                let i = stack[sp];
                if let Some(a) = in_obj(i) {
                    found = a;
                    break;
                }
                for k in 0..objs()[i].ndeps {
                    let d = objs()[i].deps[k] as usize;
                    if !seen[d] {
                        seen[d] = true;
                        stack[sp] = d;
                        sp += 1;
                    }
                }
            }
        }
    }
    if found.is_null() {
        set_err(&[b"undefined symbol: ", name]);
    }
    unlock();
    found
}

fn release(idx: usize) {
    let o = &mut objs()[idx];
    if o.pinned || o.refs == 0 {
        return;
    }
    o.refs -= 1;
    if o.refs > 0 {
        return;
    }
    call_fini(idx);
    let (start, len) = (objs()[idx].map_start, objs()[idx].map_len);
    let deps = objs()[idx].deps;
    let nd = objs()[idx].ndeps;
    objs()[idx] = EMPTY;
    // SAFETY: the loader lock is held.
    unsafe { SUBS += 1 };
    unmap(start, len);
    for k in 0..nd {
        release(deps[k] as usize);
    }
}

/// Drop a reference to an object; unloads it (running finalisers) when the last one goes.
///
/// # Safety
/// `handle` must come from `dlopen`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dlclose(handle: *mut c_void) -> c_int {
    lock();
    let h = (handle as usize).wrapping_sub(1);
    let ok = h < MAX_OBJS && objs()[h].used;
    if ok {
        release(h);
    }
    unlock();
    if ok { 0 } else { -1 }
}

/// The last error as a C string, or NULL if there was none since the previous call.
#[unsafe(no_mangle)]
pub extern "C" fn dlerror() -> *const c_char {
    lock();
    // SAFETY: lock held; ERR is NUL-terminated by `set_err`.
    let r = unsafe {
        if ERR_PENDING {
            ERR_PENDING = false;
            ERR.as_ptr() as *const c_char
        } else {
            core::ptr::null()
        }
    };
    unlock();
    r
}

// ---- object introspection ------------------------------------------------------------------

/// Call `cb` for every loaded object, the program first (`dl_iterate_phdr(3)`); stops at the
/// first non-zero return. The callbacks run on a snapshot taken under the loader lock, without
/// holding it, so a callback (an unwinder running in a signal handler, say) cannot deadlock
/// against a `dlopen` on the same thread.
///
/// # Safety
/// `cb` must be a valid callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dl_iterate_phdr(cb: dynlink::DlIterateCallback, data: *mut u8) -> c_int {
    let mut snap: [(u64, *const u8, u64, u16, usize, u64); MAX_OBJS] = [(0, core::ptr::null(), 0, 0, 0, 0); MAX_OBJS];
    let mut n = 0;
    lock();
    // SAFETY: the loader lock is held.
    let (adds, subs) = unsafe { (ADDS, SUBS) };
    for (i, o) in objs().iter().enumerate().filter(|(_, o)| o.used && o.phnum != 0) {
        // TLS module ids: 1 is the program's static block (slot 0), libraries have their own.
        // SAFETY: recorded program headers of a mapped object.
        let prog_tls = i == 0 && unsafe { dynlink::phdrs(o.phdr, o.phnum as u64) }.iter().any(|p| p.kind == dynlink::PT_TLS);
        let modid = if prog_tls { 1 } else { o.module };
        snap[n] = (o.base, o.name.as_ptr(), o.phdr, o.phnum, modid, 0);
        n += 1;
    }
    unlock();
    for &(base, name, phdr, phnum, modid, _) in &snap[..n] {
        let mut info = dynlink::DlPhdrInfo {
            addr: base,
            name,
            phdr: phdr as *const dynlink::Phdr,
            phnum,
            adds,
            subs,
            tls_modid: modid,
            tls_data: core::ptr::null_mut(),
        };
        // SAFETY: the caller's callback; `info` is valid for the call.
        let r = unsafe { cb(&mut info, core::mem::size_of::<dynlink::DlPhdrInfo>(), data) };
        if r != 0 {
            return r;
        }
    }
    0
}

/// `dladdr(3)`: the object containing `addr` and the nearest exported symbol at or below it.
/// Returns 0 if no loaded object contains the address.
///
/// # Safety
/// `info` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dladdr(addr: *const c_void, info: *mut dynlink::DlInfo) -> c_int {
    let a = addr as u64;
    lock();
    let mut found = 0;
    for o in objs().iter().filter(|o| o.used) {
        // SAFETY: recorded program headers of a mapped object.
        let hit = unsafe { dynlink::phdrs(o.phdr, o.phnum as u64) }
            .iter()
            .any(|p| p.kind == dynlink::PT_LOAD && (o.base.wrapping_add(p.vaddr)..o.base.wrapping_add(p.vaddr + p.memsz)).contains(&a));
        if !hit {
            continue;
        }
        // SAFETY: the object is mapped with valid symbol tables; `info` per the contract.
        unsafe {
            let (sname, saddr) = o.obj.nearest_symbol(a).map_or((core::ptr::null(), 0), |(n, s)| (n.as_ptr(), s));
            info.write(dynlink::DlInfo { fname: o.name.as_ptr(), fbase: o.base, sname, saddr });
        }
        found = 1;
        break;
    }
    unlock();
    found
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    set_err(&[b"internal error"]);
    fatal()
}
