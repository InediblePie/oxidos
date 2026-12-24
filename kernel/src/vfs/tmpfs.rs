//! In-memory filesystem: `/tmp`, and the whole root when the system runs from RAM (no root
//! disk, or `root=ram`; then it is populated from the initramfs).
//!
//! File contents live in page frames (`pmm`), not in the kernel heap, so tmpfs is bounded by RAM
//! (`NoSpc` when only the user reserve is left) and a big file never exhausts the heap. A file's
//! frames are also what `mmap` maps (`cache_page`), so mappings and `read`/`write` share memory.

use super::*;
use alloc::collections::BTreeMap;

pub struct TmpFs {
    root: Arc<TmpDir>,
}

impl TmpFs {
    pub fn new() -> Arc<Self> {
        Arc::new(TmpFs { root: TmpDir::new(Cred::ROOT) })
    }
}

impl FileSystem for TmpFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }
}

/// Mutable permission/ownership/time data shared by tmpfs node types.
struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    atime: u64,
    mtime: u64,
    ctime: u64,
}

impl Attr {
    fn new(kind: FileKind, owner: Cred) -> Mutex<Attr> {
        let now = now_ns();
        let mode = match kind {
            FileKind::Dir => 0o755,
            FileKind::Symlink => 0o777,
            _ => 0o644,
        };
        Mutex::new(Attr { mode, uid: owner.uid, gid: owner.gid, nlink: 1, atime: now, mtime: now, ctime: now })
    }
    fn apply(attr: &Mutex<Attr>, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>) {
        let mut a = attr.lock();
        if let Some(m) = mode {
            a.mode = m;
        }
        if let Some(u) = uid {
            a.uid = u;
        }
        if let Some(g) = gid {
            a.gid = g;
        }
        a.ctime = now_ns();
    }
    /// The contents changed.
    fn modified(attr: &Mutex<Attr>) {
        let now = now_ns();
        let mut a = attr.lock();
        a.mtime = now;
        a.ctime = now;
    }
    fn links(attr: &Mutex<Attr>, delta: i32) {
        let mut a = attr.lock();
        a.nlink = a.nlink.saturating_add_signed(delta);
        a.ctime = now_ns();
    }
}

/// Every tmpfs node implements the same attribute accessors.
macro_rules! tmp_attrs {
    () => {
        fn mode(&self) -> u32 {
            self.attr.lock().mode
        }
        fn uid(&self) -> u32 {
            self.attr.lock().uid
        }
        fn gid(&self) -> u32 {
            self.attr.lock().gid
        }
        fn nlink(&self) -> u32 {
            self.attr.lock().nlink
        }
        fn atime_ns(&self) -> u64 {
            self.attr.lock().atime
        }
        fn mtime_ns(&self) -> u64 {
            self.attr.lock().mtime
        }
        fn ctime_ns(&self) -> u64 {
            self.attr.lock().ctime
        }
        fn set_attr(&self, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
            Attr::apply(&self.attr, mode, uid, gid);
            Ok(())
        }
        fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<()> {
            let mut a = self.attr.lock();
            if let Some(t) = atime {
                a.atime = t;
            }
            if let Some(t) = mtime {
                a.mtime = t;
            }
            a.ctime = now_ns();
            Ok(())
        }
        fn volume(&self) -> u64 {
            1
        }
        fn added_link(&self) {
            Attr::links(&self.attr, 1);
        }
        fn dropped_link(&self) {
            Attr::links(&self.attr, -1);
        }
        fn statfs(&self) -> Result<abi::StatFs> {
            Ok(abi::StatFs {
                block_size: 4096,
                _pad: 0,
                blocks: frame_limit() as u64,
                free_blocks: frame_limit().saturating_sub(frames()).min(crate::pmm::free_frames()) as u64,
                files: u32::MAX as u64,
                free_files: u32::MAX as u64,
            })
        }
    };
}

struct TmpDir {
    id: u64,
    attr: Mutex<Attr>,
    entries: Mutex<BTreeMap<String, Arc<dyn Inode>>>,
}

impl TmpDir {
    fn new(owner: Cred) -> Arc<Self> {
        Arc::new(TmpDir { id: next_inode_id(), attr: Attr::new(FileKind::Dir, owner), entries: Mutex::new(BTreeMap::new()) })
    }
}

struct TmpFile {
    id: u64,
    attr: Mutex<Attr>,
    data: Mutex<Pages>,
}

