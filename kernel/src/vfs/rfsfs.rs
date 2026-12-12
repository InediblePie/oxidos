//! VFS adapter for the on-disk RFS filesystem (`crates/rfs`) on top of a disk partition and the
//! write-back block cache.
//!
//! One blocking mutex serialises all operations on a volume. Inodes are cheap handles
//! (`RfsInode { volume, ino }`); the volume counts how many handles exist per inode so that a file
//! unlinked while still open keeps its data until the last handle is dropped (POSIX semantics).
//! If the machine stops in between, the next mount frees such orphans (`reap_orphans`).
//!
//! Metadata is journaled by `rfs`; this layer decides *when* a transaction commits: the
//! `rfs-flush` task commits and flushes every second, `fsync`/`sync` do it on demand, and `rfs`
//! itself commits early when a transaction fills up. The block cache's pages are physical frames
//! (`bufcache`), shared with the page cache for `mmap`.

use super::*;
use crate::bufcache::{self, FrameStore, Shrink};
use crate::storage::SharedDisk;
use crate::sync::Mutex as BlockingMutex;
use alloc::collections::{BTreeMap, BTreeSet};
use blockcache::{BlockCache, Partition};
use core::sync::atomic::{AtomicU64, Ordering};
use rfs::{Ino, Kind, Rfs};

type Disk = BlockCache<Partition<SharedDisk>, FrameStore>;

static NEXT_VOLUME: AtomicU64 = AtomicU64::new(2); // 1 is tmpfs

fn errno(e: rfs::Error) -> Errno {
    use rfs::Error::*;
    match e {
        Io(_) | Corrupt | CannotUpgrade => Errno::Io,
        NoEnt => Errno::NoEnt,
        Exist => Errno::Exist,
        NotDir => Errno::NotDir,
        IsDir => Errno::IsDir,
        NotEmpty => Errno::NotEmpty,
        NoSpc => Errno::NoSpc,
        NameTooLong => Errno::NameTooLong,
        Inval | BadFs => Errno::Inval,
        TooBig => Errno::Range,
        Perm => Errno::Perm,
    }
}

fn clock() -> u64 {
    now_ns()
}

struct Volume {
    id: u64,
    fs: BlockingMutex<Rfs<Disk>>,
    /// Number of live `RfsInode` handles per inode number.
    live: crate::sync::SpinLock<BTreeMap<Ino, u32>>,
    /// Inodes with no directory entry left that still have live handles; reaped when the last goes.
    orphans: crate::sync::SpinLock<BTreeSet<Ino>>,
}

impl Volume {
    fn node(self: &Arc<Self>, ino: Ino, kind: Kind) -> Arc<RfsInode> {
        *self.live.lock().entry(ino).or_insert(0) += 1;
        Arc::new(RfsInode { vol: self.clone(), ino, kind })
    }

    /// An entry was removed from some directory; free the inode now or once it is closed.
    /// Called with the volume lock held (`fs`).
    fn after_unlink(&self, fs: &mut Rfs<Disk>, ino: Ino, links_left: u16) -> Result<()> {
        if links_left > 0 {
            return Ok(());
        }
        if self.live.lock().get(&ino).copied().unwrap_or(0) > 0 {
            self.orphans.lock().insert(ino);
            Ok(())
        } else {
            fs.reap(ino).map_err(errno)
        }
    }
}

impl Shrink for Volume {
    fn shrink(&self, want: usize) -> usize {
        // Never wait for the volume lock here: the caller may be a task that is inside the
        // filesystem itself (needing a frame for the cache).
        match self.fs.try_lock() {
            Some(mut fs) => fs.device_mut().shrink_clean(want),
            None => 0,
        }
    }
    fn usage(&self) -> Option<(usize, usize)> {
        let fs = self.fs.try_lock()?;
        Some((fs.device().cached_blocks(), fs.device().dirty_blocks()))
    }
}

pub struct RfsFs {
    vol: Arc<Volume>,
    root: Arc<RfsInode>,
}

