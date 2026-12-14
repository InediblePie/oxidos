//! User memory: lazily populated mappings, the page-fault handler, copy-on-write and memory
//! accounting. The per-process area list is `Process.vmas` (`mm::VmaMap`); page tables are filled
//! on demand:
//!
//! * a first *read* of anonymous memory maps the shared zero frame read-only,
//! * a first *write* (or a write to a shared/zero frame) gets a private frame (copy-on-write),
//! * file-backed areas map frames of the page cache (`pagecache.rs`).
//!
//! Lock order: `Process.vmas` (blocking mutex) -> `vmm` page-table lock -> `pmm` locks.
//! Faults from user mode are resolved with interrupts enabled (`idt::interrupt_dispatch`), and
//! `usercopy` calls `Process::resolve` so the kernel never takes a fault on user addresses.

use crate::proc::{MMAP_BASE, Process};
use crate::vmm::USER_END;
use abi::Errno;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;
use x86_64::structures::paging::PageTableFlags as F;

/// What backs an area.
#[derive(Clone)]
pub enum Back {
    Anon,
    File(crate::pagecache::FileMap),
}

impl mm::Backing for Back {
    fn split(&self, off: u64) -> Self {
        match self {
            Back::Anon => Back::Anon,
            Back::File(f) => Back::File(f.advanced(off)),
        }
    }
    fn can_merge(&self, len: u64, next: &Self) -> bool {
        match (self, next) {
            (Back::Anon, Back::Anon) => true,
            (Back::File(a), Back::File(b)) => a.can_merge(len, b),
            _ => false,
        }
    }
}

pub type Vmas = mm::VmaMap<Back>;
pub type Area = mm::Vma<Back>;