/// A file that is in no directory (`memfd`): it lives as long as something refers to it.
pub fn anonymous(owner: Cred) -> Arc<dyn Inode> {
    let file = TmpFile { id: next_inode_id(), attr: Attr::new(FileKind::File, owner), data: Mutex::new(Pages::default()) };
    file.attr.lock().mode = 0o600;
    Arc::new(file)
}

const PAGE: u64 = 4096;

/// Frames holding tmpfs file data (one per page of every file).
static FRAMES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Frames holding tmpfs file data now.
pub fn frames() -> usize {
    FRAMES.load(Ordering::Relaxed)
}

fn release(frame: u64) {
    FRAMES.fetch_sub(1, Ordering::Relaxed);
    crate::pmm::frame_put(frame);
}

/// A file's contents: its size and the frames of the pages written so far (holes read as zero).
/// Each frame carries one reference owned by the file (mappings take their own).
#[derive(Default)]
struct Pages {
    size: u64,
    frames: BTreeMap<u64, u64>,
}

fn page_bytes(frame: u64) -> &'static mut [u8] {
    // SAFETY: a whole RAM frame in the HHDM, kept alive by the reference the file (or the
    // caller) holds; tmpfs accesses it only under the file's lock, mappings are the user's.
    unsafe { core::slice::from_raw_parts_mut(crate::mem::phys_to_virt(frame) as *mut u8, PAGE as usize) }
}

/// The most frames all tmpfs files may hold: half of RAM. The out-of-memory killer cannot get
/// this memory back, and each page costs kernel heap for its place in the file.
fn frame_limit() -> usize {
    crate::pmm::total_frames() / 2
}

/// A zeroed frame for file data, or `NoSpc` when tmpfs is full or RAM is down to the reserve user
/// memory must leave (after asking the block caches to give back clean blocks).
fn data_frame() -> Result<u64> {
    if frames() >= frame_limit() {
        return Err(Errno::NoSpc);
    }
    let f = match crate::pmm::alloc_frame_keeping(crate::pmm::USER_RESERVE) {
        Some(f) => f,
        None => {
            crate::bufcache::shrink_all(256);
            crate::pmm::alloc_frame_keeping(crate::pmm::USER_RESERVE).ok_or(Errno::NoSpc)?
        }
    };
    FRAMES.fetch_add(1, Ordering::Relaxed);
    Ok(f)
}

impl Pages {
    fn frame(&mut self, idx: u64) -> Result<u64> {
        if let Some(&f) = self.frames.get(&idx) {
            return Ok(f);
        }
        let f = data_frame()?;
        self.frames.insert(idx, f);
        Ok(f)
    }

    /// Drop pages past `size` and zero the tail of the last one, so a later extension reads zeros.
    fn cut(&mut self, size: u64) {
        let keep = size.div_ceil(PAGE);
        for (_, f) in self.frames.split_off(&keep) {
            release(f);
        }
        if size % PAGE != 0 {
            if let Some(&f) = self.frames.get(&(size / PAGE)) {
                page_bytes(f)[(size % PAGE) as usize..].fill(0);
            }
        }
        self.size = size;
    }
}

impl Drop for TmpFile {
    fn drop(&mut self) {
        for (_, f) in core::mem::take(&mut self.data.get_mut().frames) {
            release(f);
        }
    }
}

struct TmpLink {
    id: u64,
    attr: Mutex<Attr>,
    target: String,
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(Errno::Inval);
    }
    if name.len() > abi::NAME_MAX {
        return Err(Errno::NameTooLong);
    }
    Ok(())
}

