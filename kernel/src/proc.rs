//! Processes: an address space plus one initial thread, started from an ELF image.

use crate::mem::phys_to_virt;
use crate::sched::{self, Task};
use crate::sync::{IrqLock, WaitQueue};
use crate::vfs::{FileOps, HandleTable};
use crate::vmm::{AddressSpace, USER_END};
use abi::Errno;
use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use crate::sync::SpinLock as Mutex;
use x86_64::structures::paging::PageTableFlags as F;

pub const USER_STACK_TOP: u64 = 0x0000_7fff_ffff_0000;
/// Reserved stack size; only the top `USER_STACK_EAGER` bytes are mapped up front, the rest is
/// filled in by page faults as the stack grows.
pub const USER_STACK_SIZE: u64 = 8 * 1024 * 1024;
const USER_STACK_EAGER: u64 = 128 * 1024;
const STACK_GUARD: u64 = 1024 * 1024;

pub struct Process {
    pub pid: u64,
    /// Parent pid; orphans are reparented to init (pid 1). 0 = no parent.
    pub ppid: AtomicU64,
    pub name: Mutex<String>,
    /// Process group and session ids (a new process joins its parent's, see `spawn`).
    pub pgid: AtomicU64,
    pub sid: AtomicU64,
    /// Signal that terminated (or is about to terminate) the process; 0 = none. The exit status
    /// is then `128 + sig`.
    pub term_sig: AtomicU32,
    /// Signal dispositions, indexed by signal number (see `signal.rs`).
    pub sigact: IrqLock<[abi::SigAction; crate::signal::NSIG]>,
    /// Signals sent to the process that no thread has taken yet (bit n = signal n).
    pub sig_pending: AtomicU64,
    pub aspace: AddressSpace,
    pub handles: crate::sync::Mutex<HandleTable>,
    pub cwd: Mutex<String>,
    /// The *effective* user and group: what every permission check uses. Inherited by children;
    /// a set-user-id program file replaces it (`exec_cred`).
    pub cred: Mutex<abi::perm::Cred>,
    /// The *real* user and group: who started the program. Differs from `cred` only inside a
    /// set-user-id program (which uses it to decide what its caller may do).
    pub real: Mutex<abi::perm::Cred>,
    /// Exit status once the process has exited (it stays in the table as a zombie until reaped).
    pub exit: IrqLock<Option<i32>>,
    /// All live threads (the first is the initial one). Cleared when the process exits.
    threads: IrqLock<Vec<Arc<Task>>>,
    /// Set by whoever starts tearing the process down; late arrivals just end their thread.
    exiting: AtomicBool,
    /// Every mapped area (ELF segments, stack, `map`/`mmap` regions); see `umem.rs`.
    pub vmas: crate::sync::Mutex<crate::umem::Vmas>,
    /// Resident pages (frames in the page tables, not counting the shared zero page).
    pub rss: AtomicU64,
    /// Processor time its threads have used (`/sys/procstat`), in nanoseconds.
    pub cpu_ns: AtomicU64,
    /// Cap on the total size of `vmas` in bytes (`u64::MAX` = none); inherited by children.
    pub mem_limit: AtomicU64,
    /// Offered (`/dev/oom`) to be ended first when memory runs out.
    pub oom_first: AtomicBool,
    /// What the running program was started with (`START_INFO`), and the absolute path of its
    /// file (`EXE_PATH`; empty for programs started from memory). Replaced by `exec`.
    pub start: Mutex<abi::StartInfo>,
    pub exe: Mutex<String>,
}

pub const MMAP_BASE: u64 = 0x0000_1000_0000_0000;

static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static TABLE: Mutex<BTreeMap<u64, Arc<Process>>> = Mutex::new(BTreeMap::new());

/// Process of the running task, if it is a user task.
pub fn current() -> Option<Arc<Process>> {
    sched::current().process.lock().clone()
}

pub fn get(pid: u64) -> Option<Arc<Process>> {
    TABLE.lock().get(&pid).cloned()
}

/// Called by the scheduler (interrupts off) when `next` is about to run.
pub fn on_switch(next: &Arc<Task>) {
    crate::gdt::set_rsp0(next.kstack_top());
    match &*next.process.lock() {
        Some(p) => p.aspace.activate(),
        None => crate::vmm::activate_root(crate::vmm::kernel_root()),
    }
    // FS base is only ever user-chosen (canonical, below USER_END), so this cannot fault.
    x86_64::registers::model_specific::FsBase::write(x86_64::VirtAddr::new(next.fs_base()));
}

impl Process {
    pub fn thread_count(&self) -> usize {
        self.threads.lock().len()
    }
}

pub fn processes() -> Vec<Arc<Process>> {
    TABLE.lock().values().cloned().collect()
}

pub struct ProcInfo {
    pub pid: u64,
    pub ppid: u64,
    pub uid: u32,
    pub state: &'static str,
    pub name: String,
}

pub fn list() -> Vec<ProcInfo> {
    TABLE
        .lock()
        .values()
        .map(|p| ProcInfo {
            pid: p.pid,
            ppid: p.ppid.load(Ordering::Relaxed),
            uid: p.real.lock().uid,
            state: if p.exit.lock().is_some() { "zombie" } else { "running" },
            name: p.name.lock().clone(),
        })
        .collect()
}

