//! Page cache for memory-mapped files.
//!
//! Every file that is mapped has one `PageFile` (found again by volume + inode id) holding the
//! 4 KiB frames mapped into any process; all private and shared mappings of the file use the same
//! frames, so mappings are coherent with each other. `read`/`write`/truncate on open files call the
//! hooks at the bottom (`note_write`, `before_read`, `note_truncate`), which keep the frames and
//! the file consistent. Dirty shared pages are written back by `msync`, `unmap`, process exit,
//! `sync` and just before a `read` of the file.
//!
//! The cache lives exactly as long as some mapping refers to the file (the `Arc<PageFile>` held by
//! the area list). For filesystems with a block cache of page frames (RFS, see `bufcache.rs`) the
//! page of a file that is backed by a disk block *is* the block cache's frame (`Inode::cache_page`):
//! `read`/`write` and every mapping see the same memory, nothing is copied and the data is cached
//! once. Such "unified" pages are marked dirty in the block cache instead of being copied back.
//! Holes and filesystems without a frame cache (tmpfs) keep private copies as before.

use crate::sync::Mutex;
use crate::vfs::Inode;
use abi::Errno;
use alloc::{collections::BTreeMap, sync::{Arc, Weak}, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

struct CPage {
    frame: u64,
    /// May be modified through a writable shared mapping, so it needs writing back.
    dirty: bool,
    /// The frame is the filesystem's own cache page (shared, not a private copy).
    unified: bool,
}

pub struct PageFile {
    inode: Arc<dyn Inode>,
    key: (u64, u64),
    pages: Mutex<BTreeMap<u64, CPage>>,
}

static REGISTRY: crate::sync::SpinLock<BTreeMap<(u64, u64), Weak<PageFile>>> = crate::sync::SpinLock::new(BTreeMap::new());
/// Number of live `PageFile`s; lets the I/O hooks skip all work when nothing is mapped.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

fn key_of(inode: &Arc<dyn Inode>) -> (u64, u64) {
    (inode.volume(), inode.id())
}

/// The cache of `inode`, created on first use.
pub fn file_for(inode: &Arc<dyn Inode>) -> Arc<PageFile> {
    let key = key_of(inode);
    let mut reg = REGISTRY.lock();
    if let Some(a) = reg.get(&key).and_then(Weak::upgrade) {
        return a;
    }
    let a = Arc::new(PageFile { inode: inode.clone(), key, pages: Mutex::new(BTreeMap::new()) });
    reg.insert(key, Arc::downgrade(&a));
    ACTIVE.fetch_add(1, Ordering::Relaxed);
    a
}

fn existing(inode: &Arc<dyn Inode>) -> Option<Arc<PageFile>> {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return None;
    }
    REGISTRY.lock().get(&key_of(inode)).and_then(Weak::upgrade)
}

fn frame_bytes(frame: u64) -> &'static mut [u8] {
    // SAFETY: a whole RAM frame in the HHDM, kept alive by the cache's reference.
    unsafe { core::slice::from_raw_parts_mut(crate::mem::phys_to_virt(frame) as *mut u8, 4096) }
}

impl PageFile {
    pub fn mark_mapped_writable(&self, idx: u64) {
        if let Some(p) = self.pages.lock().get_mut(&idx) {
            p.dirty = true;
        }
    }

    /// Write back dirty pages with index in `[first, last]`. Pages that still have mappers stay
    /// marked dirty (we cannot see their stores); pages nobody maps any more are cleaned.
    pub fn writeback(&self, first: u64, last: u64) -> Result<(), Errno> {
        let size = self.inode.size();
        let mut pages = self.pages.lock();
        let mut result = Ok(());
        for (&idx, p) in pages.range_mut(first..=last) {
            if !p.dirty {
                continue;
            }
            let start = idx * 4096;
            if p.unified {
                self.inode.cache_page_dirty(idx);
            } else if start < size {
                let n = (size - start).min(4096) as usize;
                if let Err(e) = self.inode.write_at(start, &frame_bytes(p.frame)[..n]) {
                    result = Err(e);
                    continue;
                }
            }
            // Owners: this cache (and, for unified pages, the block cache); more means mappers.
            if crate::pmm::frame_refs(p.frame) == 1 + p.unified as u32 {
                p.dirty = false;
            }
        }
        result
    }
}