impl RfsFs {
    pub fn mount(dev: Partition<SharedDisk>) -> core::result::Result<Arc<RfsFs>, rfs::Error> {
        let cache = BlockCache::with_store(dev, bufcache::capacity(), FrameStore);
        let mut fs = Rfs::mount(cache)?;
        fs.set_clock(clock);
        let j = fs.journal_stats();
        if j.upgraded {
            info!("rfs: upgraded a version 1 volume (journal added)");
        }
        if j.replayed_txs > 0 {
            info!("rfs: replayed the journal ({} blocks) after an unclean shutdown", j.replayed_blocks);
        }
        let orphans = fs.reap_orphans()?;
        if orphans > 0 {
            info!("rfs: freed {orphans} orphaned inode(s) left from the previous run");
        }
        fs.flush()?;
        let s = fs.statfs();
        info!(
            "rfs: {} MiB volume, {} blocks and {} inodes free, journal {} blocks, cache up to {} MiB",
            fs.superblock().block_count * 4096 / (1024 * 1024),
            s.free_blocks,
            s.free_inodes,
            fs.superblock().journal_blocks,
            fs.device().capacity() * 4 / 1024
        );
        let vol = Arc::new(Volume {
            id: NEXT_VOLUME.fetch_add(1, Ordering::Relaxed),
            fs: BlockingMutex::new(fs),
            live: crate::sync::SpinLock::new(BTreeMap::new()),
            orphans: crate::sync::SpinLock::new(BTreeSet::new()),
        });
        let shrinker: Arc<dyn Shrink> = vol.clone();
        bufcache::register(Arc::downgrade(&shrinker));
        let root = vol.node(rfs::ROOT_INO, Kind::Dir);
        let fs = Arc::new(RfsFs { vol, root });
        // Background writeback so data reaches the disk even if nobody calls `sync`.
        let weak = Arc::downgrade(&fs);
        crate::sched::spawn("rfs-flush", move || {
            loop {
                crate::sched::sleep_ms(1000);
                match weak.upgrade() {
                    Some(fs) => {
                        crate::pagecache::sync_all(); // stores through shared mappings
                        let _ = fs.sync();
                    }
                    None => return,
                }
            }
        });
        Ok(fs)
    }
}

impl FileSystem for RfsFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }
    fn sync(&self) -> Result<()> {
        self.vol.fs.lock().flush().map_err(errno)
    }
}

pub struct RfsInode {
    vol: Arc<Volume>,
    ino: Ino,
    kind: Kind,
}

impl Drop for RfsInode {
    fn drop(&mut self) {
        let last = {
            let mut live = self.vol.live.lock();
            let n = live.get_mut(&self.ino).expect("live count missing");
            *n -= 1;
            if *n == 0 {
                live.remove(&self.ino);
                true
            } else {
                false
            }
        };
        if last && self.vol.orphans.lock().remove(&self.ino) {
            // The last handle to an unlinked file just went away: free its blocks.
            if let Err(e) = self.vol.fs.lock().reap(self.ino) {
                warn!("rfs: failed to free inode {}: {e:?}", self.ino);
            }
        }
    }
}

fn to_kind(k: FileKind) -> Result<Kind> {
    match k {
        FileKind::File => Ok(Kind::File),
        FileKind::Dir => Ok(Kind::Dir),
        _ => Err(Errno::Inval),
    }
}

fn from_kind(k: Kind) -> FileKind {
    match k {
        Kind::File => FileKind::File,
        Kind::Dir => FileKind::Dir,
        Kind::Symlink => FileKind::Symlink,
    }
}

impl RfsInode {
    fn st(&self) -> Result<rfs::Stat> {
        self.vol.fs.lock().stat(self.ino).map_err(errno)
    }
}