global_asm!(
    r#"
    .global enter_user
    // enter_user(rip [rdi], rsp [rsi], a0 [rdx], a1 [rcx], a2 [r8], a3 [r9]) -> !
    enter_user:
        push 0x23        // ss  (user data | RPL3)
        push rsi         // rsp
        push 0x202       // rflags: IF
        push 0x2b        // cs  (user code | RPL3)
        push rdi         // rip
        mov rdi, rdx
        mov rsi, rcx
        mov rdx, r8
        mov rcx, r9
        xor eax, eax
        xor ebx, ebx
        xor ebp, ebp
        xor r8d, r8d
        xor r9d, r9d
        xor r10d, r10d
        xor r11d, r11d
        xor r12d, r12d
        xor r13d, r13d
        xor r14d, r14d
        xor r15d, r15d
        iretq
    "#
);

global_asm!(
    r#"
    .global enter_user_regs
    // enter_user_regs(frame [rdi]: &SyscallFrame) -> !   (the forked child's first return to user mode)
    enter_user_regs:
        push 0x23
        push qword ptr [rdi + 120]   // rsp
        mov rax, [rdi + 112]         // rflags (user bits only), IF set
        and rax, 0xCD5
        or rax, 0x202
        push rax
        push 0x2b
        push qword ptr [rdi + 104]   // rip
        mov r15, [rdi]
        mov r14, [rdi + 8]
        mov r13, [rdi + 16]
        mov r12, [rdi + 24]
        mov r10, [rdi + 32]
        mov r9, [rdi + 40]
        mov r8, [rdi + 48]
        mov rbp, [rdi + 56]
        mov rsi, [rdi + 72]
        mov rdx, [rdi + 80]
        mov rbx, [rdi + 88]
        mov rcx, [rdi + 104]
        mov r11, [rdi + 112]
        xor eax, eax                 // fork() returns 0 in the child
        mov rdi, [rdi + 64]
        iretq
    "#
);

unsafe extern "C" {
    fn enter_user_regs(frame: *const crate::syscall::SyscallFrame) -> !;
    fn enter_user(rip: u64, rsp: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> !;
}

/// Copy `data` into `aspace` at `va` (pages must be mapped), via the HHDM.
fn write_to(aspace: &AddressSpace, va: u64, data: &[u8]) -> Result<(), Errno> {
    let mut done = 0;
    while done < data.len() {
        let a = va + done as u64;
        let (phys, _) = aspace.translate(a).ok_or(Errno::Fault)?;
        let n = (4096 - (a & 0xFFF) as usize).min(data.len() - done);
        // SAFETY: `phys` is a frame owned by `aspace`, mapped in the HHDM; `n` stays within the page.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(done), phys_to_virt(phys) as *mut u8, n) };
        done += n;
    }
    Ok(())
}

fn map_fresh(aspace: &AddressSpace, page: u64, flags: F) -> Result<(), Errno> {
    match aspace.translate(page) {
        Some((_, old)) => {
            // Page shared by two segments: merge permissions.
            let mut merged = old | flags;
            if flags.contains(F::NO_EXECUTE) && !old.contains(F::NO_EXECUTE) {
                merged.remove(F::NO_EXECUTE);
            }
            aspace.protect(page, merged).map_err(|_| Errno::Fault)
        }
        None => {
            let frame = crate::pmm::alloc_frame().ok_or(Errno::NoMem)?;
            aspace.map(page, frame, flags).map_err(|_| {
                crate::pmm::free_frame(frame);
                Errno::NoMem
            })
        }
    }
}

/// Pick a random page-aligned load base for a position-independent image spanning `span`
/// bytes. The range lies between 4 GiB and `MMAP_BASE`, so it never collides with `map` or
/// the stack; the caller still checks the VMA map for overlaps.
fn pick_base(span: u64, vmas: &crate::umem::Vmas) -> Result<u64, Errno> {
    let lo = 0x1_0000_0000u64;
    let pages = MMAP_BASE.saturating_sub(lo + span) / 4096;
    if pages == 0 {
        return Err(Errno::NoMem);
    }
    for _ in 0..16 {
        let base = lo + (crate::entropy::u64() % pages) * 4096;
        if vmas.is_free(base, span) {
            return Ok(base);
        }
    }
    Err(Errno::NoMem)
}

/// Map the `PT_LOAD` segments of `elf` at `bias` into `aspace`.
/// Where a program's bytes come from: a slice in memory, or a file read on demand (so a 40 MiB
/// program does not need a 40 MiB kernel heap allocation).
pub trait ImageSource {
    fn len(&self) -> u64;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), Errno>;
    /// Absolute path of the file the image comes from ("" for an image in memory).
    fn path(&self) -> &str {
        ""
    }
}

impl ImageSource for [u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), Errno> {
        let end = off.checked_add(buf.len() as u64).filter(|&e| e <= <[u8]>::len(self) as u64).ok_or(Errno::NoExec)?;
        buf.copy_from_slice(&self[off as usize..end as usize]);
        Ok(())
    }
}

impl ImageSource for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), Errno> {
        self.as_slice().read_at(off, buf)
    }
}

/// A regular file opened for `exec`/`spawn`, with its canonical path (`vfs::open_exec`).
pub struct FileImage(pub Arc<dyn crate::vfs::Inode>, pub String);