impl Inode for TmpDir {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Dir
    }
    tmp_attrs!();
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        self.entries.lock().get(name).cloned().ok_or(Errno::NoEnt)
    }
    fn create(&self, name: &str, kind: FileKind, owner: Cred) -> Result<Arc<dyn Inode>> {
        check_name(name)?;
        let mut e = self.entries.lock();
        if e.contains_key(name) {
            return Err(Errno::Exist);
        }
        let node: Arc<dyn Inode> = match kind {
            FileKind::Dir => TmpDir::new(owner),
            FileKind::File => Arc::new(TmpFile { id: next_inode_id(), attr: Attr::new(FileKind::File, owner), data: Mutex::new(Pages::default()) }),
            _ => return Err(Errno::Inval),
        };
        e.insert(String::from(name), node.clone());
        drop(e);
        Attr::modified(&self.attr);
        Ok(node)
    }
    fn symlink(&self, name: &str, target: &str, owner: Cred) -> Result<Arc<dyn Inode>> {
        check_name(name)?;
        let mut e = self.entries.lock();
        if e.contains_key(name) {
            return Err(Errno::Exist);
        }
        let node: Arc<dyn Inode> = Arc::new(TmpLink { id: next_inode_id(), attr: Attr::new(FileKind::Symlink, owner), target: String::from(target) });
        e.insert(String::from(name), node.clone());
        drop(e);
        Attr::modified(&self.attr);
        Ok(node)
    }
    fn link(&self, name: &str, inode: Arc<dyn Inode>) -> Result<()> {
        check_name(name)?;
        let mut e = self.entries.lock();
        if e.contains_key(name) {
            return Err(Errno::Exist);
        }
        inode.added_link();
        e.insert(String::from(name), inode);
        drop(e);
        Attr::modified(&self.attr);
        Ok(())
    }
    fn unlink(&self, name: &str) -> Result<()> {
        let mut e = self.entries.lock();
        let node = e.get(name).ok_or(Errno::NoEnt)?;
        if node.kind() == FileKind::Dir && matches!(node.readdir_at(0), Ok(Some(_))) {
            return Err(Errno::NotEmpty);
        }
        let node = e.remove(name).unwrap();
        drop(e);
        node.dropped_link();
        Attr::modified(&self.attr);
        Ok(())
    }
    fn remove_entry(&self, name: &str) -> Result<()> {
        let node = self.entries.lock().remove(name).ok_or(Errno::NoEnt)?;
        node.dropped_link();
        Attr::modified(&self.attr);
        Ok(())
    }
    fn readdir_at(&self, index: usize) -> Result<Option<DirItem>> {
        Ok(self.entries.lock().iter().nth(index).map(|(n, i)| (n.clone(), i.kind(), i.id())))
    }
}

impl Inode for TmpFile {
    fn id(&self) -> u64 {
        self.id
    }
    tmp_attrs!();
    fn kind(&self) -> FileKind {
        FileKind::File
    }
    fn size(&self) -> u64 {
        self.data.lock().size
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let d = self.data.lock();
        let end = off.saturating_add(buf.len() as u64).min(d.size);
        let mut pos = off;
        while pos < end {
            let (idx, at) = (pos / PAGE, (pos % PAGE) as usize);
            let n = ((PAGE - at as u64).min(end - pos)) as usize;
            let out = &mut buf[(pos - off) as usize..][..n];
            match d.frames.get(&idx) {
                Some(&f) => out.copy_from_slice(&page_bytes(f)[at..at + n]),
                None => out.fill(0),
            }
            pos += n as u64;
        }
        drop(d);
        let n = end.saturating_sub(off) as usize;
        if n > 0 {
            self.attr.lock().atime = now_ns();
        }
        Ok(n)
    }
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<usize> {
        let mut d = self.data.lock();
        off.checked_add(buf.len() as u64).ok_or(Errno::Range)?;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let (idx, at) = (pos / PAGE, (pos % PAGE) as usize);
            let n = (PAGE as usize - at).min(buf.len() - done);
            let f = match d.frame(idx) {
                Ok(f) => f,
                // Out of memory part-way: report what was written, as a short write.
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            };
            page_bytes(f)[at..at + n].copy_from_slice(&buf[done..done + n]);
            done += n;
            d.size = d.size.max(pos + n as u64);
        }
        drop(d);
        Attr::modified(&self.attr);
        Ok(done)
    }
    fn truncate(&self, size: u64) -> Result<()> {
        let mut d = self.data.lock();
        if size < d.size {
            d.cut(size);
        } else {
            d.size = size; // the new range is a hole
        }
        drop(d);
        Attr::modified(&self.attr);
        Ok(())
    }
    /// The file's own frame for page `idx` (allocated for a hole), so a mapping and `read`/`write`
    /// are the same memory.
    fn cache_page(&self, idx: u64) -> Result<Option<u64>> {
        let mut d = self.data.lock();
        if idx * PAGE >= d.size {
            return Ok(None);
        }
        let f = d.frame(idx)?;
        crate::pmm::frame_get(f);
        Ok(Some(f))
    }
}

impl Inode for TmpLink {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Symlink
    }
    tmp_attrs!();
    fn size(&self) -> u64 {
        self.target.len() as u64
    }
    fn read_link(&self) -> Result<String> {
        Ok(self.target.clone())
    }
}
