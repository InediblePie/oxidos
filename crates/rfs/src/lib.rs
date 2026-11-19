//! RFS: the rust_os on-disk filesystem. See `docs/FS.md` for the format.
//!
//! Pure logic over a [`BlockDevice`], with no kernel dependencies: the kernel mounts it through a
//! thin VFS adapter, and the host tool `tools/rfstool` uses the same code to build and check
//! images. Everything is host-tested (`cargo test -p rfs`).
//!
//! Metadata changes are journaled (see `journal.rs`): every public mutating operation runs inside
//! the *running transaction*, an in-memory overlay of modified metadata blocks. `commit` writes the
//! overlay to the journal area, flushes, then copies it to its home locations. File data goes
//! straight to the device ("ordered mode": it is flushed before the commit that makes it
//! reachable). A crash therefore leaves either the old or the new metadata, never a mixture.
//!
//! Concurrency is the caller's business: every method takes `&mut self`, so the kernel wraps a
//! volume in one blocking mutex.
#![no_std]
extern crate alloc;

use alloc::{boxed::Box, collections::{BTreeMap, BTreeSet}, string::String, vec, vec::Vec};
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};

mod dirs;
mod fsck;
mod journal;

pub use fsck::FsckReport;
pub use journal::JournalStats;

pub const MAGIC: u64 = u64::from_le_bytes(*b"RUSTOSFS");
/// Current on-disk version. Version 1 (no journal, no timestamps) is upgraded in place at mount.
pub const VERSION: u32 = 2;
pub const VERSION_1: u32 = 1;
pub const ROOT_INO: Ino = 1;
pub const INODE_SIZE: usize = 128;
pub const INODES_PER_BLOCK: u32 = (BLOCK_SIZE / INODE_SIZE) as u32;
pub const DIRENT_SIZE: usize = 256;
pub const DIRENTS_PER_BLOCK: usize = BLOCK_SIZE / DIRENT_SIZE;
/// Longest file name in bytes.
pub const NAME_MAX: usize = DIRENT_SIZE - 6;
/// Longest symlink target in bytes.
pub const SYMLINK_MAX: usize = 4095;
const NDIRECT: usize = 12;
const PTRS_PER_BLOCK: usize = BLOCK_SIZE / 4;
const BITS_PER_BLOCK: u64 = (BLOCK_SIZE * 8) as u64;
const P: u64 = PTRS_PER_BLOCK as u64;
/// Largest file size in bytes (direct + single + double + triple indirect: about 4 TiB).
pub const MAX_FILE_SIZE: u64 = (NDIRECT as u64 + P + P * P + P * P * P) * BLOCK_SIZE as u64;

/// Blocks written per transaction step by `write`, and freed per step by `truncate`/`reap`.
/// Bounds the number of metadata blocks one step can dirty (see `OP_RESERVE`).
const CHUNK_BLOCKS: u64 = 8;
/// Upper bound on metadata blocks one step may add to the running transaction. The transaction
/// is committed before a step if it could not absorb this many more.
const OP_RESERVE: usize = 28;
/// Data blocks freed per `shrink` step.
const FREE_BUDGET: usize = 6;

const S_FILE: u16 = 0x8000;
const S_DIR: u16 = 0x4000;
const S_LNK: u16 = 0xA000;
const S_TYPE: u16 = 0xF000;
pub const PERM_MASK: u16 = 0o7777;

pub type Ino = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Io(IoError),
    NoEnt,
    Exist,
    NotDir,
    IsDir,
    NotEmpty,
    NoSpc,
    NameTooLong,
    Inval,
    TooBig,
    /// Hard links to directories are not allowed.
    Perm,
    /// On-disk structures are inconsistent (run fsck).
    Corrupt,
    /// Not an RFS volume (bad magic / version / geometry).
    BadFs,
    /// A version 1 volume that cannot be upgraded (the tail where the journal goes is in use).
    CannotUpgrade,
}

impl From<IoError> for Error {
    fn from(e: IoError) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
}

impl Kind {
    fn bits(self) -> u16 {
        match self {
            Kind::File => S_FILE,
            Kind::Dir => S_DIR,
            Kind::Symlink => S_LNK,
        }
    }
    pub fn code(self) -> u8 {
        match self {
            Kind::File => 1,
            Kind::Dir => 2,
            Kind::Symlink => 3,
        }
    }
    fn from_code(c: u8) -> Option<Kind> {
        match c {
            1 => Some(Kind::File),
            2 => Some(Kind::Dir),
            3 => Some(Kind::Symlink),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub ino: Ino,
    pub kind: Kind,
    /// Permission bits (0o7777).
    pub perm: u16,
    pub nlink: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    /// Nanoseconds since the Unix epoch; 0 if unknown (no clock when it was written).
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: Kind,
    pub ino: Ino,
}

/// Space accounting (`statfs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatFs {
    pub block_size: u32,
    /// Blocks available for files (the whole device minus metadata and the journal).
    pub blocks: u64,
    pub free_blocks: u64,
    pub inodes: u64,
    pub free_inodes: u64,
}

fn get_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(b[o..o + 2].try_into().unwrap())
}
fn get_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn get_u64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn put_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// The superblock `Rfs::mkfs` would write for a device of `block_count` blocks (free counts unset).
fn mkfs_layout(block_count: u64, inodes: Option<u32>) -> Option<Superblock> {
    let want = inodes.unwrap_or((block_count / 4).clamp(32, 1 << 20) as u32);
    let inode_count = want.div_ceil(INODES_PER_BLOCK).max(1) * INODES_PER_BLOCK;
    Superblock {
        version: VERSION,
        block_count,
        inode_count,
        ibitmap_start: 0,
        ibitmap_blocks: 0,
        bbitmap_start: 0,
        bbitmap_blocks: 0,
        itable_start: 0,
        itable_blocks: 0,
        data_start: 0,
        free_blocks: 0,
        free_inodes: 0,
        journal_start: 0,
        journal_blocks: 0,
    }
    .geometry()
}

/// What a volume made by `Rfs::mkfs(dev, inodes)` on a device of `block_count` blocks offers:
/// `(blocks for files and directories, inodes)`, without touching a device. `None` if the
/// device is too small. Lets a caller (the installer) check that its content fits before it
/// erases anything.
pub fn mkfs_capacity(block_count: u64, inodes: Option<u32>) -> Option<(u64, u32)> {
    let sb = mkfs_layout(block_count, inodes)?;
    Some((sb.data_blocks(), sb.inode_count - 1))
}

/// Journal size in blocks for a volume of `block_count` blocks (about 6%, 128 KiB to 16 MiB).
pub fn journal_size(block_count: u64) -> u32 {
    (block_count / 16).clamp(32, 4096) as u32
}

// ---------------------------------------------------------------------------------------------
// On-disk structures
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Superblock {
    pub version: u32,
    pub block_count: u64,
    pub inode_count: u32,
    pub ibitmap_start: u32,
    pub ibitmap_blocks: u32,
    pub bbitmap_start: u32,
    pub bbitmap_blocks: u32,
    pub itable_start: u32,
    pub itable_blocks: u32,
    pub data_start: u32,
    pub free_blocks: u32,
    pub free_inodes: u32,
    /// First block of the journal (== `block_count` when there is none).
    pub journal_start: u32,
    pub journal_blocks: u32,
}