/// Page-table flags for a page of an area with protection `prot` (`WRITABLE` included if allowed).
pub fn prot_flags(prot: u32) -> F {
    if prot & (abi::prot::READ | abi::prot::WRITE | abi::prot::EXEC) == 0 {
        return F::NO_EXECUTE; // PROT_NONE: present for bookkeeping but not user-accessible
    }
    let mut flags = F::USER_ACCESSIBLE;
    if prot & abi::prot::WRITE != 0 {
        flags |= F::WRITABLE;
    }
    if prot & abi::prot::EXEC == 0 {
        flags |= F::NO_EXECUTE;
    }
    flags
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fault {
    /// The access is not allowed: the process gets SIGSEGV.
    Segv,
    /// Out of memory and nothing left to reclaim.
    NoMem,
    /// The file behind a mapping failed or shrank (SIGBUS).
    Bus,
}

fn user_range_ok(addr: u64, len: u64) -> bool {
    addr % 4096 == 0 && len > 0 && addr >= MMAP_BASE && addr.checked_add(len).is_some_and(|e| e <= USER_END)
}

impl Process {
    /// Record `[start, start+len)` as an area. Used while a process is being built (ELF segments,
    /// stack); pages overlapping an existing area get the union of the protections.
    pub fn vmas_add_merged(vmas: &mut Vmas, start: u64, len: u64, prot: u32) {
        let mut a = start;
        while a < start + len {
            match vmas.find(a) {
                Some(v) => {
                    let _ = vmas.protect(a, 4096, v.prot | prot);
                }
                None => {
                    let _ = vmas.insert(a, 4096, prot, Back::Anon);
                }
            }
            a += 4096;
        }
    }

    /// Reserve `len` bytes of lazily zero-filled memory. With a non-zero `hint` that is free the
    /// area goes exactly there, otherwise at the lowest free address (first fit). With
    /// `prot::FIXED` it goes to `hint` in any case.
    pub fn map_region(&self, len: u64, prot: u32, hint: u64) -> Result<u64, Errno> {
        let mut vmas = self.vmas.lock();
        let base = self.make_room(&mut vmas, len, prot, hint)?;
        vmas.insert(base, len, prot & !abi::prot::FIXED, Back::Anon).map_err(|_| Errno::Inval)?;
        Ok(base)
    }

    /// Where a new area of `len` bytes goes. With `prot::FIXED` that is `hint`, after whatever
    /// was mapped there has been removed (under the same lock: nothing else can take it).
    pub(crate) fn make_room(&self, vmas: &mut Vmas, len: u64, prot: u32, hint: u64) -> Result<u64, Errno> {
        if prot & abi::prot::FIXED == 0 {
            self.charge_check(vmas, len)?;
            return self.place(vmas, len, hint);
        }
        if !user_range_ok(hint, len) {
            return Err(Errno::Inval);
        }
        self.remove_areas(vmas, hint, len)?;
        self.charge_check(vmas, len)?;
        Ok(hint)
    }

    fn remove_areas(&self, vmas: &mut Vmas, addr: u64, len: u64) -> Result<(), Errno> {
        for v in vmas.remove(addr, len).map_err(|_| Errno::Inval)? {
            self.writeback_area(&v);
            self.free_pages(v.start, v.end);
        }
        Ok(())
    }

    pub(crate) fn place(&self, vmas: &Vmas, len: u64, hint: u64) -> Result<u64, Errno> {
        Ok(if hint >= MMAP_BASE && hint % 4096 == 0 && hint.checked_add(len).is_some_and(|e| e <= USER_END) && vmas.is_free(hint, len) {
            hint
        } else {
            vmas.find_free(len, MMAP_BASE, USER_END).ok_or(Errno::NoMem)?
        })
    }

    /// Enforce the per-process address-space limit.
    pub(crate) fn charge_check(&self, vmas: &Vmas, len: u64) -> Result<(), Errno> {
        let limit = self.mem_limit.load(Ordering::Relaxed);
        if vmas.bytes().saturating_add(len) > limit {
            return Err(Errno::NoMem);
        }
        Ok(())
    }

    /// Unmap `[addr, addr+len)`; parts that are not mapped are ignored (like `munmap`).
    pub fn unmap_region(&self, addr: u64, len: u64) -> Result<(), Errno> {
        if !user_range_ok(addr, len.max(1)) {
            return Err(Errno::Inval);
        }
        let len = mm::align_up(len, 4096);
        self.remove_areas(&mut self.vmas.lock(), addr, len)
    }

    /// Change the protection of a fully mapped range.
    pub fn protect_region(&self, addr: u64, len: u64, prot: u32) -> Result<(), Errno> {
        if !user_range_ok(addr, len.max(1)) {
            return Err(Errno::Inval);
        }
        let len = mm::align_up(len, 4096);
        let mut vmas = self.vmas.lock();
        // A shared mapping cannot gain more access than the file was opened with (checked when
        // the area was created: `FileMap::max_prot`).
        for v in vmas.iter().filter(|v| v.end > addr && v.start < addr + len) {
            if let Back::File(f) = &v.backing {
                if prot & !f.max_prot != 0 {
                    return Err(Errno::Acces);
                }
            }
        }
        vmas.protect(addr, len, prot).map_err(|e| match e {
            mm::VmaError::NotMapped => Errno::NoMem,
            _ => Errno::Inval,
        })?;
        let end = addr + len;
        for v in vmas.iter().filter(|v| v.end > addr && v.start < end) {
            let (s, e) = (v.start.max(addr), v.end.min(end));
            let shared = matches!(&v.backing, Back::File(f) if f.shared);
            let flags = prot_flags(prot);
            let zero = crate::pmm::zero_frame();
            self.aspace.modify_range(s, e, |_, phys, _| {
                // Frames that may be shared with others stay read-only: the next write COWs.
                let can_write = shared || (phys != zero && crate::pmm::frame_refs(phys) == 1);
                Some(if can_write { flags } else { flags & !F::WRITABLE })
            });
        }
        Ok(())
    }

    /// Remove and free the pages in `[start, end)` (area bookkeeping is the caller's).
    pub(crate) fn free_pages(&self, start: u64, end: u64) {
        let zero = crate::pmm::zero_frame();
        self.aspace.unmap_range(start, end, |_, phys, _| {
            if phys != zero {
                self.rss.fetch_sub(1, Ordering::Relaxed);
            }
            crate::pmm::frame_put(phys);
        });
    }

    /// Allocate a frame for this process, invoking the OOM killer when memory is exhausted.
    pub fn alloc_user_frame(&self) -> Result<u64, Errno> {
        for attempt in 0..200 {
            if let Some(f) = crate::pmm::alloc_frame_keeping(crate::pmm::USER_RESERVE) {
                return Ok(f);
            }
            if crate::oom::shrink_caches() > 0 {
                continue; // cached disk blocks went back to the allocator: try again at once
            }
            if attempt == 0 || attempt % 50 == 0 {
                if crate::oom::reclaim(self.pid) {
                    return Err(Errno::NoMem); // we were the victim
                }
            }
            crate::sched::sleep_ms(10);
            if crate::sched::current().is_killed() {
                return Err(Errno::NoMem);
            }
        }
        Err(Errno::NoMem)
    }

    /// Resolve a fault at `addr` (`write`/`exec` = the kind of access). Called with interrupts on.
    pub fn handle_fault(&self, addr: u64, write: bool, exec: bool) -> Result<(), Fault> {
        if addr >= USER_END {
            return Err(Fault::Segv);
        }
        let page = addr & !0xFFF;
        let vmas = self.vmas.lock();
        let area = vmas.find(page).ok_or(Fault::Segv)?;
        let prot = area.prot;
        if prot & (abi::prot::READ | abi::prot::WRITE | abi::prot::EXEC) == 0
            || (write && prot & abi::prot::WRITE == 0)
            || (exec && prot & abi::prot::EXEC == 0)
        {
            return Err(Fault::Segv);
        }
        match self.aspace.translate(page) {
            None => self.populate(page, write, &area),
            Some((phys, fl)) => {
                if !fl.contains(F::USER_ACCESSIBLE) {
                    // Stale flags (e.g. after mprotect(PROT_NONE) then back): restore from the area.
                    let _ = self.aspace.protect(page, prot_flags(prot) & !F::WRITABLE);
                    if !write {
                        return Ok(());
                    }
                }
                if write && !self.aspace.translate(page).is_some_and(|(_, f)| f.contains(F::WRITABLE)) {
                    self.cow_break(page, phys, &area)
                } else {
                    Ok(()) // raced with another thread that already fixed it up
                }
            }
        }
    }

    fn map_page(&self, page: u64, frame: u64, flags: F, counted: bool) -> Result<(), Fault> {
        match self.aspace.map(page, frame, flags) {
            Ok(()) => {
                if counted {
                    self.rss.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            Err(_) => {
                crate::pmm::frame_put(frame);
                Err(Fault::NoMem)
            }
        }
    }

    fn populate(&self, page: u64, write: bool, area: &Area) -> Result<(), Fault> {
        let flags = prot_flags(area.prot);
        match &area.backing {
            Back::Anon => {
                if write {
                    let frame = self.alloc_user_frame().map_err(|_| Fault::NoMem)?;
                    self.map_page(page, frame, flags, true)
                } else {
                    let z = crate::pmm::zero_frame();
                    crate::pmm::frame_get(z);
                    self.map_page(page, z, flags & !F::WRITABLE, false)
                }
            }
            Back::File(f) => {
                let off = f.offset_of(area.start, page);
                let frame = crate::pagecache::get(&f.file, off / 4096, self).map_err(|e| match e {
                    Errno::NoMem => Fault::NoMem,
                    _ => Fault::Bus,
                })?;
                // `get` handed us a reference to the cache frame.
                if f.shared {
                    if flags.contains(F::WRITABLE) {
                        f.file.mark_mapped_writable(off / 4096);
                    }
                    self.map_page(page, frame, flags, true)
                } else if write {
                    // Private write: copy the page right away.
                    let copy = match self.alloc_user_frame() {
                        Ok(c) => c,
                        Err(_) => {
                            crate::pmm::frame_put(frame);
                            return Err(Fault::NoMem);
                        }
                    };
                    copy_frame(frame, copy);
                    crate::pmm::frame_put(frame);
                    self.map_page(page, copy, flags, true)
                } else {
                    // Private read: share the cache frame read-only; a later write COWs it.
                    self.map_page(page, frame, flags & !F::WRITABLE, true)
                }
            }
        }
    }

    fn cow_break(&self, page: u64, phys: u64, area: &Area) -> Result<(), Fault> {
        let flags = prot_flags(area.prot);
        let zero = crate::pmm::zero_frame();
        if phys != zero && crate::pmm::frame_refs(phys) == 1 {
            // Sole owner: just allow writing.
            let _ = self.aspace.protect(page, flags);
            return Ok(());
        }
        let new = self.alloc_user_frame().map_err(|_| Fault::NoMem)?;
        if phys != zero {
            copy_frame(phys, new);
        }
        // Our own mapping can't be raced (we hold `vmas`), but other CPUs may still use the old PTE
        // until the shootdown inside `unmap`.
        let old = match self.aspace.unmap(page) {
            Ok(o) => o,
            Err(_) => {
                crate::pmm::frame_put(new);
                return Err(Fault::Segv);
            }
        };
        let was_zero = old == zero;
        crate::pmm::frame_put(old);
        if !was_zero {
            self.rss.fetch_sub(1, Ordering::Relaxed);
        }
        self.map_page(page, new, flags, true)
    }

    /// Physical address of the user page containing `va`, faulting it in if needed (for `usercopy`).
    pub fn resolve(&self, va: u64, write: bool) -> Result<u64, Errno> {
        for _ in 0..3 {
            if let Some((phys, fl)) = self.aspace.translate(va) {
                if fl.contains(F::USER_ACCESSIBLE) && (!write || fl.contains(F::WRITABLE)) {
                    return Ok(phys);
                }
            }
            self.handle_fault(va, write, false).map_err(|e| match e {
                Fault::NoMem => Errno::NoMem,
                _ => Errno::Fault,
            })?;
        }
        Err(Errno::Fault)
    }

    /// Count the resident non-shared-zero pages by walking the page tables (for checks/tests).
    pub fn count_resident(&self) -> u64 {
        let zero = crate::pmm::zero_frame();
        let mut n = 0;
        self.aspace.for_each_page(0, USER_END, |_, phys, _| {
            if phys != zero {
                n += 1;
            }
        });
        n
    }
}

pub fn copy_frame(src: u64, dst: u64) {
    // SAFETY: both are whole RAM frames in the HHDM; `dst` is exclusively ours, `src` is kept alive
    // by the caller's reference.
    unsafe {
        core::ptr::copy_nonoverlapping(crate::mem::phys_to_virt(src) as *const u8, crate::mem::phys_to_virt(dst) as *mut u8, 4096)
    }
}

#[allow(dead_code)]
fn _assert_send(_: Arc<Process>) {}