impl Drop for PageFile {
    fn drop(&mut self) {
        let _ = self.writeback(0, u64::MAX);
        for (_, p) in core::mem::take(&mut *self.pages.lock()) {
            crate::pmm::frame_put(p.frame);
        }
        let mut reg = REGISTRY.lock();
        if reg.get(&self.key).is_some_and(|w| w.strong_count() == 0) {
            reg.remove(&self.key);
        }
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A frame of `file`'s page `idx`, read in on first use. The caller gets its own reference
/// (release with `pmm::frame_put`).
pub fn get(file: &Arc<PageFile>, idx: u64, proc: &crate::proc::Process) -> Result<u64, Errno> {
    let mut pages = file.pages.lock();
    if let Some(p) = pages.get(&idx) {
        crate::pmm::frame_get(p.frame);
        return Ok(p.frame);
    }
    if idx * 4096 >= file.inode.size() {
        return Err(Errno::Fault); // beyond EOF: SIGBUS
    }
    // The filesystem's own cache page, if it has one for this block (its reference is ours).
    if let Some(frame) = file.inode.cache_page(idx)? {
        pages.insert(idx, CPage { frame, dirty: false, unified: true });
        crate::pmm::frame_get(frame);
        return Ok(frame);
    }
    let frame = proc.alloc_user_frame()?;
    match file.inode.read_at(idx * 4096, frame_bytes(frame)) {
        Ok(_) => {}
        Err(e) => {
            crate::pmm::frame_put(frame);
            return Err(e);
        }
    }
    pages.insert(idx, CPage { frame, dirty: false, unified: false });
    crate::pmm::frame_get(frame);
    Ok(frame)
}

/// How a file is mapped into an address space: carried in each `Back::File` area.
#[derive(Clone)]
pub struct FileMap {
    pub file: Arc<PageFile>,
    /// File offset of the area's first byte.
    pub off: u64,
    pub shared: bool,
    /// The protections this mapping may ever have (`mprotect` cannot exceed them).
    pub max_prot: u32,
}

impl FileMap {
    pub fn advanced(&self, by: u64) -> Self {
        FileMap { off: self.off + by, ..self.clone() }
    }
    pub fn can_merge(&self, len: u64, next: &FileMap) -> bool {
        Arc::ptr_eq(&self.file, &next.file) && self.off + len == next.off && self.shared == next.shared && self.max_prot == next.max_prot
    }
    pub fn offset_of(&self, area_start: u64, page: u64) -> u64 {
        self.off + (page - area_start)
    }
}

impl crate::proc::Process {
    /// Write the dirty pages of a shared file area back to the file.
    pub fn writeback_area(&self, v: &crate::umem::Area) {
        if let crate::umem::Back::File(f) = &v.backing {
            if f.shared {
                let first = f.off / 4096;
                let _ = f.file.writeback(first, first + (v.end - v.start) / 4096 - 1);
            }
        }
    }
}

/// `msync`: write back shared file areas intersecting `[addr, addr+len)`.
pub fn msync(proc: &crate::proc::Process, addr: u64, len: u64) -> Result<(), Errno> {
    if addr % 4096 != 0 || addr.checked_add(len).is_none_or(|e| e > crate::vmm::USER_END) {
        return Err(Errno::Inval);
    }
    let end = addr + mm::align_up(len, 4096);
    let areas: Vec<_> = proc.vmas.lock().iter().filter(|v| v.end > addr && v.start < end).collect();
    let mut result = Ok(());
    for v in areas {
        if let crate::umem::Back::File(f) = &v.backing {
            if f.shared {
                let (s, e) = (v.start.max(addr), v.end.min(end));
                let first = f.offset_of(v.start, s) / 4096;
                if let Err(err) = f.file.writeback(first, first + (e - s) / 4096 - 1) {
                    result = Err(err);
                }
            }
        }
    }
    result
}

/// Write back every dirty mapped page (the `sync` syscall).
pub fn sync_all() {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let files: Vec<_> = REGISTRY.lock().values().filter_map(Weak::upgrade).collect();
    for f in files {
        let _ = f.writeback(0, u64::MAX);
    }
}

// --- hooks called by the file layer -------------------------------------------------------

/// After `write_at(off, data)` succeeded: update cached copies of the written range.
pub fn note_write(inode: &Arc<dyn Inode>, off: u64, data: &[u8]) {
    let Some(f) = existing(inode) else { return };
    let mut pages = f.pages.lock();
    let end = off + data.len() as u64;
    for (&idx, p) in pages.range_mut(off / 4096..end.div_ceil(4096)) {
        if p.unified {
            continue; // the write already went into this very frame
        }
        let (ps, pe) = (idx * 4096, idx * 4096 + 4096);
        let (s, e) = (off.max(ps), end.min(pe));
        frame_bytes(p.frame)[(s - ps) as usize..(e - ps) as usize].copy_from_slice(&data[(s - off) as usize..(e - off) as usize]);
    }
}

/// Before reading the file with `read`: make stores through shared mappings visible.
pub fn before_read(inode: &Arc<dyn Inode>) {
    if let Some(f) = existing(inode) {
        let _ = f.writeback(0, u64::MAX);
    }
}

/// After the file was truncated to `size`: zero the cached bytes past the new end.
pub fn note_truncate(inode: &Arc<dyn Inode>, size: u64) {
    let Some(f) = existing(inode) else { return };
    let mut pages = f.pages.lock();
    for (&idx, p) in pages.range_mut(size / 4096..) {
        let from = size.saturating_sub(idx * 4096) as usize;
        frame_bytes(p.frame)[from.min(4096)..].fill(0);
    }
    // Unified pages wholly past the end lose their disk block: drop them, so a later growth of
    // the file maps whatever block the filesystem allocates then.
    let gone: Vec<u64> = pages.range(size.div_ceil(4096)..).filter(|(_, p)| p.unified).map(|(&i, _)| i).collect();
    for idx in gone {
        if let Some(p) = pages.remove(&idx) {
            crate::pmm::frame_put(p.frame);
        }
    }
}

/// Frames currently held by the page cache.
pub fn cached_frames() -> u64 {
    if ACTIVE.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    let files: Vec<_> = REGISTRY.lock().values().filter_map(Weak::upgrade).collect();
    files.iter().map(|f| f.pages.lock().len() as u64).sum()
}