impl Superblock {
    fn encode(&self, b: &mut Block) {
        b.fill(0);
        put_u64(b, 0, MAGIC);
        put_u32(b, 8, self.version);
        put_u32(b, 12, BLOCK_SIZE as u32);
        put_u64(b, 16, self.block_count);
        put_u32(b, 24, self.inode_count);
        put_u32(b, 28, self.ibitmap_start);
        put_u32(b, 32, self.ibitmap_blocks);
        put_u32(b, 36, self.bbitmap_start);
        put_u32(b, 40, self.bbitmap_blocks);
        put_u32(b, 44, self.itable_start);
        put_u32(b, 48, self.itable_blocks);
        put_u32(b, 52, self.data_start);
        put_u32(b, 56, self.free_blocks);
        put_u32(b, 60, self.free_inodes);
        put_u32(b, 64, ROOT_INO);
        put_u32(b, 68, self.journal_start);
        put_u32(b, 72, self.journal_blocks);
    }

    fn decode(b: &Block) -> Result<Superblock> {
        let version = get_u32(b, 8);
        if get_u64(b, 0) != MAGIC || !(version == VERSION || version == VERSION_1) || get_u32(b, 12) != BLOCK_SIZE as u32 {
            return Err(Error::BadFs);
        }
        let sb = Superblock {
            version,
            block_count: get_u64(b, 16),
            inode_count: get_u32(b, 24),
            ibitmap_start: get_u32(b, 28),
            ibitmap_blocks: get_u32(b, 32),
            bbitmap_start: get_u32(b, 36),
            bbitmap_blocks: get_u32(b, 40),
            itable_start: get_u32(b, 44),
            itable_blocks: get_u32(b, 48),
            data_start: get_u32(b, 52),
            free_blocks: get_u32(b, 56),
            free_inodes: get_u32(b, 60),
            journal_start: get_u32(b, 68),
            journal_blocks: get_u32(b, 72),
        };
        let mut sb = sb;
        if version == VERSION_1 {
            // No journal fields in version 1 (they were zero); the journal "starts" at the end.
            sb.journal_start = sb.block_count.min(u32::MAX as u64) as u32;
            sb.journal_blocks = 0;
        }
        if get_u32(b, 64) != ROOT_INO || sb.geometry() != Some(sb) {
            return Err(Error::BadFs);
        }
        Ok(sb)
    }

    /// The layout implied by `version`, `block_count` and `inode_count`, with the free counts
    /// copied from `self`. `None` if the volume is too small. Used both to build and to validate
    /// a volume.
    fn geometry(&self) -> Option<Superblock> {
        let inode_count = self.inode_count;
        if inode_count < 2 || inode_count % INODES_PER_BLOCK != 0 || self.block_count > u32::MAX as u64 {
            return None;
        }
        let journal_blocks = if self.version >= 2 { journal_size(self.block_count) } else { 0 };
        let ibitmap_blocks = (inode_count as u64).div_ceil(BITS_PER_BLOCK) as u32;
        let bbitmap_blocks = self.block_count.div_ceil(BITS_PER_BLOCK) as u32;
        let itable_blocks = inode_count / INODES_PER_BLOCK;
        let ibitmap_start = 1;
        let bbitmap_start = ibitmap_start + ibitmap_blocks;
        let itable_start = bbitmap_start + bbitmap_blocks;
        let data_start = itable_start + itable_blocks;
        // Room for at least the root directory's first block plus a little data.
        if (data_start as u64) + 4 + journal_blocks as u64 > self.block_count {
            return None;
        }
        Some(Superblock {
            ibitmap_start,
            ibitmap_blocks,
            bbitmap_start,
            bbitmap_blocks,
            itable_start,
            itable_blocks,
            data_start,
            journal_blocks,
            journal_start: (self.block_count - journal_blocks as u64) as u32,
            ..*self
        })
    }

    /// Blocks usable for file and directory data.
    fn data_blocks(&self) -> u64 {
        self.journal_start as u64 - self.data_start as u64
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiskInode {
    mode: u16,
    nlink: u16,
    uid: u32,
    gid: u32,
    size: u64,
    mtime: u64,
    direct: [u32; NDIRECT],
    indirect: u32,
    dindirect: u32,
    tindirect: u32,
    atime: u64,
    ctime: u64,
}

impl DiskInode {
    fn kind(&self) -> Option<Kind> {
        match self.mode & S_TYPE {
            S_FILE => Some(Kind::File),
            S_DIR => Some(Kind::Dir),
            S_LNK => Some(Kind::Symlink),
            _ => None,
        }
    }

    fn decode(b: &[u8]) -> DiskInode {
        let mut direct = [0u32; NDIRECT];
        for (i, d) in direct.iter_mut().enumerate() {
            *d = get_u32(b, 32 + i * 4);
        }
        DiskInode {
            mode: get_u16(b, 0),
            nlink: get_u16(b, 2),
            uid: get_u32(b, 4),
            gid: get_u32(b, 8),
            size: get_u64(b, 16),
            mtime: get_u64(b, 24),
            direct,
            indirect: get_u32(b, 80),
            dindirect: get_u32(b, 84),
            tindirect: get_u32(b, 88),
            atime: get_u64(b, 96),
            ctime: get_u64(b, 104),
        }
    }

    fn encode(&self, b: &mut [u8]) {
        b[..INODE_SIZE].fill(0);
        put_u16(b, 0, self.mode);
        put_u16(b, 2, self.nlink);
        put_u32(b, 4, self.uid);
        put_u32(b, 8, self.gid);
        put_u64(b, 16, self.size);
        put_u64(b, 24, self.mtime);
        for (i, d) in self.direct.iter().enumerate() {
            put_u32(b, 32 + i * 4, *d);
        }
        put_u32(b, 80, self.indirect);
        put_u32(b, 84, self.dindirect);
        put_u32(b, 88, self.tindirect);
        put_u64(b, 96, self.atime);
        put_u64(b, 104, self.ctime);
    }
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains('/') || name.contains('\0') || name == "." || name == ".." {
        return Err(Error::Inval);
    }
    if name.len() > NAME_MAX {
        return Err(Error::NameTooLong);
    }
    Ok(())
}

/// How `bmap` treats a missing block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Map {
    Lookup,
    /// Allocate a data block (contents unspecified: the caller fills it).
    Data,
    /// Allocate a metadata block (zero-filled in the transaction).
    Meta,
}

/// Where block `idx` of a file hangs in the pointer tree.
enum Path {
    Direct(usize),
    /// Which root pointer, and the slot at each table level (outermost first).
    Tree(u8, [usize; 3], usize),
}

fn block_path(idx: u64) -> Result<Path> {
    if idx < NDIRECT as u64 {
        return Ok(Path::Direct(idx as usize));
    }
    let i = idx - NDIRECT as u64;
    if i < P {
        return Ok(Path::Tree(0, [i as usize, 0, 0], 1));
    }
    let i = i - P;
    if i < P * P {
        return Ok(Path::Tree(1, [(i / P) as usize, (i % P) as usize, 0], 2));
    }
    let i = i - P * P;
    if i < P * P * P {
        return Ok(Path::Tree(2, [(i / (P * P)) as usize, ((i / P) % P) as usize, (i % P) as usize], 3));
    }
    Err(Error::TooBig)
}

// ---------------------------------------------------------------------------------------------
// The filesystem
// ---------------------------------------------------------------------------------------------

/// The running transaction: metadata blocks modified since the last commit.
#[derive(Default)]
pub(crate) struct Tx {
    overlay: BTreeMap<u64, Box<Block>>,
    /// Blocks freed in this transaction: not reusable until it commits (their old contents are
    /// still what the on-disk metadata describes).
    freed: BTreeSet<u32>,
    seq: u64,
}

/// What `begin_op` remembers so a failed operation can be rolled back.
#[derive(Default)]
struct Undo {
    active: bool,
    blocks: Vec<(u64, Option<Box<Block>>)>,
    seen: BTreeSet<u64>,
    sb: Option<(Superblock, bool)>,
    hints: (u64, u32),
    freed: Vec<u32>,
}

pub struct Rfs<D: BlockDevice> {
    pub(crate) dev: D,
    pub(crate) sb: Superblock,
    pub(crate) sb_dirty: bool,
    block_hint: u64,
    inode_hint: u32,
    pub(crate) tx: Tx,
    undo: Undo,
    clock: fn() -> u64,
    pub(crate) dirs: dirs::DirCache,
    pub(crate) jstats: JournalStats,
}

impl<D: BlockDevice> Rfs<D> {
    /// Format `dev` and return the mounted, empty filesystem (just `/`, mode 0755, owned by root).
    /// `inodes` defaults to one inode per 4 blocks.
    pub fn mkfs(mut dev: D, inodes: Option<u32>) -> Result<Self> {
        let mut sb = mkfs_layout(dev.block_count(), inodes).ok_or(Error::Inval)?;
        let (block_count, inode_count) = (sb.block_count, sb.inode_count);
        sb.free_blocks = sb.data_blocks() as u32;
        sb.free_inodes = inode_count - 1; // inode 0 is reserved
        // Clear all metadata and the journal (so no stale journal from a previous volume replays).
        let zero: Block = [0; BLOCK_SIZE];
        for b in 1..sb.data_start as u64 {
            dev.write_block(b, &zero)?;
        }
        dev.write_block(sb.journal_start as u64, &zero)?;
        let mut fs = Rfs::new(dev, sb);
        fs.sb_dirty = true;
        fs.block_hint = sb.data_start as u64;
        // Reserve: inode 0; every metadata block and the journal; the bitmap padding past the end.
        fs.begin_op()?;
        fs.bit_set(fs.sb.ibitmap_start, 0, true)?;
        for b in (0..sb.data_start as u64).chain(sb.journal_start as u64..block_count) {
            fs.bit_set(fs.sb.bbitmap_start, b, true)?;
        }
        for b in block_count..sb.bbitmap_blocks as u64 * BITS_PER_BLOCK {
            fs.bit_set(fs.sb.bbitmap_start, b, true)?;
        }
        for i in inode_count as u64..sb.ibitmap_blocks as u64 * BITS_PER_BLOCK {
            fs.bit_set(fs.sb.ibitmap_start, i, true)?;
        }
        fs.end_op();
        // The reservation above touches few blocks (bitmaps are small) but may exceed a tiny
        // journal; commit as we go.
        fs.commit()?;
        let root = fs.op(|s| s.alloc_inode(Kind::Dir, 0o755, 0, 0))?;
        debug_assert_eq!(root, ROOT_INO);
        fs.flush()?;
        Ok(fs)
    }

