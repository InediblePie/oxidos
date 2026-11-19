//! Virtual memory manager for the active (kernel) address space.
//!
//! Provides 4 KiB `map`/`unmap`/`protect`/`translate` over 4-level tables, both for the
//! kernel (current CR3, upper half shared by all spaces) and for per-process `AddressSpace`s.
//! Before the PMM exists, page-table frames come from an early bump allocator over
//! the memory map (`early_frames_used` reports them so the PMM can reserve them);
//! afterwards they come from `pmm`.
//!
//! Limine base revision 3 only maps usable, bootloader-reclaimable, kernel and
//! framebuffer memory in the HHDM. ACPI tables and MMIO (LAPIC, IO-APIC) are
//! not mapped, so `ensure_mapped` adds 4 KiB mappings at `HHDM + phys` on demand.

use crate::mem::phys_to_virt;
use limine::memory_map::EntryType;
use crate::sync::SpinLock as Mutex;
use x86_64::registers::control::Cr3;
use x86_64::structures::paging::PageTableFlags as F;
use x86_64::structures::paging::PageTable;
use x86_64::structures::paging::page_table::PageTableEntry;

struct Bump {
    next: u64,
    end: u64,
    used: u64,
}

static BUMP: Mutex<Option<Bump>> = Mutex::new(None);

fn alloc_table() -> Option<u64> {
    if crate::pmm::is_ready() {
        return crate::pmm::alloc_frame();
    }
    let mut guard = BUMP.lock();
    if guard.is_none() {
        let map = crate::boot::MEMORY_MAP.get_response().expect("no memory map");
        let region = map
            .entries()
            .iter()
            .filter(|e| e.entry_type == EntryType::USABLE && e.base >= 0x10_0000)
            .max_by_key(|e| e.length)
            .expect("no usable memory for early page tables");
        // Take from the end so we stay clear of anything allocated from the start later.
        *guard = Some(Bump { next: region.base + region.length - 0x40_0000, end: region.base + region.length, used: 0 });
    }
    let b = guard.as_mut().unwrap();
    if b.next >= b.end {
        return None;
    }
    let frame = b.next;
    b.next += 4096;
    b.used += 1;
    // SAFETY: the frame is usable RAM mapped in the HHDM and exclusively ours.
    unsafe { core::ptr::write_bytes(phys_to_virt(frame) as *mut u8, 0, 4096) };
    Some(frame)
}