impl Inode for RfsInode {
    fn id(&self) -> u64 {
        self.ino as u64
    }
    fn kind(&self) -> FileKind {
        from_kind(self.kind)
    }
    fn size(&self) -> u64 {
        self.st().map_or(0, |s| s.size)
    }
    fn mode(&self) -> u32 {
        self.st().map_or(0, |s| s.perm as u32)
    }
    fn uid(&self) -> u32 {
        self.st().map_or(0, |s| s.uid)
    }
    fn gid(&self) -> u32 {
        self.st().map_or(0, |s| s.gid)
    }
    fn nlink(&self) -> u32 {
        self.st().map_or(0, |s| s.nlink as u32)
    }
    fn atime_ns(&self) -> u64 {
        self.st().map_or(0, |s| s.atime)
    }
    fn mtime_ns(&self) -> u64 {
        self.st().map_or(0, |s| s.mtime)
    }
    fn ctime_ns(&self) -> u64 {
        self.st().map_or(0, |s| s.ctime)
    }
    fn stat(&self) -> Stat {
        match self.st() {
            Ok(s) => Stat {
                kind: from_kind(s.kind) as u32,
                mode: s.perm as u32,
                uid: s.uid,
                gid: s.gid,
                size: s.size,
                inode: s.ino as u64,
                nlink: s.nlink as u32,
                _pad: 0,
                atime_ns: s.atime,
                mtime_ns: s.mtime,
                ctime_ns: s.ctime,
                volume: self.vol.id,
            },
            Err(_) => Stat::default(),
        }
    }
    fn volume(&self) -> u64 {
        self.vol.id
    }
    fn set_attr(&self, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
        self.vol.fs.lock().set_attr(self.ino, mode.map(|m| (m & 0o7777) as u16), uid, gid).map_err(errno)
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        self.vol.fs.lock().read(self.ino, off, buf).map_err(errno)
    }
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<usize> {
        self.vol.fs.lock().write(self.ino, off, buf).map_err(errno)
    }
    fn set_times(&self, atime: Option<u64>, mtime: Option<u64>) -> Result<()> {
        self.vol.fs.lock().set_times(self.ino, atime, mtime).map_err(errno)
    }
    fn truncate(&self, size: u64) -> Result<()> {
        self.vol.fs.lock().truncate(self.ino, size).map_err(errno)
    }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        let mut fs = self.vol.fs.lock();
        let ino = fs.lookup(self.ino, name).map_err(errno)?;
        let kind = fs.stat(ino).map_err(errno)?.kind;
        Ok(self.vol.node(ino, kind))
    }
    fn create(&self, name: &str, kind: FileKind, owner: Cred) -> Result<Arc<dyn Inode>> {
        let k = to_kind(kind)?;
        let perm = if k == Kind::Dir { 0o755 } else { 0o644 };
        let mut fs = self.vol.fs.lock();
        let ino = fs.create(self.ino, name, k, perm, owner.uid, owner.gid).map_err(errno)?;
        Ok(self.vol.node(ino, k))
    }
    fn symlink(&self, name: &str, target: &str, owner: Cred) -> Result<Arc<dyn Inode>> {
        let mut fs = self.vol.fs.lock();
        let ino = fs.symlink(self.ino, name, target, owner.uid, owner.gid).map_err(errno)?;
        Ok(self.vol.node(ino, Kind::Symlink))
    }
    fn read_link(&self) -> Result<String> {
        self.vol.fs.lock().readlink(self.ino).map_err(errno)
    }
    fn link(&self, name: &str, inode: Arc<dyn Inode>) -> Result<()> {
        if inode.volume() != self.vol.id {
            return Err(Errno::XDev);
        }
        self.vol.fs.lock().link(self.ino, name, inode.id() as Ino).map_err(errno)
    }
    fn unlink(&self, name: &str) -> Result<()> {
        let mut fs = self.vol.fs.lock();
        let (ino, left) = fs.unlink(self.ino, name, true).map_err(errno)?;
        self.vol.after_unlink(&mut fs, ino, left)
    }
    fn remove_entry(&self, name: &str) -> Result<()> {
        let mut fs = self.vol.fs.lock();
        let (ino, left) = fs.unlink(self.ino, name, false).map_err(errno)?;
        self.vol.after_unlink(&mut fs, ino, left)
    }
    /// One journal transaction: either the old name or the new one exists after a crash, and a
    /// replaced target disappears in the same step.
    fn rename_entry(&self, name: &str, new_dir: &Arc<dyn Inode>, new_name: &str) -> Result<()> {
        if new_dir.volume() != self.vol.id {
            return Err(Errno::XDev);
        }
        let mut fs = self.vol.fs.lock();
        match fs.rename(self.ino, name, new_dir.id() as Ino, new_name).map_err(errno)? {
            Some((ino, left)) => self.vol.after_unlink(&mut fs, ino, left),
            None => Ok(()),
        }
    }
    fn readdir_at(&self, index: usize) -> Result<Option<DirItem>> {
        let e = self.vol.fs.lock().readdir(self.ino, index).map_err(errno)?;
        Ok(e.map(|e| (e.name, from_kind(e.kind), e.ino as u64)))
    }
    /// Commit the journal and flush the device. The whole volume goes out together (a file's
    /// data is flushed by the same barrier that orders it before the metadata), so `datasync`
    /// makes no difference.
    fn fsync(&self, _datasync: bool) -> Result<()> {
        self.vol.fs.lock().flush().map_err(errno)
    }
    fn statfs(&self) -> Result<abi::StatFs> {
        let s = self.vol.fs.lock().statfs();
        Ok(abi::StatFs { block_size: s.block_size, _pad: 0, blocks: s.blocks, free_blocks: s.free_blocks, files: s.inodes, free_files: s.free_inodes })
    }
    fn cache_page(&self, idx: u64) -> Result<Option<u64>> {
        if self.kind != Kind::File {
            return Ok(None);
        }
        let mut fs = self.vol.fs.lock();
        let Some(blk) = fs.map_block(self.ino, idx).map_err(errno)? else { return Ok(None) };
        fs.device_mut().share_page(blk).map_err(|_| Errno::Io)
    }
    fn cache_page_dirty(&self, idx: u64) {
        let mut fs = self.vol.fs.lock();
        if let Ok(Some(blk)) = fs.map_block(self.ino, idx) {
            fs.device_mut().mark_dirty(blk);
        }
    }
}