    fn new(dev: D, sb: Superblock) -> Self {
        Rfs {
            dev,
            sb,
            sb_dirty: false,
            block_hint: sb.data_start as u64,
            inode_hint: 1,
            tx: Tx::default(),
            undo: Undo::default(),
            clock: || 0,
            dirs: dirs::DirCache::default(),
            jstats: JournalStats::default(),
        }
    }

    /// Mount an existing volume: replays the journal if the last shutdown left a committed
    /// transaction, upgrades version 1 volumes. Does not free orphans; call
    /// [`reap_orphans`](Self::reap_orphans) afterwards to free inodes that were unlinked while
    /// still open at the last shutdown.
    pub fn mount(mut dev: D) -> Result<Self> {
        let mut b = [0u8; BLOCK_SIZE];
        dev.read_block(0, &mut b)?;
        let mut sb = Superblock::decode(&b)?;
        if sb.block_count > dev.block_count() {
            return Err(Error::BadFs);
        }
        let mut replayed = None;
        if sb.version >= 2 {
            replayed = journal::replay(&mut dev, &sb)?;
            if replayed.is_some() {
                // The replay may have rewritten the superblock.
                dev.read_block(0, &mut b)?;
                sb = Superblock::decode(&b)?;
            }
        }
        let mut fs = Rfs::new(dev, sb);
        if let Some((seq, blocks)) = replayed {
            fs.tx.seq = seq;
            fs.jstats.replayed_txs += 1;
            fs.jstats.replayed_blocks += blocks as u64;
        } else if sb.version >= 2 {
            fs.tx.seq = journal::last_seq(&mut fs.dev, &sb);
        }
        if sb.version == VERSION_1 {
            fs.upgrade_v1()?;
        }
        match fs.get_inode(ROOT_INO)?.kind() {
            Some(Kind::Dir) => {}
            _ => return Err(Error::BadFs),
        }
        Ok(fs)
    }

    /// Set the time source (nanoseconds since the Unix epoch, 0 if unknown).
    pub fn set_clock(&mut self, clock: fn() -> u64) {
        self.clock = clock;
    }

    pub fn superblock(&self) -> &Superblock {
        &self.sb
    }
    pub fn free_blocks(&self) -> u32 {
        self.sb.free_blocks
    }
    pub fn free_inodes(&self) -> u32 {
        self.sb.free_inodes
    }
    pub fn statfs(&self) -> StatFs {
        StatFs {
            block_size: BLOCK_SIZE as u32,
            blocks: self.sb.data_blocks(),
            free_blocks: self.sb.free_blocks as u64,
            inodes: self.sb.inode_count as u64 - 1,
            free_inodes: self.sb.free_inodes as u64,
        }
    }
    pub fn journal_stats(&self) -> JournalStats {
        self.jstats
    }
    pub fn device(&self) -> &D {
        &self.dev
    }
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.dev
    }
    /// Commit pending changes and return the device. (Dropping an `Rfs` loses the running
    /// transaction, which is the same as a crash.)
    pub fn into_device(self) -> D {
        self.dev
    }