/// Number of 4 KiB frames consumed by early page tables, and their range.
pub fn early_frames_used() -> Option<(u64, u64)> {
    BUMP.lock().as_ref().map(|b| (b.end - 0x40_0000, b.used))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    AlreadyMapped,
    /// A huge page already covers this address.
    HugePage,
    NoMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmapError {
    NotMapped,
    HugePage,
}

/// Serialises page-table modification (table allocation in the shared kernel half in particular).
static VMM_LOCK: Mutex<()> = Mutex::new(());
static KERNEL_ROOT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn current_root() -> u64 {
    Cr3::read().0.start_address().as_u64()
}

pub fn kernel_root() -> u64 {
    KERNEL_ROOT.load(core::sync::atomic::Ordering::Relaxed)
}

fn idx(virt: u64, shift: u32) -> usize {
    ((virt >> shift) & 0x1FF) as usize
}

fn table(phys: u64) -> *mut PageTable {
    phys_to_virt(phys) as *mut PageTable
}

/// Descend one level, optionally creating the next table. `Ok(None)` = not present.
///
/// # Safety
/// `entry` must belong to a live page table reachable through the HHDM.
unsafe fn descend(entry: &mut PageTableEntry, create: Option<F>) -> Result<Option<*mut PageTable>, MapError> {
    if entry.flags().contains(F::PRESENT) {
        if entry.flags().contains(F::HUGE_PAGE) {
            return Err(MapError::HugePage);
        }
        if let Some(user) = create {
            if !user.is_empty() && !entry.flags().contains(F::USER_ACCESSIBLE) {
                let f = entry.flags() | user;
                entry.set_flags(f);
            }
        }
    } else if let Some(user) = create {
        let frame = alloc_table().ok_or(MapError::NoMemory)?;
        entry.set_addr(x86_64::PhysAddr::new(frame), F::PRESENT | F::WRITABLE | user);
    } else {
        return Ok(None);
    }
    Ok(Some(table(entry.addr().as_u64())))
}

/// Walk to the level-1 table covering `virt` in the space rooted at `root`.
///
/// # Safety
/// Page tables must be accessible through the HHDM; `VMM_LOCK` must be held when modifying.
unsafe fn walk(root: u64, virt: u64, create: bool, user: F) -> Result<Option<*mut PageTable>, MapError> {
    let c = create.then_some(user);
    // SAFETY: forwarded from the caller's contract.
    unsafe {
        let Some(p3) = descend(&mut (&mut *table(root))[idx(virt, 39)], c)? else { return Ok(None) };
        let Some(p2) = descend(&mut (&mut *p3)[idx(virt, 30)], c)? else { return Ok(None) };
        descend(&mut (&mut *p2)[idx(virt, 21)], c)
    }
}

fn flush(virt: u64) {
    x86_64::instructions::tlb::flush(x86_64::VirtAddr::new(virt));
}

fn map_in(root: u64, virt: u64, phys: u64, flags: F) -> Result<(), MapError> {
    debug_assert!(virt % 4096 == 0 && phys % 4096 == 0);
    let _g = VMM_LOCK.lock();
    let user = flags & F::USER_ACCESSIBLE;
    // SAFETY: tables are HHDM-mapped and modification is serialised by VMM_LOCK.
    unsafe {
        let p1 = walk(root, virt, true, user)?.unwrap();
        let entry = &mut (&mut *p1)[idx(virt, 12)];
        if entry.flags().contains(F::PRESENT) {
            return Err(MapError::AlreadyMapped);
        }
        entry.set_addr(x86_64::PhysAddr::new(phys), flags | F::PRESENT);
    }
    flush(virt);
    Ok(())
}

fn leaf_in(root: u64, virt: u64) -> Result<*mut PageTableEntry, UnmapError> {
    // SAFETY: caller holds VMM_LOCK; tables are HHDM-mapped.
    unsafe {
        let p1 = walk(root, virt, false, F::empty()).map_err(|_| UnmapError::HugePage)?.ok_or(UnmapError::NotMapped)?;
        let entry = &mut (&mut *p1)[idx(virt, 12)];
        if !entry.flags().contains(F::PRESENT) {
            return Err(UnmapError::NotMapped);
        }
        Ok(entry as *mut _)
    }
}

/// Make a PTE change visible on every CPU that may have the old translation cached. Must run
/// after `VMM_LOCK` is released (waiting for other CPUs while holding it could deadlock) and
/// before the caller frees or reuses the old frame.
fn shootdown(root: u64, virt: u64) {
    flush(virt);
    // The kernel half is shared by every address space, so a kernel change concerns all CPUs.
    crate::smp::tlb_shootdown(if root == kernel_root() { 0 } else { root });
}

fn unmap_in(root: u64, virt: u64) -> Result<u64, UnmapError> {
    let phys = {
        let _g = VMM_LOCK.lock();
        let e = leaf_in(root, virt)?;
        // SAFETY: `e` points to a live PTE, lock held.
        unsafe {
            let phys = (*e).addr().as_u64();
            (*e).set_unused();
            phys
        }
    };
    shootdown(root, virt);
    Ok(phys)
}

fn protect_in(root: u64, virt: u64, flags: F) -> Result<(), UnmapError> {
    {
        let _g = VMM_LOCK.lock();
        let e = leaf_in(root, virt)?;
        // SAFETY: `e` points to a live PTE, lock held.
        unsafe {
            let addr = (*e).addr();
            (*e).set_addr(addr, flags | F::PRESENT);
        }
    }
    shootdown(root, virt);
    Ok(())
}

/// Physical address and leaf flags for `virt` (including page offset), following huge pages.
fn translate_in(root: u64, virt: u64) -> Option<(u64, F)> {
    // SAFETY: read-only walk of HHDM-mapped tables.
    unsafe {
        let e4 = &(&*table(root))[idx(virt, 39)];
        if !e4.flags().contains(F::PRESENT) {
            return None;
        }
        let e3 = &(&*table(e4.addr().as_u64()))[idx(virt, 30)];
        if !e3.flags().contains(F::PRESENT) {
            return None;
        }
        if e3.flags().contains(F::HUGE_PAGE) {
            return Some((e3.addr().as_u64() + (virt & 0x3FFF_FFFF), e3.flags()));
        }
        let e2 = &(&*table(e3.addr().as_u64()))[idx(virt, 21)];
        if !e2.flags().contains(F::PRESENT) {
            return None;
        }
        if e2.flags().contains(F::HUGE_PAGE) {
            return Some((e2.addr().as_u64() + (virt & 0x1F_FFFF), e2.flags()));
        }
        let e1 = &(&*table(e2.addr().as_u64()))[idx(virt, 12)];
        e1.flags().contains(F::PRESENT).then(|| (e1.addr().as_u64() + (virt & 0xFFF), e1.flags()))
    }
}

/// Map the 4 KiB page at `virt` to the frame at `phys` in the kernel half. PRESENT is added to `flags`.
pub fn map(virt: u64, phys: u64, flags: F) -> Result<(), MapError> {
    map_in(current_root(), virt, phys, flags)
}

/// Remove a kernel mapping, returning the frame (the caller decides whether to free it).
pub fn unmap(virt: u64) -> Result<u64, UnmapError> {
    unmap_in(current_root(), virt)
}

/// Replace the flags of an existing 4 KiB kernel mapping (PRESENT is kept).
pub fn protect(virt: u64, flags: F) -> Result<(), UnmapError> {
    protect_in(current_root(), virt, flags)
}

/// Physical address `virt` maps to in the current space.
pub fn translate(virt: u64) -> Option<u64> {
    translate_in(current_root(), virt).map(|(p, _)| p)
}

/// Make `[phys, phys + len)` accessible at `HHDM + phys` with `flags`
/// (WRITABLE is added). Pages already covered by any mapping are left untouched.
pub fn ensure_mapped(phys: u64, len: u64, flags: F) {
    let first = phys & !0xFFF;
    let last = (phys + len.max(1) - 1) & !0xFFF;
    let mut page = first;
    while page <= last {
        match map(phys_to_virt(page), page, flags | F::WRITABLE) {
            Ok(()) | Err(MapError::AlreadyMapped | MapError::HugePage) => {}
            Err(MapError::NoMemory) => panic!("out of memory mapping {page:#x}"),
        }
        page += 4096;
    }
}

/// Record the kernel's PML4 and give every upper-half slot a (possibly empty) PDPT, so
/// that later kernel mappings are visible in every address space created by copying the
/// upper half. Call after the PMM is ready and before creating any `AddressSpace`.
pub fn init_kernel_space() {
    let root = current_root();
    KERNEL_ROOT.store(root, core::sync::atomic::Ordering::Relaxed);
    let _g = VMM_LOCK.lock();
    // SAFETY: the PML4 is HHDM-mapped; lock held.
    unsafe {
        let p4 = &mut *table(root);
        for i in 256..512 {
            if !p4[i].flags().contains(F::PRESENT) {
                let frame = alloc_table().expect("out of memory for kernel PDPTs");
                p4[i].set_addr(x86_64::PhysAddr::new(frame), F::PRESENT | F::WRITABLE);
            }
        }
    }
}

/// A user address space: a PML4 whose upper half is shared with the kernel.
pub struct AddressSpace {
    root: u64,
}

impl AddressSpace {
    pub fn new() -> Option<Self> {
        let root = crate::pmm::alloc_frame()?;
        let _g = VMM_LOCK.lock();
        // SAFETY: both PML4s are HHDM-mapped; the new one is exclusively ours.
        unsafe {
            let src = &*table(kernel_root());
            let dst = &mut *table(root);
            for i in 256..512 {
                dst[i] = src[i].clone();
            }
        }
        Some(AddressSpace { root })
    }

    pub fn root(&self) -> u64 {
        self.root
    }

    pub fn map(&self, virt: u64, phys: u64, flags: F) -> Result<(), MapError> {
        assert!(virt < USER_END, "AddressSpace::map outside user range");
        map_in(self.root, virt, phys, flags)
    }

    pub fn unmap(&self, virt: u64) -> Result<u64, UnmapError> {
        unmap_in(self.root, virt)
    }

    pub fn protect(&self, virt: u64, flags: F) -> Result<(), UnmapError> {
        protect_in(self.root, virt, flags)
    }

    pub fn translate(&self, virt: u64) -> Option<(u64, F)> {
        translate_in(self.root, virt)
    }

    /// Remove every present page in `[start, end)`. `f(virt, phys, flags)` is called for each, after
    /// the TLB shootdown (so the callee may free the frame). Walks sparse ranges quickly.
    pub fn unmap_range(&self, start: u64, end: u64, mut f: impl FnMut(u64, u64, F)) {
        assert!(end <= USER_END && start % 4096 == 0);
        let mut va = start;
        while va < end {
            let chunk_end = ((va & !0x1F_FFFF) + 0x20_0000).min(end);
            let mut removed: alloc::vec::Vec<(u64, u64, F)> = alloc::vec::Vec::new();
            {
                let _g = VMM_LOCK.lock();
                // SAFETY: user tables of this space, HHDM-mapped, lock held.
                unsafe {
                    match walk(self.root, va, false, F::empty()) {
                        Ok(Some(p1)) => {
                            let mut a = va;
                            while a < chunk_end {
                                let e = &mut (&mut *p1)[idx(a, 12)];
                                if e.flags().contains(F::PRESENT) {
                                    removed.push((a, e.addr().as_u64(), e.flags()));
                                    e.set_unused();
                                }
                                a += 4096;
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !removed.is_empty() {
                for &(a, _, _) in &removed {
                    flush(a);
                }
                crate::smp::tlb_shootdown(self.root);
                for (a, ph, fl) in removed {
                    f(a, ph, fl);
                }
            }
            va = chunk_end;
        }
    }

    /// Rewrite the flags of every present page in `[start, end)`: `f(virt, phys, old)` returns the
    /// new flags (`None` = leave the page alone). One TLB shootdown per 2 MiB window.
    pub fn modify_range(&self, start: u64, end: u64, mut f: impl FnMut(u64, u64, F) -> Option<F>) {
        assert!(end <= USER_END && start % 4096 == 0);
        let mut va = start;
        while va < end {
            let chunk_end = ((va & !0x1F_FFFF) + 0x20_0000).min(end);
            let mut changed = false;
            {
                let _g = VMM_LOCK.lock();
                // SAFETY: as in `unmap_range`.
                unsafe {
                    if let Ok(Some(p1)) = walk(self.root, va, false, F::empty()) {
                        let mut a = va;
                        while a < chunk_end {
                            let e = &mut (&mut *p1)[idx(a, 12)];
                            if e.flags().contains(F::PRESENT) {
                                if let Some(nf) = f(a, e.addr().as_u64(), e.flags()) {
                                    let addr = e.addr();
                                    e.set_addr(addr, nf | F::PRESENT);
                                    flush(a);
                                    changed = true;
                                }
                            }
                            a += 4096;
                        }
                    }
                }
            }
            if changed {
                crate::smp::tlb_shootdown(self.root);
            }
            va = chunk_end;
        }
    }

    /// Call `f(virt, phys, flags)` for every present page in `[start, end)` (read-only walk).
    pub fn for_each_page(&self, start: u64, end: u64, mut f: impl FnMut(u64, u64, F)) {
        let mut va = start;
        while va < end {
            let chunk_end = ((va & !0x1F_FFFF) + 0x20_0000).min(end);
            let _g = VMM_LOCK.lock();
            // SAFETY: read-only walk of this space's tables, lock held.
            unsafe {
                if let Ok(Some(p1)) = walk(self.root, va, false, F::empty()) {
                    let mut a = va;
                    while a < chunk_end {
                        let e = &(&*p1)[idx(a, 12)];
                        if e.flags().contains(F::PRESENT) {
                            f(a, e.addr().as_u64(), e.flags());
                        }
                        a += 4096;
                    }
                }
            }
            va = chunk_end;
        }
    }

    /// Load this space into CR3 (no-op if already active).
    pub fn activate(&self) {
        activate_root(self.root);
    }

    /// Take over the lower half of `other`, leaving `other` empty. `self`'s lower half must be
    /// empty (`clear_user`) and not loaded on any CPU; the caller reloads CR3 afterwards.
    pub fn adopt_user(&self, other: &AddressSpace) {
        let _g = VMM_LOCK.lock();
        // SAFETY: both PML4s are HHDM-mapped and only touched under the lock.
        unsafe {
            let dst = &mut *table(self.root);
            let src = &mut *table(other.root);
            for i in 0..256 {
                assert!(!dst[i].flags().contains(F::PRESENT), "adopt_user into a populated space");
                dst[i] = src[i].clone();
                src[i].set_unused();
            }
        }
    }

    /// Free every user page and page-table frame in the lower half.
    pub fn clear_user(&self) {
        let _g = VMM_LOCK.lock();
        // SAFETY: lower-half tables belong only to this space; lock held.
        unsafe {
            let p4 = &mut *table(self.root);
            for i in 0..256 {
                if !p4[i].flags().contains(F::PRESENT) {
                    continue;
                }
                let p3f = p4[i].addr().as_u64();
                let p3 = &mut *table(p3f);
                for j in 0..512 {
                    if !p3[j].flags().contains(F::PRESENT) {
                        continue;
                    }
                    let p2f = p3[j].addr().as_u64();
                    let p2 = &mut *table(p2f);
                    for k in 0..512 {
                        if !p2[k].flags().contains(F::PRESENT) {
                            continue;
                        }
                        let p1f = p2[k].addr().as_u64();
                        let p1 = &mut *table(p1f);
                        for l in 0..512 {
                            if p1[l].flags().contains(F::PRESENT) {
                                crate::pmm::frame_put(p1[l].addr().as_u64());
                            }
                        }
                        crate::pmm::free_frame(p1f);
                    }
                    crate::pmm::free_frame(p2f);
                }
                crate::pmm::free_frame(p3f);
                p4[i].set_unused();
            }
        }
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        assert_ne!(current_root(), self.root, "dropping the active address space");
        assert!(
            crate::percpu::iter().all(|c| c.root.load(core::sync::atomic::Ordering::SeqCst) != self.root),
            "dropping an address space that is still loaded on another cpu"
        );
        self.clear_user();
        crate::pmm::free_frame(self.root);
    }
}

pub fn activate_root(root: u64) {
    // Interrupts off: the CPU must not change between publishing the root and loading it.
    let _irq = crate::sync::IrqGuard::new();
    if current_root() != root {
        use x86_64::structures::paging::PhysFrame;
        // Publish first (SeqCst), so a concurrent shootdown that misses this CPU in its scan is
        // guaranteed to have changed the page tables before our CR3 load walks them.
        crate::percpu::this_cpu().root.store(root, core::sync::atomic::Ordering::SeqCst);
        let frame = PhysFrame::containing_address(x86_64::PhysAddr::new(root));
        // SAFETY: `root` is a valid PML4 whose upper half mirrors the kernel's.
        unsafe { Cr3::write(frame, x86_64::registers::control::Cr3Flags::empty()) };
    }
}

/// First address above user space.
pub const USER_END: u64 = 0x0000_8000_0000_0000;

/// Flags for device memory: uncached.
pub const MMIO: F = F::from_bits_truncate(F::NO_CACHE.bits() | F::WRITE_THROUGH.bits());
/// Flags for ordinary RAM-backed firmware tables.
pub const NORMAL: F = F::empty();