impl ImageSource for FileImage {
    fn len(&self) -> u64 {
        self.0.size()
    }
    fn path(&self) -> &str {
        &self.1
    }
    fn read_at(&self, mut off: u64, mut buf: &mut [u8]) -> Result<(), Errno> {
        while !buf.is_empty() {
            let n = self.0.read_at(off, buf)?;
            if n == 0 {
                return Err(Errno::NoExec);
            }
            off += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

/// How much of a program's start is read to parse its headers (program headers and `PT_INTERP`
/// must lie inside it; every linker we use puts them first).
const ELF_HEAD: u64 = 1 << 20;
/// Read first: the headers of every linker we use fit in it.
const ELF_FIRST: u64 = 4096;

/// The start of a program, as far as its headers reach. It is kept small because every start in
/// progress holds one in the kernel heap, and starts queue up behind the disk: at 1 MiB each,
/// thirty of them used up the heap.
fn read_head<I: ImageSource + ?Sized>(image: &I) -> Result<Vec<u8>, Errno> {
    let mut head = alloc::vec![0u8; image.len().min(ELF_FIRST) as usize];
    image.read_at(0, &mut head)?;
    let complete = elf::Elf::parse_prefix(&head, image.len()).is_ok_and(|e| e.interp().is_ok());
    if !complete && image.len() > ELF_FIRST {
        let len = image.len().min(ELF_HEAD) as usize;
        head.try_reserve_exact(len - head.len()).map_err(|_| Errno::NoMem)?;
        head.resize(len, 0);
        image.read_at(0, &mut head)?;
    }
    Ok(head)
}

fn map_segments<I: ImageSource + ?Sized>(aspace: &AddressSpace, vmas: &mut crate::umem::Vmas, elf: &elf::Elf, image: &I, bias: u64) -> Result<(), Errno> {
    for seg in elf.segments() {
        let seg = seg.map_err(|_| Errno::NoExec)?;
        if seg.memsz == 0 {
            continue;
        }
        let vaddr = seg.vaddr.checked_add(bias).ok_or(Errno::NoExec)?;
        if vaddr < 0x1000 || vaddr.checked_add(seg.memsz).is_none_or(|e| e > USER_END - 0x1000_0000_0000) {
            return Err(Errno::NoExec);
        }
        let mut flags = F::USER_ACCESSIBLE;
        if seg.flags & elf::PF_W != 0 {
            flags |= F::WRITABLE;
        }
        if seg.flags & elf::PF_X == 0 {
            flags |= F::NO_EXECUTE;
        }
        let first = vaddr & !0xFFF;
        let last = (vaddr + seg.memsz - 1) & !0xFFF;
        let mut prot = abi::prot::READ;
        if seg.flags & elf::PF_W != 0 {
            prot |= abi::prot::WRITE;
        }
        if seg.flags & elf::PF_X != 0 {
            prot |= abi::prot::EXEC;
        }
        Process::vmas_add_merged(vmas, first, last + 4096 - first, prot);
        let mut page = first;
        while page <= last {
            map_fresh(aspace, page, flags)?;
            page += 4096;
        }
        // Copy the file contents in chunks.
        let mut buf = alloc::vec![0u8; seg.filesz.min(64 * 1024) as usize];
        let mut done = 0u64;
        while done < seg.filesz {
            let n = (seg.filesz - done).min(buf.len() as u64) as usize;
            image.read_at(seg.offset + done, &mut buf[..n])?;
            write_to(aspace, vaddr + done, &buf[..n])?;
            done += n as u64;
        }
    }
    Ok(())
}

/// Map an ELF program into `aspace`; returns the initial `rip` and the `StartInfo`.
///
/// `ET_EXEC` images load at their linked addresses. `ET_DYN` (PIE) images get a random base
/// (ASLR) and are *not* relocated here: the program relocates itself (static-PIE) or, once
/// a program with `PT_INTERP` gets its interpreter (`rustos-ld`) mapped as a second image and
/// starts there; the interpreter relocates, loads the `DT_NEEDED` libraries and jumps to
/// `StartInfo.entry`.
fn load_elf<I: ImageSource + ?Sized>(aspace: &AddressSpace, vmas: &mut crate::umem::Vmas, image: &I) -> Result<(u64, abi::StartInfo), Errno> {
    let head = read_head(image)?;
    let elf = elf::Elf::parse_prefix(&head, image.len()).map_err(|_| Errno::NoExec)?;
    let bias = match elf.kind {
        elf::Kind::Exec => 0,
        elf::Kind::Dyn => {
            let (lo, hi) = elf.span().map_err(|_| Errno::NoExec)?;
            // `lo` is normally 0; the bias maps link address `lo` to `base`.
            pick_base(hi - lo, vmas)?.wrapping_sub(lo)
        }
    };
    map_segments(aspace, vmas, &elf, image, bias)?;
    let entry = elf.entry.checked_add(bias).ok_or(Errno::NoExec)?;
    let mut info = abi::StartInfo { abi_version: abi::ABI_VERSION, load_base: bias, entry, ..Default::default() };
    let mut start = entry;
    if let Some(path) = elf.interp().map_err(|_| Errno::NoExec)? {
        let path = core::str::from_utf8(path).map_err(|_| Errno::NoExec)?;
        // Streamed from the file like the program itself, not held in the heap.
        let (inode, canon) = crate::vfs::open_exec(abi::perm::Cred::ROOT, "/", path).map_err(|_| Errno::NoExec)?;
        let img = FileImage(inode, canon);
        let ihead = read_head(&img)?;
        let ielf = elf::Elf::parse_prefix(&ihead, img.len()).map_err(|_| Errno::NoExec)?;
        // The interpreter must itself be position independent and interpreter-free.
        if ielf.kind != elf::Kind::Dyn || ielf.interp().map_err(|_| Errno::NoExec)?.is_some() {
            return Err(Errno::NoExec);
        }
        let (lo, hi) = ielf.span().map_err(|_| Errno::NoExec)?;
        let ibias = pick_base(hi - lo, vmas)?.wrapping_sub(lo);
        map_segments(aspace, vmas, &ielf, &img, ibias)?;
        info.interp_base = ibias;
        info.interp_phdr = ielf.phdr_vaddr().map_or(0, |v| v + ibias);
        info.interp_phnum = ielf.phnum as u64;
        start = ielf.entry.checked_add(ibias).ok_or(Errno::NoExec)?;
    }
    if let Some(t) = elf.tls() {
        info.tls_addr = t.vaddr + bias;
        info.tls_filesz = t.filesz;
        info.tls_memsz = t.memsz;
        info.tls_align = t.align;
    }
    info.phdr = elf.phdr_vaddr().map_or(0, |v| v + bias);
    info.phent = 56;
    info.phnum = elf.phnum as u64;
    info.dynamic = elf.dynamic().map_or(0, |(v, _)| v + bias);
    Ok((start, info))
}

/// Build the initial user stack: strings, `StartInfo`, `envp[]`, `argv[]`. Fills in the argument
/// fields of `info`; returns (sp, argv, envp, info).
fn setup_stack(aspace: &AddressSpace, vmas: &mut crate::umem::Vmas, args: &[String], env: &[String], info: &mut abi::StartInfo) -> Result<(u64, u64, u64, u64), Errno> {
    let _ = vmas.insert(USER_STACK_TOP - USER_STACK_SIZE, USER_STACK_SIZE, abi::prot::READ | abi::prot::WRITE, crate::umem::Back::Anon);
    // A PROT_NONE area below the stack keeps `map` from ever placing something right under it.
    let _ = vmas.insert(USER_STACK_TOP - USER_STACK_SIZE - STACK_GUARD, STACK_GUARD, 0, crate::umem::Back::Anon);
    let mut page = USER_STACK_TOP - USER_STACK_EAGER;
    while page < USER_STACK_TOP {
        map_fresh(aspace, page, F::USER_ACCESSIBLE | F::WRITABLE | F::NO_EXECUTE)?;
        page += 4096;
    }
    let mut sp = USER_STACK_TOP;
    let place = |s: &String, sp: &mut u64| -> Result<u64, Errno> {
        *sp -= s.len() as u64 + 1;
        let mut bytes = Vec::from(s.as_bytes());
        bytes.push(0);
        write_to(aspace, *sp, &bytes)?;
        Ok(*sp)
    };
    let argp: Vec<u64> = args.iter().map(|s| place(s, &mut sp)).collect::<Result<_, _>>()?;
    let envp: Vec<u64> = env.iter().map(|s| place(s, &mut sp)).collect::<Result<_, _>>()?;
    sp &= !0xF;
    sp -= core::mem::size_of::<abi::StartInfo>() as u64;
    sp &= !0xF;
    let info_ptr = sp;
    let push_array = |ptrs: &[u64], sp: &mut u64| -> Result<u64, Errno> {
        *sp -= 8 * (ptrs.len() as u64 + 1);
        let mut bytes = Vec::new();
        for p in ptrs.iter().chain(core::iter::once(&0)) {
            bytes.extend_from_slice(&p.to_le_bytes());
        }
        write_to(aspace, *sp, &bytes)?;
        Ok(*sp)
    };
    let env_arr = push_array(&envp, &mut sp)?;
    let arg_arr = push_array(&argp, &mut sp)?;
    (info.argc, info.argv, info.envp) = (args.len() as u64, arg_arr, env_arr);
    // SAFETY: StartInfo is plain repr(C) data.
    let ib = unsafe { core::slice::from_raw_parts(info as *const _ as *const u8, core::mem::size_of::<abi::StartInfo>()) };
    write_to(aspace, info_ptr, ib)?;
    sp &= !0xF;
    sp -= 8; // fake return address: rsp+8 is 16-aligned at entry, as the SysV ABI expects
    write_to(aspace, sp, &0u64.to_le_bytes())?;
    Ok((sp, arg_arr, env_arr, info_ptr))
}

/// Everything `spawn` needs besides the program image.
pub struct SpawnSpec<'a> {
    pub name: &'a str,
    pub args: &'a [String],
    pub env: &'a [String],
    pub ppid: u64,
    pub cwd: String,
    pub cred: abi::perm::Cred,
    /// Handles to install in the child: (child handle number, open file).
    pub handles: Vec<(u32, Arc<dyn FileOps>)>,
}

/// Create a process from an ELF image and make its first thread runnable.
pub fn spawn<I: ImageSource + ?Sized>(image: &I, spec: SpawnSpec) -> Result<Arc<Process>, Errno> {
    spawn_in_group(image, spec, None)
}

/// `spawn` with a process group for the child: `Some(0)` = a new group led by it, `Some(g)` =
/// join group `g`, `None` = the parent's group.
pub fn spawn_in_group<I: ImageSource + ?Sized>(image: &I, spec: SpawnSpec, pgid: Option<u64>) -> Result<Arc<Process>, Errno> {
    let real = spec.cred;
    spawn_as(image, spec, pgid, real)
}

/// The effective credentials a process gets from running the program file `file`: `cur`, with
/// the user (group) replaced by the file's owner (group) if it is set-user-id (set-group-id).
pub fn exec_cred(cur: abi::perm::Cred, file: &dyn crate::vfs::Inode) -> abi::perm::Cred {
    let mode = file.mode();
    abi::perm::Cred {
        uid: if mode & abi::perm::SETUID != 0 { file.uid() } else { cur.uid },
        gid: if mode & abi::perm::SETGID != 0 { file.gid() } else { cur.gid },
    }
}

/// `spawn_in_group` for a child whose real ids (`real`) differ from its effective ones
/// (`spec.cred`): a set-user-id program started by an ordinary user.
pub fn spawn_as<I: ImageSource + ?Sized>(image: &I, spec: SpawnSpec, pgid: Option<u64>, real: abi::perm::Cred) -> Result<Arc<Process>, Errno> {
    if crate::power::shutting_down() {
        return Err(Errno::Again);
    }
    let aspace = AddressSpace::new().ok_or(Errno::NoMem)?;
    let mut vmas = crate::umem::Vmas::new();
    let (entry, mut info) = load_elf(&aspace, &mut vmas, image)?;
    let (sp, argv, envp, info_ptr) = setup_stack(&aspace, &mut vmas, spec.args, spec.env, &mut info)?;
    let argc = spec.args.len() as u64;
    let mut table = HandleTable::new();
    for (h, f) in spec.handles {
        drop(table.set(h, f)?);
    }
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let parent = get(spec.ppid);
    let (parent_pgid, parent_sid) = parent.as_ref().map_or((pid, pid), |p| (p.pgid.load(Ordering::Relaxed), p.sid.load(Ordering::Relaxed)));
    let pgid = match pgid {
        None => parent_pgid,
        Some(0) => pid,
        Some(g) => g,
    };
    let proc = Arc::new(Process {
        pid,
        ppid: AtomicU64::new(spec.ppid),
        name: Mutex::new(String::from(spec.name)),
        pgid: AtomicU64::new(pgid),
        sid: AtomicU64::new(parent_sid),
        term_sig: AtomicU32::new(0),
        sigact: IrqLock::new(crate::signal::default_table()),
        sig_pending: AtomicU64::new(0),
        aspace,
        handles: crate::sync::Mutex::new(table),
        cwd: Mutex::new(spec.cwd),
        cred: Mutex::new(spec.cred),
        real: Mutex::new(real),
        exit: IrqLock::new(None),
        threads: IrqLock::new(Vec::new()),
        exiting: AtomicBool::new(false),
        vmas: crate::sync::Mutex::new(vmas),
        rss: AtomicU64::new(0),
        cpu_ns: AtomicU64::new(0),
        // Inherited here, not after `make_ready`: the child may run at once on another CPU.
        mem_limit: AtomicU64::new(parent.as_ref().map_or(abi::MEM_UNLIMITED, |p| p.mem_limit.load(Ordering::Relaxed))),
        oom_first: AtomicBool::new(false),
        start: Mutex::new(info),
        exe: Mutex::new(String::from(image.path())),
    });
    let task = sched::create_blocked(spec.name, move || {
        // SAFETY: entry/sp/argv/envp were built above inside this process's address space,
        // which the scheduler activated before running this task.
        unsafe { enter_user(entry, sp, argc, argv, envp, info_ptr) }
    })
    .ok_or(Errno::NoMem)?;
    *task.process.lock() = Some(proc.clone());
    proc.threads.lock().push(task.clone());
    TABLE.lock().insert(proc.pid, proc.clone());
    sched::make_ready(&task);
    Ok(proc)
}

/// `fork`: a copy of `parent` with copy-on-write memory. Only the calling thread is copied; the
/// child resumes at the same instruction with `rax = 0`.
pub fn fork(parent: &Arc<Process>, regs: &crate::syscall::SyscallFrame) -> Result<u64, Errno> {
    use crate::umem::Back;
    if crate::power::shutting_down() {
        return Err(Errno::Again);
    }
    let aspace = AddressSpace::new().ok_or(Errno::NoMem)?;
    let mut vmas = crate::umem::Vmas::new();
    let mut rss = 0u64;
    {
        // Holding the parent's area lock keeps its other threads from faulting or mapping while
        // we write-protect and copy the page tables.
        let pv = parent.vmas.lock();
        let zero = crate::pmm::zero_frame();
        for area in pv.iter() {
            // MAP_SHARED file pages stay shared and writable; everything else becomes COW.
            let shared = matches!(&area.backing, Back::File(f) if f.shared);
            vmas.insert(area.start, area.end - area.start, area.prot, area.backing.clone()).map_err(|_| Errno::NoMem)?;
            let mut s = area.start;
            while s < area.end {
                let e = (s + 512 * 4096).min(area.end);
                let mut pages: Vec<(u64, u64, F)> = Vec::new();
                parent.aspace.for_each_page(s, e, |va, phys, fl| pages.push((va, phys, fl)));
                if !shared && pages.iter().any(|p| p.2.contains(F::WRITABLE)) {
                    parent.aspace.modify_range(s, e, |_, _, fl| fl.contains(F::WRITABLE).then(|| fl - F::WRITABLE));
                }
                for (va, phys, fl) in pages {
                    let fl = if shared { fl } else { fl - F::WRITABLE };
                    crate::pmm::frame_get(phys);
                    if aspace.map(va, phys, fl).is_err() {
                        crate::pmm::frame_put(phys);
                        return Err(Errno::NoMem); // dropping `aspace` releases what was mapped
                    }
                    if phys != zero {
                        rss += 1;
                    }
                }
                s = e;
            }
        }
    }
    let table = parent.handles.lock().fork_clone();
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let name = parent.name.lock().clone();
    let proc = Arc::new(Process {
        pid,
        ppid: AtomicU64::new(parent.pid),
        name: Mutex::new(name.clone()),
        pgid: AtomicU64::new(parent.pgid.load(Ordering::Relaxed)),
        sid: AtomicU64::new(parent.sid.load(Ordering::Relaxed)),
        term_sig: AtomicU32::new(0),
        sigact: IrqLock::new(*parent.sigact.lock()),
        sig_pending: AtomicU64::new(0),
        aspace,
        handles: crate::sync::Mutex::new(table),
        cwd: Mutex::new(parent.cwd.lock().clone()),
        cred: Mutex::new(*parent.cred.lock()),
        real: Mutex::new(*parent.real.lock()),
        exit: IrqLock::new(None),
        threads: IrqLock::new(Vec::new()),
        exiting: AtomicBool::new(false),
        vmas: crate::sync::Mutex::new(vmas),
        rss: AtomicU64::new(rss),
        cpu_ns: AtomicU64::new(0),
        mem_limit: AtomicU64::new(parent.mem_limit.load(Ordering::Relaxed)),
        oom_first: AtomicBool::new(false),
        start: Mutex::new(*parent.start.lock()),
        exe: Mutex::new(parent.exe.lock().clone()),
    });
    let frame = *regs;
    let task = sched::create_blocked(&name, move || {
        // SAFETY: the scheduler activated the child's address space, which holds the parent's
        // user stack and code at the same addresses.
        unsafe { enter_user_regs(&frame) }
    })
    .ok_or(Errno::NoMem)?;
    task.set_fs_base(sched::current().fs_base());
    task.sig_blocked.store(sched::current().sig_blocked.load(Ordering::SeqCst), Ordering::SeqCst);
    task.copy_fpu_from_current();
    *task.process.lock() = Some(proc.clone());
    proc.threads.lock().push(task.clone());
    TABLE.lock().insert(pid, proc);
    sched::make_ready(&task);
    Ok(pid)
}

/// Where a process continues after `exec`.
pub struct ExecGo {
    entry: u64,
    sp: u64,
    argc: u64,
    argv: u64,
    envp: u64,
    info: u64,
}

/// Switch to user mode at the new image. The caller must hold no `Arc<Process>`.
pub fn enter_exec(go: ExecGo) -> ! {
    // SAFETY: the new image was built in this process's (now active) address space.
    unsafe { enter_user(go.entry, go.sp, go.argc, go.argv, go.envp, go.info) }
}

/// `exec`: replace the calling process's program. The new image is built in a spare address space
/// first, so every error before the switch leaves the process untouched; after it the other
/// threads are gone, close-on-exec handles are closed and the page tables are swapped.
pub fn exec_replace<I: ImageSource + ?Sized>(me: &Arc<Process>, image: &I, name: &str, args: &[String], env: &[String]) -> Result<ExecGo, Errno> {
    let new_as = AddressSpace::new().ok_or(Errno::NoMem)?;
    let mut vmas = crate::umem::Vmas::new();
    let (entry, mut info) = load_elf(&new_as, &mut vmas, image)?;
    let (sp, argv, envp, info_ptr) = setup_stack(&new_as, &mut vmas, args, env, &mut info)?;
    // Point of no return. Marking the process as exiting keeps `thread_create` out meanwhile.
    if me.exiting.swap(true, Ordering::AcqRel) {
        return Err(Errno::Intr);
    }
    let me_task = sched::current();
    crate::signal::reset_for_exec(me, &me_task);
    let others: Vec<Arc<Task>> = me.threads.lock().iter().filter(|t| !Arc::ptr_eq(t, &me_task)).cloned().collect();
    for t in &others {
        sched::kill_task(t);
    }
    for t in &others {
        t.join();
    }
    drop(others);
    me.threads.lock().retain(|t| Arc::ptr_eq(t, &me_task));
    let closed = me.handles.lock().close_on_exec();
    drop(closed); // outside the table lock: closing may wake peers or flush
    crate::vmm::activate_root(crate::vmm::kernel_root());
    me.aspace.clear_user();
    me.aspace.adopt_user(&new_as);
    drop(new_as);
    *me.vmas.lock() = vmas;
    me.rss.store(0, Ordering::Relaxed);
    me.oom_first.store(false, Ordering::Relaxed);
    *me.name.lock() = String::from(name);
    *me.start.lock() = info;
    *me.exe.lock() = String::from(image.path());
    me_task.set_fs_base(0);
    me_task.reset_fpu_current();
    drop(me_task);
    me.exiting.store(false, Ordering::Release);
    me.aspace.activate();
    x86_64::registers::model_specific::FsBase::write(x86_64::VirtAddr::new(0));
    Ok(ExecGo { entry, sp, argc: args.len() as u64, argv, envp, info: info_ptr })
}

impl Process {
    /// The live threads (a copy; see `signal.rs`).
    pub fn threads_snapshot(&self) -> Vec<Arc<Task>> {
        self.threads.lock().clone()
    }

    /// Block until the process exits; returns its status (`None` if interrupted by a kill).
    pub fn wait_exit(&self) -> Option<i32> {
        EXIT_WQ.wait_until(|| self.exit.lock().is_some()).then(|| self.exit.lock().unwrap())
    }

    pub fn is_exiting(&self) -> bool {
        self.exiting.load(Ordering::Relaxed)
    }
}

/// Woken on every process exit; `EXIT_EVENTS` counts exits so waiters never miss one.
static EXIT_WQ: WaitQueue = WaitQueue::new();
static EXIT_EVENTS: AtomicU64 = AtomicU64::new(0);

/// Terminate the calling process: close handles, free all user memory, become a zombie.
/// Choose the pid the next process gets. Boot-time test code that runs processes before `init`
/// moves the counter out of the way so that `init` still becomes pid 1 (power-off and orphan
/// adoption rely on that).
#[allow(dead_code)]
pub fn set_next_pid(n: u64) {
    NEXT_PID.store(n, Ordering::Relaxed);
}

pub fn exit_current_process(code: i32) -> ! {
    x86_64::instructions::interrupts::enable();
    let Some(p) = current() else { sched::exit_current() };
    if p.exiting.swap(true, Ordering::AcqRel) {
        // Another thread is already tearing the process down; just disappear.
        drop(p);
        end_current_thread();
    }
    // 0. Stop the other threads and wait until none of them can touch the address space.
    let me_task = sched::current();
    let others: Vec<Arc<Task>> = p.threads.lock().iter().filter(|t| !Arc::ptr_eq(t, &me_task)).cloned().collect();
    drop(me_task);
    for t in &others {
        sched::kill_task(t);
    }
    for t in &others {
        t.join();
    }
    drop(others);
    // 1. Drop handles (wakes pipe peers).
    let old = core::mem::take(&mut *p.handles.lock());
    drop(old);
    // 2. Release the address space. We still run on a kernel stack that lives in the shared half.
    crate::vmm::activate_root(crate::vmm::kernel_root());
    p.aspace.clear_user();
    p.rss.store(0, Ordering::Relaxed);
    // Dropping the areas releases file mappings (their dirty pages are written back).
    *p.vmas.lock() = crate::umem::Vmas::new();
    // 3. Reparent children to init; reap zombies that would be orphaned with no init.
    {
        let mut table = TABLE.lock();
        let new_parent = if p.pid == 1 { 0 } else { 1 };
        let kids: Vec<u64> =
            table.values().filter(|c| c.ppid.load(Ordering::Relaxed) == p.pid).map(|c| c.pid).collect();
        for k in kids {
            let c = table[&k].clone();
            c.ppid.store(new_parent, Ordering::Relaxed);
            if new_parent == 0 && c.exit.lock().is_some() {
                table.remove(&k);
            }
        }
    }
    // 4. Publish the exit status and notify the parent.
    *p.exit.lock() = Some(code);
    let ppid = p.ppid.load(Ordering::Relaxed);
    if ppid == 0 {
        TABLE.lock().remove(&p.pid);
    }
    EXIT_EVENTS.fetch_add(1, Ordering::Release);
    EXIT_WQ.wake_all();
    if ppid != 0 {
        // SIGCHLD after the status is visible, so a handler's `waitpid` finds the zombie.
        if let Some(parent) = get(ppid) {
            crate::signal::send(&parent, abi::sig::CHLD);
        }
    }
    p.threads.lock().clear(); // break the Task <-> Process reference cycle
    drop(p);
    sched::exit_current()
}

/// `wait`: reap a zombie child (`pid` 0 = any). Returns (pid, status).
pub fn wait_child(me: &Arc<Process>, pid: u64, nohang: bool) -> Result<(u64, i32), Errno> {
    loop {
        let seen = EXIT_EVENTS.load(Ordering::Acquire);
        {
            let mut table = TABLE.lock();
            let mut any = false;
            let mut zombie = None;
            for c in table.values() {
                if c.ppid.load(Ordering::Relaxed) == me.pid && (pid == 0 || c.pid == pid) {
                    any = true;
                    if let Some(st) = *c.exit.lock() {
                        zombie = Some((c.pid, st));
                        break;
                    }
                }
            }
            if let Some((cpid, st)) = zombie {
                table.remove(&cpid);
                return Ok((cpid, st));
            }
            if !any {
                return Err(Errno::Child);
            }
            if nohang {
                return Ok((0, 0));
            }
        }
        if !EXIT_WQ.wait_until(|| EXIT_EVENTS.load(Ordering::Acquire) != seen) {
            return Err(Errno::Intr);
        }
    }
}

/// Mark a process killed; it exits at its next return to user mode (or wakes from its sleep first).
pub fn kill(pid: u64) -> Result<(), Errno> {
    send_signal(pid, abi::sig::KILL)
}

/// May `sender` signal `target`? Root may signal anyone; others only processes of the same user.
pub fn may_signal(sender: &Process, target: &Process) -> bool {
    // One lock at a time: `sender` and `target` may be the same process.
    let real = sender.real.lock().uid;
    let eff = sender.cred.lock().uid;
    let target_uid = target.real.lock().uid;
    abi::perm::may_signal(real, eff, target_uid)
}

/// `send_signal` on behalf of the process `sender` (permission-checked).
pub fn send_signal_from(sender: &Process, pid: u64, sig: u32) -> Result<(), Errno> {
    let p = get(pid).ok_or(Errno::Srch)?;
    if !may_signal(sender, &p) {
        return Err(Errno::Perm);
    }
    send_signal(pid, sig)
}

/// `signal_group` on behalf of `sender`: only the members it may signal get the signal.
/// `Srch` if the group is empty, `Perm` if it has members but none may be signalled.
pub fn signal_group_from(sender: &Process, pgid: u64, sig: u32) -> Result<(), Errno> {
    let members: Vec<Arc<Process>> =
        TABLE.lock().values().filter(|p| p.pgid.load(Ordering::Relaxed) == pgid && p.pid != 1 && p.exit.lock().is_none()).cloned().collect();
    if members.is_empty() {
        return Err(Errno::Srch);
    }
    let mut sent = false;
    for p in members.iter().filter(|p| may_signal(sender, p)) {
        if sig != 0 {
            deliver(p, sig);
        }
        sent = true;
    }
    if sent { Ok(()) } else { Err(Errno::Perm) }
}

/// Deliver `sig` to `pid`: runs the handler if one is installed, otherwise the default action
/// (terminate with status `128 + sig`, or nothing for `CHLD`/`URG`/`WINCH`/`CONT`). `sig` 0 only checks that the
/// process exists. pid 1 cannot be signalled.
pub fn send_signal(pid: u64, sig: u32) -> Result<(), Errno> {
    if sig > 63 {
        return Err(Errno::Inval);
    }
    if pid == 1 && sig != 0 {
        return Err(Errno::Perm);
    }
    let p = get(pid).ok_or(Errno::Srch)?;
    if p.exit.lock().is_some() {
        return Err(Errno::Srch);
    }
    deliver(&p, sig);
    Ok(())
}

fn deliver(p: &Arc<Process>, sig: u32) {
    crate::signal::send(p, sig);
}

/// Signal every member of process group `pgid` (pid 1 is skipped). Returns how many matched.
pub fn signal_group(pgid: u64, sig: u32) -> usize {
    let members: Vec<Arc<Process>> =
        TABLE.lock().values().filter(|p| p.pgid.load(Ordering::Relaxed) == pgid && p.pid != 1 && p.exit.lock().is_none()).cloned().collect();
    for p in &members {
        deliver(p, sig);
    }
    members.len()
}

/// `setpgid`: move `pid` (the caller or one of its children) into group `pgid` (0 = its own pid).
/// A group can only be joined inside the same session.
pub fn setpgid(me: &Arc<Process>, pid: u64, pgid: u64) -> Result<(), Errno> {
    let pid = if pid == 0 { me.pid } else { pid };
    let p = get(pid).ok_or(Errno::Srch)?;
    if pid != me.pid && p.ppid.load(Ordering::Relaxed) != me.pid {
        return Err(Errno::Perm);
    }
    if p.sid.load(Ordering::Relaxed) != me.sid.load(Ordering::Relaxed) || p.sid.load(Ordering::Relaxed) == p.pid {
        return Err(Errno::Perm); // different session, or a session leader
    }
    let pgid = if pgid == 0 { pid } else { pgid };
    if pgid != pid {
        let ok = TABLE.lock().values().any(|q| q.pgid.load(Ordering::Relaxed) == pgid && q.sid.load(Ordering::Relaxed) == p.sid.load(Ordering::Relaxed));
        if !ok {
            return Err(Errno::Perm);
        }
    }
    p.pgid.store(pgid, Ordering::Relaxed);
    Ok(())
}

/// `setsid`: the caller becomes leader of a new session and group (fails if it already leads a group).
pub fn setsid(me: &Arc<Process>) -> Result<u64, Errno> {
    if me.pgid.load(Ordering::Relaxed) == me.pid {
        return Err(Errno::Perm);
    }
    me.sid.store(me.pid, Ordering::Relaxed);
    me.pgid.store(me.pid, Ordering::Relaxed);
    Ok(me.pid)
}

/// Detach the current thread from its process and end it. Callers must not hold an `Arc<Process>`.
///
/// The thread may hold the last reference (the process can be torn down and reaped by another
/// thread that no longer lists us), so it leaves the process's address space *before* the reference
/// goes: `AddressSpace::drop` asserts that no CPU still has its root loaded. With `process` already
/// `None`, the scheduler loads the kernel root on any switch back to this thread.
fn end_current_thread() -> ! {
    let me = sched::current();
    let p = me.process.lock().take();
    drop(me);
    crate::vmm::activate_root(crate::vmm::kernel_root());
    drop(p); // outside the task's lock: may free the whole process
    sched::exit_current()
}

/// Start a new thread in `p` running `entry(arg)` on the user stack `sp`, with FS base `tls`.
pub fn thread_create(p: &Arc<Process>, entry: u64, sp: u64, arg: u64, tls: u64) -> Result<u64, Errno> {
    let end = crate::vmm::USER_END;
    if entry >= end || sp >= end || tls >= end || sp < 0x1000 {
        return Err(Errno::Inval);
    }
    // The entry function is called like a normal `extern "C" fn`: rsp+8 must be 16-aligned.
    let sp = (sp & !0xF) - 8;
    let task = sched::create_blocked(&p.name.lock().clone(), move || {
        // SAFETY: the address space was activated by the scheduler; user code validates its own stack.
        unsafe { enter_user(entry, sp, arg, 0, 0, 0) }
    })
    .ok_or(Errno::NoMem)?;
    task.set_fs_base(tls);
    task.sig_blocked.store(sched::current().sig_blocked.load(Ordering::SeqCst), Ordering::SeqCst);
    *task.process.lock() = Some(p.clone());
    {
        let mut threads = p.threads.lock();
        if p.exiting.load(Ordering::Acquire) {
            *task.process.lock() = None;
            return Err(Errno::Srch);
        }
        threads.push(task.clone());
    }
    let id = task.id;
    sched::make_ready(&task);
    Ok(id)
}

/// End the calling thread; unmap `[stack, stack+len)` (its stack + TLS block) first.
/// The last thread of a process exits the process instead.
pub fn exit_current_thread(stack: u64, len: u64) -> ! {
    let Some(p) = current() else { sched::exit_current() };
    let me = sched::current();
    // Unmap while still listed: a thread that exits the process meanwhile then kills and joins us
    // instead of clearing the address space under our feet.
    let _ = p.unmap_region(stack & !0xFFF, len);
    let last = {
        let mut threads = p.threads.lock();
        threads.retain(|t| !Arc::ptr_eq(t, &me));
        threads.is_empty()
    };
    drop(me);
    if last {
        drop(p);
        exit_current_process(0);
    }
    drop(p);
    end_current_thread()
}

/// Called on every return to user mode: die if flagged.
pub fn check_killed() {
    if sched::current().is_killed() && current().is_some() {
        let sig = current().map_or(0, |p| p.term_sig.load(Ordering::Acquire));
        exit_current_process(if sig == 0 || sig == abi::sig::KILL { -9 } else { 128 + sig as i32 });
    }
}