    /// Make everything durable: commit the running transaction and flush the device (data blocks,
    /// the journal and the checkpointed metadata).
    pub fn flush(&mut self) -> Result<()> {
        self.commit()?;
        self.dev.flush()?;
        Ok(())
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    // ----- operations and rollback -----------------------------------------------------------

    /// Start a public operation: commit first if the running transaction is too full to absorb
    /// one more, and remember what is needed to roll back.
    fn begin_op(&mut self) -> Result<()> {
        if self.tx.overlay.len() + OP_RESERVE > self.max_tx() {
            self.commit()?;
        }
        self.undo = Undo { active: true, sb: Some((self.sb, self.sb_dirty)), hints: (self.block_hint, self.inode_hint), ..Undo::default() };
        Ok(())
    }

    fn end_op(&mut self) {
        self.undo = Undo::default();
    }

    /// Undo everything the failed operation did to the running transaction.
    fn rollback(&mut self) {
        let u = core::mem::take(&mut self.undo);
        for (blk, old) in u.blocks.into_iter().rev() {
            match old {
                Some(b) => {
                    self.tx.overlay.insert(blk, b);
                }
                None => {
                    self.tx.overlay.remove(&blk);
                }
            }
        }
        for f in u.freed {
            self.tx.freed.remove(&f);
        }
        if let Some((sb, dirty)) = u.sb {
            self.sb = sb;
            self.sb_dirty = dirty;
        }
        (self.block_hint, self.inode_hint) = u.hints;
        self.dirs.clear();
    }

    /// Run `f` as one atomic operation: it either happens completely (in the running transaction)
    /// or not at all. If the volume looks full only because blocks freed in the running
    /// transaction cannot be reused yet, commit and try once more.
    fn op<T>(&mut self, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<T> {
        let mut retried = false;
        loop {
            self.begin_op()?;
            match f(self) {
                Ok(v) => {
                    self.end_op();
                    return Ok(v);
                }
                Err(Error::NoSpc) if !retried && !self.tx.freed.is_empty() => {
                    self.rollback();
                    self.commit()?;
                    retried = true;
                }
                Err(e) => {
                    self.rollback();
                    return Err(e);
                }
            }
        }
    }

    // ----- metadata blocks (the transaction overlay) -----------------------------------------

    /// Record the pre-operation state of `blk` the first time the operation touches it.
    fn note_undo(&mut self, blk: u64) {
        if self.undo.active && self.undo.seen.insert(blk) {
            let old = self.tx.overlay.get(&blk).cloned();
            self.undo.blocks.push((blk, old));
        }
    }

    fn meta_read(&mut self, blk: u64, out: &mut Block) -> Result<()> {
        if let Some(b) = self.tx.overlay.get(&blk) {
            out.copy_from_slice(&**b);
            return Ok(());
        }
        self.dev.read_block(blk, out)?;
        Ok(())
    }

    fn meta_write(&mut self, blk: u64, data: &Block) {
        self.note_undo(blk);
        match self.tx.overlay.get_mut(&blk) {
            Some(b) => b.copy_from_slice(data),
            None => {
                self.tx.overlay.insert(blk, Box::new(*data));
            }
        }
    }

    /// Read-modify-write a metadata block inside the transaction.
    fn meta_update<T>(&mut self, blk: u64, f: impl FnOnce(&mut Block) -> T) -> Result<T> {
        self.note_undo(blk);
        if !self.tx.overlay.contains_key(&blk) {
            let mut b = Box::new([0u8; BLOCK_SIZE]);
            self.dev.read_block(blk, &mut b)?;
            self.tx.overlay.insert(blk, b);
        }
        Ok(f(self.tx.overlay.get_mut(&blk).unwrap()))
    }

    // ----- bitmaps ---------------------------------------------------------------------------

    /// The first `nbits` bits of the bitmap at `start`, read block by block (for fsck and the
    /// orphan scan; `bit_get` per bit would copy a 4 KiB block each time).
    pub(crate) fn read_bitmap(&mut self, start: u32, nbits: u64) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(nbits.div_ceil(8) as usize);
        let mut b = [0u8; BLOCK_SIZE];
        for i in 0..nbits.div_ceil(BITS_PER_BLOCK) {
            self.meta_read(start as u64 + i, &mut b)?;
            out.extend_from_slice(&b);
        }
        out.truncate(nbits.div_ceil(8) as usize);
        Ok(out)
    }

    fn bit_get(&mut self, start: u32, bit: u64) -> Result<bool> {
        let mut b = [0u8; BLOCK_SIZE];
        self.meta_read(start as u64 + bit / BITS_PER_BLOCK, &mut b)?;
        let i = (bit % BITS_PER_BLOCK) as usize;
        Ok(b[i / 8] & (1 << (i % 8)) != 0)
    }

    fn bit_set(&mut self, start: u32, bit: u64, val: bool) -> Result<()> {
        let blk = start as u64 + bit / BITS_PER_BLOCK;
        let i = (bit % BITS_PER_BLOCK) as usize;
        self.meta_update(blk, |b| {
            if val {
                b[i / 8] |= 1 << (i % 8);
            } else {
                b[i / 8] &= !(1 << (i % 8));
            }
        })
    }

    /// First clear bit at or after `from` (wrapping once) among the first `nbits` bits.
    fn bit_find_zero(&mut self, start: u32, nbits: u64, from: u64) -> Result<Option<u64>> {
        let from = if from >= nbits { 0 } else { from };
        match self.bit_find_range(start, from, nbits)? {
            Some(b) => Ok(Some(b)),
            None => self.bit_find_range(start, 0, from),
        }
    }

    fn bit_find_range(&mut self, start: u32, lo: u64, hi: u64) -> Result<Option<u64>> {
        let mut bit = lo;
        let mut b = [0u8; BLOCK_SIZE];
        let mut loaded = u64::MAX;
        while bit < hi {
            let bi = bit / BITS_PER_BLOCK;
            if bi != loaded {
                self.meta_read(start as u64 + bi, &mut b)?;
                loaded = bi;
            }
            let i = (bit % BITS_PER_BLOCK) as usize;
            // Skip fully-used aligned 64-bit words quickly.
            if i % 64 == 0 && bit + 64 <= hi && u64::from_le_bytes(b[i / 8..i / 8 + 8].try_into().unwrap()) == u64::MAX {
                bit += 64;
                continue;
            }
            if b[i / 8] & (1 << (i % 8)) == 0 {
                return Ok(Some(bit));
            }
            bit += 1;
        }
        Ok(None)
    }

    /// Allocate a block (contents unspecified). Blocks freed in the running transaction are
    /// skipped until it commits.
    fn alloc_block(&mut self) -> Result<u32> {
        if self.sb.free_blocks == 0 {
            return Err(Error::NoSpc);
        }
        let nbits = self.sb.block_count;
        let mut from = self.block_hint;
        let mut tries = 0;
        let b = loop {
            let b = self.bit_find_zero(self.sb.bbitmap_start, nbits, from)?.ok_or(Error::NoSpc)?;
            if b < self.sb.data_start as u64 || b >= self.sb.journal_start as u64 {
                return Err(Error::Corrupt);
            }
            if !self.tx.freed.contains(&(b as u32)) {
                break b;
            }
            // Free on disk but not reusable yet: look further on.
            tries += 1;
            if tries > self.tx.freed.len() + 1 {
                return Err(Error::NoSpc);
            }
            from = b + 1;
        };
        self.bit_set(self.sb.bbitmap_start, b, true)?;
        self.sb.free_blocks -= 1;
        self.sb_dirty = true;
        self.block_hint = b + 1;
        Ok(b as u32)
    }

    /// Allocate a block that holds metadata: it starts out zeroed inside the transaction.
    fn alloc_meta_block(&mut self) -> Result<u32> {
        let b = self.alloc_block()?;
        self.meta_write(b as u64, &[0u8; BLOCK_SIZE]);
        Ok(b)
    }

    fn free_block(&mut self, b: u32) -> Result<()> {
        if (b as u64) < self.sb.data_start as u64 || b >= self.sb.journal_start {
            return Err(Error::Corrupt);
        }
        if !self.bit_get(self.sb.bbitmap_start, b as u64)? {
            return Err(Error::Corrupt); // double free
        }
        self.bit_set(self.sb.bbitmap_start, b as u64, false)?;
        // Its journaled image (if it was metadata) is garbage now; do not write it home.
        self.note_undo(b as u64);
        self.tx.overlay.remove(&(b as u64));
        if self.tx.freed.insert(b) && self.undo.active {
            self.undo.freed.push(b);
        }
        self.sb.free_blocks += 1;
        self.sb_dirty = true;
        if (b as u64) < self.block_hint {
            self.block_hint = b as u64;
        }
        Ok(())
    }

    fn alloc_inode(&mut self, kind: Kind, perm: u16, uid: u32, gid: u32) -> Result<Ino> {
        if self.sb.free_inodes == 0 {
            return Err(Error::NoSpc);
        }
        let (n, hint) = (self.sb.inode_count as u64, self.inode_hint as u64);
        let ino = self.bit_find_zero(self.sb.ibitmap_start, n, hint)?.ok_or(Error::NoSpc)?;
        self.bit_set(self.sb.ibitmap_start, ino, true)?;
        self.sb.free_inodes -= 1;
        self.sb_dirty = true;
        self.inode_hint = ino as u32 + 1;
        let now = self.now();
        let di = DiskInode {
            mode: kind.bits() | (perm & PERM_MASK),
            nlink: 1,
            uid,
            gid,
            mtime: now,
            atime: now,
            ctime: now,
            ..Default::default()
        };
        self.put_inode(ino as Ino, &di)?;
        Ok(ino as Ino)
    }

    fn release_inode(&mut self, ino: Ino) -> Result<()> {
        self.put_inode(ino, &DiskInode::default())?;
        self.bit_set(self.sb.ibitmap_start, ino as u64, false)?;
        self.sb.free_inodes += 1;
        self.sb_dirty = true;
        if ino < self.inode_hint {
            self.inode_hint = ino;
        }
        self.dirs.forget(ino);
        Ok(())
    }

    // ----- inodes ----------------------------------------------------------------------------

    fn inode_loc(&self, ino: Ino) -> Result<(u64, usize)> {
        if ino == 0 || ino >= self.sb.inode_count {
            return Err(Error::NoEnt);
        }
        Ok((self.sb.itable_start as u64 + (ino / INODES_PER_BLOCK) as u64, (ino % INODES_PER_BLOCK) as usize * INODE_SIZE))
    }

    pub(crate) fn get_inode(&mut self, ino: Ino) -> Result<DiskInode> {
        let (blk, off) = self.inode_loc(ino)?;
        let mut b = [0u8; BLOCK_SIZE];
        self.meta_read(blk, &mut b)?;
        let di = DiskInode::decode(&b[off..off + INODE_SIZE]);
        if di.kind().is_none() {
            return Err(Error::NoEnt); // free inode
        }
        Ok(di)
    }

    pub(crate) fn put_inode(&mut self, ino: Ino, di: &DiskInode) -> Result<()> {
        let (blk, off) = self.inode_loc(ino)?;
        self.meta_update(blk, |b| di.encode(&mut b[off..off + INODE_SIZE]))
    }

    pub fn stat(&mut self, ino: Ino) -> Result<Stat> {
        let di = self.get_inode(ino)?;
        Ok(Stat {
            ino,
            kind: di.kind().ok_or(Error::Corrupt)?,
            perm: di.mode & PERM_MASK,
            nlink: di.nlink,
            uid: di.uid,
            gid: di.gid,
            size: di.size,
            atime: di.atime,
            mtime: di.mtime,
            ctime: di.ctime,
        })
    }

    pub fn set_attr(&mut self, ino: Ino, perm: Option<u16>, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
        self.op(|s| {
            let mut di = s.get_inode(ino)?;
            if let Some(p) = perm {
                di.mode = (di.mode & S_TYPE) | (p & PERM_MASK);
            }
            if let Some(u) = uid {
                di.uid = u;
            }
            if let Some(g) = gid {
                di.gid = g;
            }
            di.ctime = s.now();
            s.put_inode(ino, &di)
        })
    }

    /// Set access and/or modification time (nanoseconds); `ctime` becomes now.
    pub fn set_times(&mut self, ino: Ino, atime: Option<u64>, mtime: Option<u64>) -> Result<()> {
        self.op(|s| {
            let mut di = s.get_inode(ino)?;
            if let Some(a) = atime {
                di.atime = a;
            }
            if let Some(m) = mtime {
                di.mtime = m;
            }
            di.ctime = s.now();
            s.put_inode(ino, &di)
        })
    }

    // ----- block mapping ---------------------------------------------------------------------

    /// Entry `slot` of pointer table `table`, allocating it if `mode` says so. `leaf` marks the
    /// last level (data blocks, or metadata blocks for `Map::Meta`); inner tables are always
    /// zeroed metadata. Returns the block and whether it was freshly allocated.
    fn table_entry(&mut self, table: u32, slot: usize, mode: Map, leaf: bool) -> Result<Option<(u32, bool)>> {
        let mut b = [0u8; BLOCK_SIZE];
        self.meta_read(table as u64, &mut b)?;
        let e = get_u32(&b, slot * 4);
        if e != 0 {
            return Ok(Some((e, false)));
        }
        if mode == Map::Lookup {
            return Ok(None);
        }
        let e = if leaf && mode == Map::Data { self.alloc_block()? } else { self.alloc_meta_block()? };
        self.meta_update(table as u64, |t| put_u32(t, slot * 4, e))?;
        Ok(Some((e, true)))
    }

    fn ensure_root(&mut self, ptr: &mut u32, mode: Map, leaf: bool) -> Result<Option<(u32, bool)>> {
        if *ptr != 0 {
            return Ok(Some((*ptr, false)));
        }
        if mode == Map::Lookup {
            return Ok(None);
        }
        let b = if leaf && mode == Map::Data { self.alloc_block()? } else { self.alloc_meta_block()? };
        *ptr = b;
        Ok(Some((b, true)))
    }

    /// Disk block backing file block `idx`, allocating it (and any indirect blocks) according to
    /// `mode`. The bool says whether the block was newly allocated. The caller must write `di`
    /// back if it may have changed.
    fn bmap(&mut self, di: &mut DiskInode, idx: u64, mode: Map) -> Result<Option<(u32, bool)>> {
        match block_path(idx)? {
            Path::Direct(i) => {
                let mut p = di.direct[i];
                let r = self.ensure_root(&mut p, mode, true)?;
                di.direct[i] = p;
                Ok(r)
            }
            Path::Tree(root, slots, depth) => {
                let mut rp = match root {
                    0 => di.indirect,
                    1 => di.dindirect,
                    _ => di.tindirect,
                };
                let r = self.ensure_root(&mut rp, mode, false)?;
                match root {
                    0 => di.indirect = rp,
                    1 => di.dindirect = rp,
                    _ => di.tindirect = rp,
                }
                let Some((mut cur, _)) = r else { return Ok(None) };
                for level in 0..depth {
                    let leaf = level + 1 == depth;
                    match self.table_entry(cur, slots[level], mode, leaf)? {
                        None => return Ok(None),
                        Some((b, fresh)) if leaf => return Ok(Some((b, fresh))),
                        Some((b, _)) => cur = b,
                    }
                }
                unreachable!("tree depth")
            }
        }
    }

    /// Free allocated data blocks with file index >= `first` below the pointer `ptr`, highest
    /// first, until `budget` blocks have been freed. `ptr` is a table `depth` levels above the
    /// data blocks (0 = `ptr` is itself a data block) covering file blocks from `base`. Tables
    /// left empty are freed too. `low` tracks the lowest file index freed: everything allocated
    /// above it is gone.
    fn free_tail(&mut self, ptr: &mut u32, depth: u8, base: u64, first: u64, budget: &mut usize, low: &mut u64) -> Result<()> {
        if *ptr == 0 || *budget == 0 {
            return Ok(());
        }
        let span = P.pow(depth as u32);
        if base + span <= first {
            return Ok(());
        }
        if depth == 0 {
            self.free_block(*ptr)?;
            *ptr = 0;
            *budget -= 1;
            *low = (*low).min(base);
            return Ok(());
        }
        let mut t = [0u8; BLOCK_SIZE];
        self.meta_read(*ptr as u64, &mut t)?;
        let child_span = span / P;
        let mut changed = false;
        for slot in (0..PTRS_PER_BLOCK).rev() {
            if *budget == 0 {
                break;
            }
            let child_base = base + slot as u64 * child_span;
            if child_base + child_span <= first {
                break; // this and all lower slots lie below `first`
            }
            let mut e = get_u32(&t, slot * 4);
            if e == 0 {
                continue;
            }
            self.free_tail(&mut e, depth - 1, child_base, first, budget, low)?;
            if e == 0 {
                put_u32(&mut t, slot * 4, 0);
                changed = true;
            }
        }
        if t.iter().all(|&x| x == 0) {
            self.free_block(*ptr)?;
            *ptr = 0;
        } else if changed {
            self.meta_write(*ptr as u64, &t);
        }
        Ok(())
    }

    /// Free up to `budget` allocated blocks with file index >= `first`, highest first. Returns
    /// the lowest file index freed (`u64::MAX` if none) and the unused budget.
    fn free_blocks_from(&mut self, di: &mut DiskInode, first: u64, mut budget: usize) -> Result<(u64, usize)> {
        let mut low = u64::MAX;
        let (mut a, mut b, mut c) = (di.indirect, di.dindirect, di.tindirect);
        self.free_tail(&mut c, 3, NDIRECT as u64 + P + P * P, first, &mut budget, &mut low)?;
        self.free_tail(&mut b, 2, NDIRECT as u64 + P, first, &mut budget, &mut low)?;
        self.free_tail(&mut a, 1, NDIRECT as u64, first, &mut budget, &mut low)?;
        (di.indirect, di.dindirect, di.tindirect) = (a, b, c);
        for i in (0..NDIRECT).rev() {
            let mut p = di.direct[i];
            self.free_tail(&mut p, 0, i as u64, first, &mut budget, &mut low)?;
            di.direct[i] = p;
        }
        Ok((low, budget))
    }

    /// Shrink `ino` to `size` one bounded step at a time; every step is a consistent state of the
    /// file system, so a crash part-way leaves a shorter file. Returns when `size` is reached.
    fn shrink(&mut self, ino: Ino, size: u64) -> Result<()> {
        loop {
            let done = self.op(|s| {
                let mut di = s.get_inode(ino)?;
                if di.size <= size {
                    return Ok(true);
                }
                let keep = size.div_ceil(BLOCK_SIZE as u64);
                let (low, left) = s.free_blocks_from(&mut di, keep, FREE_BUDGET)?;
                let final_step = left > 0;
                if final_step {
                    // Zero the tail of the last kept block so growing again reads zeros.
                    let inb = (size % BLOCK_SIZE as u64) as usize;
                    if inb != 0 {
                        if let Some((blk, _)) = s.bmap(&mut di, size / BLOCK_SIZE as u64, Map::Lookup)? {
                            let mut b = [0u8; BLOCK_SIZE];
                            s.dev.read_block(blk as u64, &mut b)?;
                            b[inb..].fill(0);
                            s.dev.write_block(blk as u64, &b)?;
                        }
                    }
                    di.size = size;
                    let now = s.now();
                    di.mtime = now;
                    di.ctime = now;
                } else {
                    // Everything allocated at or above `low` is gone.
                    di.size = di.size.min((low * BLOCK_SIZE as u64).max(size));
                }
                s.put_inode(ino, &di)?;
                Ok(final_step)
            })?;
            if done {
                return Ok(());
            }
        }
    }

    // ----- file data -------------------------------------------------------------------------

    fn read_inner(&mut self, di: &mut DiskInode, off: u64, buf: &mut [u8]) -> Result<usize> {
        if off >= di.size {
            return Ok(0);
        }
        let n = buf.len().min((di.size - off) as usize);
        let mut done = 0;
        while done < n {
            let pos = off + done as u64;
            let (idx, inb) = (pos / BLOCK_SIZE as u64, (pos % BLOCK_SIZE as u64) as usize);
            let len = (BLOCK_SIZE - inb).min(n - done);
            match self.bmap(di, idx, Map::Lookup)? {
                Some((blk, _)) => {
                    let mut b = [0u8; BLOCK_SIZE];
                    self.dev.read_block(blk as u64, &mut b)?;
                    buf[done..done + len].copy_from_slice(&b[inb..inb + len]);
                }
                None => buf[done..done + len].fill(0), // hole
            }
            done += len;
        }
        Ok(n)
    }

    pub fn read(&mut self, ino: Ino, off: u64, buf: &mut [u8]) -> Result<usize> {
        let mut di = self.get_inode(ino)?;
        if di.kind() == Some(Kind::Dir) {
            return Err(Error::IsDir);
        }
        let n = self.read_inner(&mut di, off, buf)?;
        // relatime: only touch atime if it is older than the last change or a day old.
        let now = self.now();
        if now != 0 && n > 0 && (di.atime <= di.mtime || di.atime <= di.ctime || now.saturating_sub(di.atime) > 86_400_000_000_000) {
            // Best effort; a failure to record the access time is not a read failure.
            let _ = self.op(|s| {
                let mut di = s.get_inode(ino)?;
                di.atime = now;
                s.put_inode(ino, &di)
            });
        }
        Ok(n)
    }

    /// Disk block (device block number) holding file block `idx`, or `None` for a hole or past
    /// the end. Used by the kernel's unified page cache.
    pub fn map_block(&mut self, ino: Ino, idx: u64) -> Result<Option<u64>> {
        let mut di = self.get_inode(ino)?;
        if di.kind() != Some(Kind::File) {
            return Err(Error::Inval);
        }
        if idx >= di.size.div_ceil(BLOCK_SIZE as u64) {
            return Ok(None);
        }
        Ok(self.bmap(&mut di, idx, Map::Lookup)?.map(|(b, _)| b as u64))
    }

    /// Like [`map_block`](Self::map_block) but allocates the block if the file has a hole there
    /// (the file size does not change).
    pub fn map_block_alloc(&mut self, ino: Ino, idx: u64) -> Result<Option<u64>> {
        self.op(|s| {
            let mut di = s.get_inode(ino)?;
            if di.kind() != Some(Kind::File) {
                return Err(Error::Inval);
            }
            if idx >= di.size.div_ceil(BLOCK_SIZE as u64) {
                return Ok(None);
            }
            match s.bmap(&mut di, idx, Map::Data)? {
                Some((b, fresh)) => {
                    if fresh {
                        s.dev.write_block(b as u64, &[0u8; BLOCK_SIZE])?;
                    }
                    s.put_inode(ino, &di)?;
                    Ok(Some(b as u64))
                }
                None => Ok(None),
            }
        })
    }

    /// Zero the bytes of the last block that lie beyond the end of the file. They can hold junk
    /// from an append whose size update never committed; growing the file must not expose them.
    fn zero_eof_tail(&mut self, di: &mut DiskInode) -> Result<()> {
        let inb = (di.size % BLOCK_SIZE as u64) as usize;
        if inb == 0 {
            return Ok(());
        }
        if let Some((blk, _)) = self.bmap(di, di.size / BLOCK_SIZE as u64, Map::Lookup)? {
            let mut b = [0u8; BLOCK_SIZE];
            self.dev.read_block(blk as u64, &mut b)?;
            if b[inb..].iter().any(|&x| x != 0) {
                b[inb..].fill(0);
                self.dev.write_block(blk as u64, &b)?;
            }
        }
        Ok(())
    }

    /// Write one bounded piece of a file. Returns the bytes written; fewer than asked means the
    /// volume filled up (an error only if nothing at all fit).
    fn write_chunk(&mut self, ino: Ino, off: u64, data: &[u8]) -> Result<usize> {
        let mut di = self.get_inode(ino)?;
        if off > di.size {
            self.zero_eof_tail(&mut di)?;
        }
        let mut done = 0;
        let mut stop = None;
        while done < data.len() {
            let pos = off + done as u64;
            let (idx, inb) = (pos / BLOCK_SIZE as u64, (pos % BLOCK_SIZE as u64) as usize);
            let len = (BLOCK_SIZE - inb).min(data.len() - done);
            let (blk, fresh) = match self.bmap(&mut di, idx, Map::Data) {
                Ok(Some(x)) => x,
                Ok(None) => unreachable!("bmap(alloc) returned no block"),
                Err(Error::NoSpc) if done > 0 => {
                    stop = Some(Error::NoSpc);
                    break;
                }
                Err(e) => return Err(e),
            };
            let mut b = [0u8; BLOCK_SIZE];
            if len < BLOCK_SIZE && !fresh {
                self.dev.read_block(blk as u64, &mut b)?;
            }
            b[inb..inb + len].copy_from_slice(&data[done..done + len]);
            self.dev.write_block(blk as u64, &b)?;
            done += len;
        }
        let _ = stop;
        if done > 0 {
            di.size = di.size.max(off + done as u64);
            let now = self.now();
            di.mtime = now;
            di.ctime = now;
        }
        // Persist block pointers even after a partial failure.
        self.put_inode(ino, &di)?;
        Ok(done)
    }

    /// Write at `off`, extending the file (sparse if `off` is past the end). A short count means
    /// the volume filled up part-way; a full volume with nothing written is `NoSpc`.
    pub fn write(&mut self, ino: Ino, off: u64, data: &[u8]) -> Result<usize> {
        {
            let di = self.get_inode(ino)?;
            match di.kind() {
                Some(Kind::Dir) => return Err(Error::IsDir),
                Some(Kind::Symlink) => return Err(Error::Inval),
                _ => {}
            }
        }
        off.checked_add(data.len() as u64).filter(|&e| e <= MAX_FILE_SIZE).ok_or(Error::TooBig)?;
        let mut done = 0;
        while done < data.len() {
            let pos = off + done as u64;
            let inb = (pos % BLOCK_SIZE as u64) as usize;
            let n = (data.len() - done).min(CHUNK_BLOCKS as usize * BLOCK_SIZE - inb);
            match self.op(|s| s.write_chunk(ino, pos, &data[done..done + n])) {
                Ok(w) => {
                    done += w;
                    if w < n {
                        break;
                    }
                }
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    pub fn truncate(&mut self, ino: Ino, size: u64) -> Result<()> {
        let di = self.get_inode(ino)?;
        match di.kind() {
            Some(Kind::Dir) => return Err(Error::IsDir),
            Some(Kind::Symlink) => return Err(Error::Inval),
            _ => {}
        }
        if size > MAX_FILE_SIZE {
            return Err(Error::TooBig);
        }
        if size < di.size {
            return self.shrink(ino, size);
        }
        self.op(|s| {
            let mut di = s.get_inode(ino)?;
            if size != di.size {
                s.zero_eof_tail(&mut di)?;
                di.size = size;
                let now = s.now();
                di.mtime = now;
                di.ctime = now;
                s.put_inode(ino, &di)?;
            }
            Ok(())
        })
    }

    // ----- symlinks --------------------------------------------------------------------------

    /// Create the symbolic link `name` -> `target` in `dir`.
    pub fn symlink(&mut self, dir: Ino, name: &str, target: &str, uid: u32, gid: u32) -> Result<Ino> {
        if target.is_empty() || target.len() > SYMLINK_MAX || target.contains('\0') {
            return Err(Error::Inval);
        }
        let ino = self.create(dir, name, Kind::Symlink, 0o777, uid, gid)?;
        match self.write_symlink_target(ino, target) {
            Ok(()) => Ok(ino),
            Err(e) => {
                // Do not leave an empty link behind.
                if let Ok((i, left)) = self.unlink(dir, name, false) {
                    if left == 0 {
                        let _ = self.reap(i);
                    }
                }
                Err(e)
            }
        }
    }

    fn write_symlink_target(&mut self, ino: Ino, target: &str) -> Result<()> {
        self.op(|s| {
            let mut di = s.get_inode(ino)?;
            let (blk, _) = s.bmap(&mut di, 0, Map::Data)?.ok_or(Error::Corrupt)?;
            let mut b = [0u8; BLOCK_SIZE];
            b[..target.len()].copy_from_slice(target.as_bytes());
            s.dev.write_block(blk as u64, &b)?;
            di.size = target.len() as u64;
            s.put_inode(ino, &di)
        })
    }

    pub fn readlink(&mut self, ino: Ino) -> Result<String> {
        let mut di = self.get_inode(ino)?;
        if di.kind() != Some(Kind::Symlink) {
            return Err(Error::Inval);
        }
        if di.size == 0 || di.size > SYMLINK_MAX as u64 {
            return Err(Error::Corrupt);
        }
        let mut buf = vec![0u8; di.size as usize];
        self.read_inner(&mut di, 0, &mut buf)?;
        String::from_utf8(buf).map_err(|_| Error::Corrupt)
    }

    // ----- names -----------------------------------------------------------------------------

    pub fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino> {
        if name.len() > NAME_MAX {
            return Err(Error::NoEnt);
        }
        self.dir_lookup(dir, name)?.map(|(ino, _)| ino).ok_or(Error::NoEnt)
    }

    /// The `index`-th live entry of `dir` (in storage order), or `None` past the end.
    pub fn readdir(&mut self, dir: Ino, index: usize) -> Result<Option<DirEntry>> {
        self.dir_nth(dir, index)
    }

    pub fn is_empty_dir(&mut self, dir: Ino) -> Result<bool> {
        self.dir_is_empty(dir)
    }

    /// Create a new file, directory or (empty, internal use) node called `name` in `dir`.
    pub fn create(&mut self, dir: Ino, name: &str, kind: Kind, perm: u16, uid: u32, gid: u32) -> Result<Ino> {
        check_name(name)?;
        self.op(|s| {
            if s.dir_lookup(dir, name)?.is_some() {
                return Err(Error::Exist);
            }
            let ino = s.alloc_inode(kind, perm, uid, gid)?;
            s.dir_add(dir, name, ino, kind)?;
            Ok(ino)
        })
    }

    /// Add a hard link `name` in `dir` to the existing non-directory `ino`.
    pub fn link(&mut self, dir: Ino, name: &str, ino: Ino) -> Result<()> {
        check_name(name)?;
        self.op(|s| {
            if s.dir_lookup(dir, name)?.is_some() {
                return Err(Error::Exist);
            }
            let mut di = s.get_inode(ino)?;
            let kind = di.kind().ok_or(Error::Corrupt)?;
            if kind == Kind::Dir {
                return Err(Error::Perm);
            }
            if di.nlink == u16::MAX {
                return Err(Error::Inval);
            }
            s.dir_add(dir, name, ino, kind)?;
            di.nlink += 1;
            di.ctime = s.now();
            s.put_inode(ino, &di)
        })
    }

    /// Remove the entry `name` from `dir`. Returns the inode and its remaining link count; when
    /// that is zero the inode is still allocated and the caller must call [`reap`](Self::reap)
    /// (possibly later, once nobody holds the file open). With `must_be_empty`, directories are
    /// only removed if empty.
    pub fn unlink(&mut self, dir: Ino, name: &str, must_be_empty: bool) -> Result<(Ino, u16)> {
        self.op(|s| s.unlink_inner(dir, name, must_be_empty))
    }

    fn unlink_inner(&mut self, dir: Ino, name: &str, must_be_empty: bool) -> Result<(Ino, u16)> {
        let (ino, _) = self.dir_lookup(dir, name)?.ok_or(Error::NoEnt)?;
        let mut di = self.get_inode(ino)?;
        if must_be_empty && di.kind() == Some(Kind::Dir) && !self.dir_is_empty(ino)? {
            return Err(Error::NotEmpty);
        }
        self.dir_remove(dir, name)?;
        di.nlink = di.nlink.saturating_sub(1);
        di.ctime = self.now();
        self.put_inode(ino, &di)?;
        Ok((ino, di.nlink))
    }

    /// Atomically move the entry `from_name` of `from_dir` to `to_name` in `to_dir`, replacing an
    /// existing destination (a file, symlink or empty directory of a compatible kind). Returns
    /// the replaced inode and its remaining link count if there was one; the caller reaps it like
    /// after [`unlink`](Self::unlink). The caller must make sure a directory is not moved into
    /// its own subtree.
    pub fn rename(&mut self, from_dir: Ino, from_name: &str, to_dir: Ino, to_name: &str) -> Result<Option<(Ino, u16)>> {
        check_name(to_name)?;
        self.op(|s| {
            let (src, _) = s.dir_lookup(from_dir, from_name)?.ok_or(Error::NoEnt)?;
            let sdi = s.get_inode(src)?;
            let skind = sdi.kind().ok_or(Error::Corrupt)?;
            let mut replaced = None;
            if let Some((dst, _)) = s.dir_lookup(to_dir, to_name)? {
                if dst == src {
                    return Ok(None); // two names of one file: nothing to do
                }
                let dkind = s.get_inode(dst)?.kind().ok_or(Error::Corrupt)?;
                match (skind == Kind::Dir, dkind == Kind::Dir) {
                    (false, true) => return Err(Error::IsDir),
                    (true, false) => return Err(Error::NotDir),
                    _ => {}
                }
                replaced = Some(s.unlink_inner(to_dir, to_name, true)?);
            }
            s.dir_add(to_dir, to_name, src, skind)?;
            s.dir_remove(from_dir, from_name)?;
            let mut sdi = s.get_inode(src)?;
            sdi.ctime = s.now();
            s.put_inode(src, &sdi)?;
            Ok(replaced)
        })
    }

    /// Free an inode whose link count is zero, with all its blocks.
    pub fn reap(&mut self, ino: Ino) -> Result<()> {
        let di = self.get_inode(ino)?;
        if di.nlink != 0 || ino == ROOT_INO {
            return Err(Error::Inval);
        }
        // Free the blocks in bounded steps (the link count stays zero, so a crash part-way
        // leaves a smaller orphan that the next mount reaps).
        self.shrink(ino, 0)?;
        self.op(|s| {
            let di = s.get_inode(ino)?;
            if di.nlink != 0 {
                return Err(Error::Inval);
            }
            s.release_inode(ino)
        })
    }

    /// Free every allocated inode that no directory references (left behind by a crash or by
    /// a shutdown with unlinked-but-open files). Returns how many were freed.
    pub fn reap_orphans(&mut self) -> Result<usize> {
        let mut orphans = Vec::new();
        let ibits = self.read_bitmap(self.sb.ibitmap_start, self.sb.inode_count as u64)?;
        for ino in 2..self.sb.inode_count {
            if ibits[ino as usize / 8] & (1 << (ino % 8)) != 0 {
                if let Ok(di) = self.get_inode(ino) {
                    if di.nlink == 0 {
                        orphans.push(ino);
                    }
                }
            }
        }
        for &ino in &orphans {
            self.reap(ino)?;
        }
        Ok(orphans.len())
    }

    // ----- version 1 upgrade -----------------------------------------------------------------

    /// Turn a version 1 volume into version 2: carve the journal out of the (free) tail of the
    /// device. Version 1 inodes already decode as version 2 inodes (the new fields were zero).
    fn upgrade_v1(&mut self) -> Result<()> {
        let old = self.sb;
        let jb = journal_size(old.block_count);
        let mut v2 = Superblock { version: VERSION, ..old };
        v2 = v2.geometry().ok_or(Error::CannotUpgrade)?;
        debug_assert_eq!(v2.journal_blocks, jb);
        if v2.itable_start != old.itable_start || v2.data_start != old.data_start {
            return Err(Error::CannotUpgrade);
        }
        // The tail must be unused. A set bit is tolerated only if nothing owns the block (an
        // earlier upgrade attempt that stopped half-way).
        let tail = v2.journal_start as u64..old.block_count;
        let mut any_set = false;
        for b in tail.clone() {
            any_set |= self.bit_get(old.bbitmap_start, b)?;
        }
        if any_set {
            let (_, owners) = self.fsck_with_owners()?;
            if tail.clone().any(|b| owners[b as usize] != 0) {
                return Err(Error::CannotUpgrade);
            }
        }
        // 1. Mark the tail used and fix the counters (directly, there is no journal yet).
        let mut free = old.free_blocks;
        for b in tail.clone() {
            if !self.bit_get(old.bbitmap_start, b)? {
                self.bit_set(old.bbitmap_start, b, true)?;
                free -= 1;
            }
        }
        // Recompute the free count from the bitmap so the exact accounting of v2 starts right.
        self.sb = Superblock { free_blocks: free, ..v2 };
        let bbits = self.read_bitmap(old.bbitmap_start, old.block_count)?;
        let used: u64 = bbits.iter().map(|x| x.count_ones() as u64).sum();
        self.sb.free_blocks = (old.block_count - used) as u32;
        let ibits = self.read_bitmap(old.ibitmap_start, old.inode_count as u64)?;
        self.sb.free_inodes = (1..old.inode_count).filter(|&i| ibits[i as usize / 8] & (1 << (i % 8)) == 0).count() as u32;
        self.sb.version = VERSION_1; // keep the old version on disk until the journal exists
        self.write_overlay_direct()?;
        self.dev.write_block(v2.journal_start as u64, &[0u8; BLOCK_SIZE])?;
        self.dev.flush()?;
        // 2. The superblock last: this is the commit point of the upgrade.
        self.sb.version = VERSION;
        let mut b = [0u8; BLOCK_SIZE];
        self.sb.encode(&mut b);
        self.dev.write_block(0, &b)?;
        self.dev.flush()?;
        self.tx.seq = 0;
        self.jstats.upgraded = true;
        Ok(())
    }

    /// Write the running transaction's blocks straight to their home locations (used by the
    /// upgrade, before a journal exists).
    fn write_overlay_direct(&mut self) -> Result<()> {
        for (blk, img) in core::mem::take(&mut self.tx.overlay) {
            self.dev.write_block(blk, &img)?;
        }
        self.tx.freed.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_crash;
