//! Block-device abstraction and a write-back LRU block cache.
//!
//! Pure logic (no kernel dependencies) so it is host-testable with `cargo test -p blockcache`.
//! The cache itself implements [`BlockDevice`], so a filesystem is generic over "device or cache"
//! and the kernel simply stacks `BlockCache<..>` underneath it.
//!
//! The memory behind a cached block comes from a [`PageStore`]. The default ([`HeapStore`]) uses
//! boxed arrays; the kernel plugs in physical page frames, which lets the page cache map the very
//! same memory into a process (`share_page`) so file data is cached once ("unified" cache).
#![no_std]
extern crate alloc;

use alloc::{boxed::Box, collections::{BTreeMap, BTreeSet}, vec::Vec};

/// All I/O is done in whole blocks of this size.
pub const BLOCK_SIZE: usize = 4096;

pub type Block = [u8; BLOCK_SIZE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoError {
    /// Block number beyond the end of the device.
    OutOfRange,
    /// The device reported a failure.
    Device,
}

pub trait BlockDevice {
    fn block_count(&self) -> u64;
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError>;
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError>;
    /// Make everything written so far durable (a barrier: writes issued before it reach stable
    /// storage before writes issued after it).
    fn flush(&mut self) -> Result<(), IoError>;
    /// Write without keeping the block in a cache (used for the journal, which is write-once).
    /// Devices without a cache just write.
    fn write_block_nocache(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        self.write_block(n, buf)
    }
    /// The block no longer holds live data: caches may drop it without writing it back.
    fn discard(&mut self, _n: u64) {}
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub hits: u64,
    pub misses: u64,
    pub writebacks: u64,
    pub evictions: u64,
    pub discards: u64,
}

/// Where the memory of cached blocks comes from.
pub trait PageStore {
    type Page;
    /// A page with unspecified contents, or `None` if memory is short (the cache then evicts).
    fn alloc(&mut self) -> Option<Self::Page>;
    fn free(&mut self, page: Self::Page);
    fn bytes<'a>(&self, page: &'a Self::Page) -> &'a Block;
    fn bytes_mut<'a>(&self, page: &'a mut Self::Page) -> &'a mut Block;
    /// Somebody outside the cache still uses the page (it is mapped into a process): the entry
    /// must not be evicted.
    fn is_pinned(&self, _page: &Self::Page) -> bool {
        false
    }
    /// Give out another reference to the page's memory and return its address (kernel: physical
    /// frame number address with the frame refcount raised). `None` if the store cannot share.
    fn share(&self, _page: &Self::Page) -> Option<u64> {
        None
    }
}

/// Pages from the global allocator.
#[derive(Default, Clone, Copy)]
pub struct HeapStore;

impl PageStore for HeapStore {
    type Page = Box<Block>;
    fn alloc(&mut self) -> Option<Box<Block>> {
        Some(Box::new([0u8; BLOCK_SIZE]))
    }
    fn free(&mut self, _page: Box<Block>) {}
    fn bytes<'a>(&self, page: &'a Box<Block>) -> &'a Block {
        page
    }
    fn bytes_mut<'a>(&self, page: &'a mut Box<Block>) -> &'a mut Block {
        page
    }
}

struct Entry<P> {
    page: P,
    /// Position in the LRU order (key into `BlockCache::lru`).
    tick: u64,
}

/// A window of `len` blocks starting at block `start` of an underlying device (a partition).
pub struct Partition<D: BlockDevice> {
    dev: D,
    start: u64,
    len: u64,
}

impl<D: BlockDevice> Partition<D> {
    /// `None` if the window does not fit on the device.
    pub fn new(dev: D, start: u64, len: u64) -> Option<Self> {
        (start.checked_add(len)? <= dev.block_count()).then_some(Partition { dev, start, len })
    }

    /// The whole device.
    pub fn whole(dev: D) -> Self {
        let len = dev.block_count();
        Partition { dev, start: 0, len }
    }
}

impl<D: BlockDevice> BlockDevice for Partition<D> {
    fn block_count(&self) -> u64 {
        self.len
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.len {
            return Err(IoError::OutOfRange);
        }
        self.dev.read_block(self.start + n, buf)
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.len {
            return Err(IoError::OutOfRange);
        }
        self.dev.write_block(self.start + n, buf)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.dev.flush()
    }
    fn write_block_nocache(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.len {
            return Err(IoError::OutOfRange);
        }
        self.dev.write_block_nocache(self.start + n, buf)
    }
    fn discard(&mut self, n: u64) {
        if n < self.len {
            self.dev.discard(self.start + n);
        }
    }
}

/// Write-back cache holding at most `capacity` blocks; the least recently used block is evicted
/// (written back first if dirty). Dirty blocks reach the device on eviction or [`flush`](BlockDevice::flush).
/// Blocks whose page is pinned (mapped elsewhere) are never evicted.
pub struct BlockCache<D: BlockDevice, S: PageStore = HeapStore> {
    dev: D,
    store: S,
    capacity: usize,
    entries: BTreeMap<u64, Entry<S::Page>>,
    dirty: BTreeSet<u64>,
    /// tick -> block number, ordered oldest first.
    lru: BTreeMap<u64, u64>,
    clock: u64,
    stats: Stats,
    /// Something was written to the device since its last flush.
    unflushed: bool,
}

impl<D: BlockDevice> BlockCache<D, HeapStore> {
    pub fn new(dev: D, capacity: usize) -> Self {
        Self::with_store(dev, capacity, HeapStore)
    }
}

impl<D: BlockDevice, S: PageStore> BlockCache<D, S> {
    pub fn with_store(dev: D, capacity: usize, store: S) -> Self {
        assert!(capacity >= 2);
        BlockCache {
            dev,
            store,
            capacity,
            entries: BTreeMap::new(),
            dirty: BTreeSet::new(),
            lru: BTreeMap::new(),
            clock: 0,
            stats: Stats::default(),
            unflushed: false,
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn cached_blocks(&self) -> usize {
        self.entries.len()
    }

    pub fn dirty_blocks(&self) -> usize {
        self.dirty.len()
    }

    pub fn device(&self) -> &D {
        &self.dev
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.dev
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn into_device(self) -> D {
        self.dev
    }

    /// Change the size limit. A smaller limit takes effect as blocks are evicted (call
    /// [`shrink_to`](Self::shrink_to) to apply it now).
    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(2);
    }

    /// Evict (writing back dirty blocks) until at most `target` blocks remain or only pinned
    /// ones are left. Returns how many were evicted.
    pub fn shrink_to(&mut self, target: usize) -> Result<usize, IoError> {
        let mut n = 0;
        while self.entries.len() > target {
            if !self.evict_one(false)? {
                break;
            }
            n += 1;
        }
        Ok(n)
    }

    /// Drop up to `count` clean, unpinned blocks (no I/O); returns how many were dropped. This is
    /// what the kernel calls under memory pressure.
    pub fn shrink_clean(&mut self, count: usize) -> usize {
        let mut n = 0;
        while n < count {
            match self.evict_one(true) {
                Ok(true) => n += 1,
                _ => break,
            }
        }
        n
    }

    fn touch(&mut self, n: u64) {
        self.clock += 1;
        let e = self.entries.get_mut(&n).expect("touch of uncached block");
        self.lru.remove(&e.tick);
        e.tick = self.clock;
        self.lru.insert(self.clock, n);
    }

    /// Evict the oldest evictable block. `clean_only` skips dirty ones. `Ok(false)` if none can go.
    fn evict_one(&mut self, clean_only: bool) -> Result<bool, IoError> {
        let victim = self
            .lru
            .iter()
            .map(|(&t, &b)| (t, b))
            .find(|&(_, b)| {
                let e = &self.entries[&b];
                !self.store.is_pinned(&e.page) && !(clean_only && self.dirty.contains(&b))
            });
        let Some((tick, b)) = victim else { return Ok(false) };
        if self.dirty.contains(&b) {
            let e = &self.entries[&b];
            self.dev.write_block(b, self.store.bytes(&e.page))?;
            self.unflushed = true;
            self.dirty.remove(&b);
            self.stats.writebacks += 1;
        }
        self.lru.remove(&tick);
        let e = self.entries.remove(&b).unwrap();
        self.store.free(e.page);
        self.stats.evictions += 1;
        Ok(true)
    }

    /// A page for a new entry, evicting if over capacity or if the store is out of memory.
    fn page_for_insert(&mut self) -> Result<Option<S::Page>, IoError> {
        while self.entries.len() >= self.capacity {
            if !self.evict_one(false)? {
                break; // everything is pinned: allow growing past the limit
            }
        }
        loop {
            if let Some(p) = self.store.alloc() {
                return Ok(Some(p));
            }
            if !self.evict_one(false)? {
                return Ok(None);
            }
        }
    }

    fn insert(&mut self, n: u64, page: S::Page, dirty: bool) {
        self.clock += 1;
        self.lru.insert(self.clock, n);
        self.entries.insert(n, Entry { page, tick: self.clock });
        if dirty {
            self.dirty.insert(n);
        }
    }

    fn check(&self, n: u64) -> Result<(), IoError> {
        if n >= self.dev.block_count() { Err(IoError::OutOfRange) } else { Ok(()) }
    }

    /// Make sure block `n` is cached; returns false if no memory could be found for it.
    fn load(&mut self, n: u64) -> Result<bool, IoError> {
        if self.entries.contains_key(&n) {
            self.stats.hits += 1;
            self.touch(n);
            return Ok(true);
        }
        self.stats.misses += 1;
        let Some(mut page) = self.page_for_insert()? else { return Ok(false) };
        if let Err(e) = self.dev.read_block(n, self.store.bytes_mut(&mut page)) {
            self.store.free(page);
            return Err(e);
        }
        self.insert(n, page, false);
        Ok(true)
    }

    /// Load block `n` and take a reference to its page for mapping elsewhere (the returned address
    /// is the store's notion, e.g. a physical frame). While the page is referenced the entry stays
    /// in the cache. `Ok(None)` if the store cannot share pages or memory is short.
    pub fn share_page(&mut self, n: u64) -> Result<Option<u64>, IoError> {
        self.check(n)?;
        if !self.load(n)? {
            return Ok(None);
        }
        Ok(self.store.share(&self.entries[&n].page))
    }

    /// The page of block `n` was modified through a mapping: write it back at the next flush.
    pub fn mark_dirty(&mut self, n: u64) {
        if self.entries.contains_key(&n) {
            self.dirty.insert(n);
        }
    }

    pub fn is_cached(&self, n: u64) -> bool {
        self.entries.contains_key(&n)
    }
}

impl<D: BlockDevice, S: PageStore> BlockDevice for BlockCache<D, S> {
    fn block_count(&self) -> u64 {
        self.dev.block_count()
    }

    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        self.check(n)?;
        if self.load(n)? {
            buf.copy_from_slice(self.store.bytes(&self.entries[&n].page));
            return Ok(());
        }
        self.dev.read_block(n, buf) // no memory for a cache entry
    }

    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        self.check(n)?;
        if self.entries.contains_key(&n) {
            let store = &self.store;
            store.bytes_mut(&mut self.entries.get_mut(&n).unwrap().page).copy_from_slice(buf);
            self.dirty.insert(n);
            self.touch(n);
            return Ok(());
        }
        // Whole-block overwrite: no need to read the old contents.
        match self.page_for_insert()? {
            Some(mut page) => {
                self.store.bytes_mut(&mut page).copy_from_slice(buf);
                self.insert(n, page, true);
                Ok(())
            }
            None => {
                self.unflushed = true;
                self.dev.write_block(n, buf)
            }
        }
    }

    fn flush(&mut self) -> Result<(), IoError> {
        // Ascending block order keeps the device access pattern sequential.
        let dirty: Vec<u64> = self.dirty.iter().copied().collect();
        for n in dirty {
            let e = &self.entries[&n];
            self.dev.write_block(n, self.store.bytes(&e.page))?;
            self.unflushed = true;
            self.dirty.remove(&n);
            self.stats.writebacks += 1;
        }
        if self.unflushed {
            self.dev.flush()?;
            self.unflushed = false;
        }
        Ok(())
    }

    fn write_block_nocache(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        self.check(n)?;
        // Keep a cached copy coherent, but do not create one.
        if self.entries.contains_key(&n) {
            let store = &self.store;
            store.bytes_mut(&mut self.entries.get_mut(&n).unwrap().page).copy_from_slice(buf);
            self.dirty.remove(&n);
        }
        self.unflushed = true;
        self.dev.write_block_nocache(n, buf)
    }

    fn discard(&mut self, n: u64) {
        if let Some(mut e) = self.entries.remove(&n) {
            self.lru.remove(&e.tick);
            self.dirty.remove(&n);
            if self.store.is_pinned(&e.page) {
                // Still mapped somewhere: the mapping outlives the block, show zeros.
                self.store.bytes_mut(&mut e.page).fill(0);
            }
            self.store.free(e.page);
            self.stats.discards += 1;
        }
        self.dev.discard(n);
    }
}

/// In-memory device for tests and host tools.
pub struct RamDisk {
    data: Vec<u8>,
    pub reads: u64,
    pub writes: u64,
    pub flushes: u64,
}

impl RamDisk {
    pub fn new(blocks: u64) -> Self {
        RamDisk { data: alloc::vec![0; blocks as usize * BLOCK_SIZE], reads: 0, writes: 0, flushes: 0 }
    }
    pub fn from_vec(data: Vec<u8>) -> Self {
        assert_eq!(data.len() % BLOCK_SIZE, 0);
        RamDisk { data, reads: 0, writes: 0, flushes: 0 }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }
}

impl BlockDevice for RamDisk {
    fn block_count(&self) -> u64 {
        (self.data.len() / BLOCK_SIZE) as u64
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        let o = (n as usize).checked_mul(BLOCK_SIZE).ok_or(IoError::OutOfRange)?;
        buf.copy_from_slice(self.data.get(o..o + BLOCK_SIZE).ok_or(IoError::OutOfRange)?);
        self.reads += 1;
        Ok(())
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        let o = (n as usize).checked_mul(BLOCK_SIZE).ok_or(IoError::OutOfRange)?;
        self.data.get_mut(o..o + BLOCK_SIZE).ok_or(IoError::OutOfRange)?.copy_from_slice(buf);
        self.writes += 1;
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.flushes += 1;
        Ok(())
    }
}

/// Small deterministic generator for tests (xorshift64*).
pub struct Rng(pub u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform-ish value in `0..n`.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// A device that models a disk with a volatile write cache, for crash tests. Writes sit in a
/// pending list until [`flush`](BlockDevice::flush); [`crash_image`](Self::crash_image) produces
/// what a power cut at this moment could leave behind: everything flushed, plus an arbitrary
/// subset of the pending writes (some of them torn at a 512-byte boundary).
/// `die_after(n)` makes the device fail every request after `n` more writes, so a workload stops
/// at a chosen point.
pub struct CrashDisk {
    durable: Vec<u8>,
    pending: Vec<(u64, Box<Block>)>,
    budget: Option<u64>,
    dead: bool,
    pub writes: u64,
    pub flushes: u64,
}

impl CrashDisk {
    pub fn new(blocks: u64) -> Self {
        CrashDisk { durable: alloc::vec![0; blocks as usize * BLOCK_SIZE], pending: Vec::new(), budget: None, dead: false, writes: 0, flushes: 0 }
    }
    pub fn from_vec(data: Vec<u8>) -> Self {
        assert_eq!(data.len() % BLOCK_SIZE, 0);
        CrashDisk { durable: data, pending: Vec::new(), budget: None, dead: false, writes: 0, flushes: 0 }
    }
    /// Fail all I/O after `writes` more block writes.
    pub fn die_after(&mut self, writes: u64) {
        self.budget = Some(writes);
    }
    pub fn is_dead(&self) -> bool {
        self.dead
    }
    pub fn pending_writes(&self) -> usize {
        self.pending.len()
    }
    /// The disk contents after a power cut now.
    pub fn crash_image(&self, seed: u64) -> Vec<u8> {
        let mut rng = Rng::new(seed);
        let mut img = self.durable.clone();
        let mode = rng.below(4);
        for (n, data) in &self.pending {
            let take = match mode {
                0 => false,                 // nothing unflushed survives
                1 => true,                  // everything survives
                _ => rng.below(2) == 0,     // a random subset
            };
            if !take {
                continue;
            }
            let o = *n as usize * BLOCK_SIZE;
            if rng.below(8) == 0 {
                let sectors = rng.below(8) as usize; // torn: only the first sectors land
                img[o..o + sectors * 512].copy_from_slice(&data[..sectors * 512]);
            } else {
                img[o..o + BLOCK_SIZE].copy_from_slice(&**data);
            }
        }
        img
    }
    /// What the disk holds if everything pending is flushed first.
    pub fn flushed_image(&self) -> Vec<u8> {
        let mut img = self.durable.clone();
        for (n, d) in &self.pending {
            let o = *n as usize * BLOCK_SIZE;
            img[o..o + BLOCK_SIZE].copy_from_slice(&**d);
        }
        img
    }
    fn spend(&mut self) -> Result<(), IoError> {
        if self.dead {
            return Err(IoError::Device);
        }
        if let Some(b) = &mut self.budget {
            if *b == 0 {
                self.dead = true;
                return Err(IoError::Device);
            }
            *b -= 1;
        }
        Ok(())
    }
}

impl BlockDevice for CrashDisk {
    fn block_count(&self) -> u64 {
        (self.durable.len() / BLOCK_SIZE) as u64
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if self.dead {
            return Err(IoError::Device);
        }
        if n >= self.block_count() {
            return Err(IoError::OutOfRange);
        }
        if let Some((_, d)) = self.pending.iter().rev().find(|(b, _)| *b == n) {
            buf.copy_from_slice(&**d);
        } else {
            let o = n as usize * BLOCK_SIZE;
            buf.copy_from_slice(&self.durable[o..o + BLOCK_SIZE]);
        }
        Ok(())
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.block_count() {
            return Err(IoError::OutOfRange);
        }
        self.spend()?;
        self.writes += 1;
        self.pending.push((n, Box::new(*buf)));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), IoError> {
        if self.dead {
            return Err(IoError::Device);
        }
        for (n, d) in self.pending.drain(..) {
            let o = n as usize * BLOCK_SIZE;
            self.durable[o..o + BLOCK_SIZE].copy_from_slice(&*d);
        }
        self.flushes += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blk(v: u8) -> Block {
        [v; BLOCK_SIZE]
    }

    #[test]
    fn partition_offsets_and_bounds() {
        let mut p = Partition::new(RamDisk::new(16), 4, 8).unwrap();
        assert_eq!(p.block_count(), 8);
        p.write_block(0, &blk(9)).unwrap();
        assert_eq!(p.write_block(8, &blk(1)), Err(IoError::OutOfRange));
        let mut b = blk(0);
        p.dev.read_block(4, &mut b).unwrap();
        assert_eq!(b, blk(9));
        p.dev.read_block(3, &mut b).unwrap();
        assert_eq!(b, blk(0));
        assert!(Partition::new(RamDisk::new(16), 10, 7).is_none());
    }

    #[test]
    fn write_back_is_deferred_until_flush() {
        let mut c = BlockCache::new(RamDisk::new(16), 4);
        c.write_block(3, &blk(7)).unwrap();
        assert_eq!(c.device().writes, 0);
        assert_eq!(c.dirty_blocks(), 1);
        let mut b = blk(0);
        c.read_block(3, &mut b).unwrap();
        assert_eq!(b, blk(7));
        assert_eq!(c.device().reads, 0, "read served from cache");
        c.flush().unwrap();
        assert_eq!(c.device().writes, 1);
        assert_eq!(c.device().flushes, 1);
        assert_eq!(c.dirty_blocks(), 0);
        assert_eq!(&c.device().bytes()[3 * BLOCK_SIZE..4 * BLOCK_SIZE], &blk(7)[..]);
    }

    #[test]
    fn lru_eviction_writes_back_dirty_victim() {
        let mut c = BlockCache::new(RamDisk::new(16), 3);
        for i in 0..3 {
            c.write_block(i, &blk(i as u8 + 1)).unwrap();
        }
        let mut b = blk(0);
        c.read_block(0, &mut b).unwrap(); // block 0 is now most recent; 1 is the oldest
        c.write_block(5, &blk(9)).unwrap(); // evicts block 1
        assert_eq!(c.cached_blocks(), 3);
        assert_eq!(c.stats().evictions, 1);
        assert_eq!(c.device().writes, 1);
        assert_eq!(&c.device().bytes()[BLOCK_SIZE..2 * BLOCK_SIZE], &blk(2)[..]);
        // Block 1 must come back from the device with its data.
        c.read_block(1, &mut b).unwrap();
        assert_eq!(b, blk(2));
        assert_eq!(c.stats().misses, 1);
    }

    #[test]
    fn clean_eviction_does_not_write() {
        let mut c = BlockCache::new(RamDisk::new(16), 2);
        let mut b = blk(0);
        for i in 0..6 {
            c.read_block(i, &mut b).unwrap();
        }
        assert_eq!(c.device().writes, 0);
        assert_eq!(c.device().reads, 6);
        assert_eq!(c.stats().evictions, 4);
    }

    #[test]
    fn out_of_range_is_rejected() {
        let mut c = BlockCache::new(RamDisk::new(4), 2);
        let mut b = blk(0);
        assert_eq!(c.read_block(4, &mut b), Err(IoError::OutOfRange));
        assert_eq!(c.write_block(99, &b), Err(IoError::OutOfRange));
    }

    #[test]
    fn overwrite_keeps_one_entry() {
        let mut c = BlockCache::new(RamDisk::new(4), 2);
        c.write_block(1, &blk(1)).unwrap();
        c.write_block(1, &blk(2)).unwrap();
        c.write_block(1, &blk(3)).unwrap();
        assert_eq!(c.cached_blocks(), 1);
        c.flush().unwrap();
        assert_eq!(c.device().writes, 1);
        assert_eq!(&c.device().bytes()[BLOCK_SIZE..2 * BLOCK_SIZE], &blk(3)[..]);
    }

    /// A store whose pages can be "mapped" (pinned) from the outside.
    #[derive(Clone, Default)]
    struct SharedStore {
        pinned: alloc::rc::Rc<core::cell::RefCell<alloc::collections::BTreeSet<usize>>>,
        live: alloc::rc::Rc<core::cell::Cell<usize>>,
    }

    impl PageStore for SharedStore {
        type Page = Box<Block>;
        fn alloc(&mut self) -> Option<Box<Block>> {
            self.live.set(self.live.get() + 1);
            Some(Box::new([0u8; BLOCK_SIZE]))
        }
        fn free(&mut self, _p: Box<Block>) {
            self.live.set(self.live.get() - 1);
        }
        fn bytes<'a>(&self, p: &'a Box<Block>) -> &'a Block {
            p
        }
        fn bytes_mut<'a>(&self, p: &'a mut Box<Block>) -> &'a mut Block {
            p
        }
        fn is_pinned(&self, p: &Box<Block>) -> bool {
            self.pinned.borrow().contains(&(&**p as *const Block as usize))
        }
        fn share(&self, p: &Box<Block>) -> Option<u64> {
            let addr = &**p as *const Block as usize;
            self.pinned.borrow_mut().insert(addr);
            Some(addr as u64)
        }
    }

    #[test]
    fn shared_pages_are_never_evicted_and_keep_their_data() {
        let store = SharedStore::default();
        let mut c = BlockCache::with_store(RamDisk::new(16), 2, store.clone());
        c.write_block(0, &blk(5)).unwrap();
        let addr = c.share_page(0).unwrap().unwrap();
        assert!(c.is_cached(0));
        // Fill the cache well past its capacity: block 0 stays because it is "mapped".
        let mut b = blk(0);
        for i in 1..8 {
            c.read_block(i, &mut b).unwrap();
        }
        assert!(c.is_cached(0));
        assert!(c.cached_blocks() <= 3);
        // The mapped page is the cache's page: a write through the cache shows in the mapping.
        c.write_block(0, &blk(9)).unwrap();
        // SAFETY: the page is alive (pinned) and `addr` is its address.
        assert_eq!(unsafe { (*(addr as *const Block))[17] }, 9);
        // Marked dirty by a mapping writer, it is written back on flush.
        c.flush().unwrap();
        assert_eq!(&c.device().bytes()[..BLOCK_SIZE], &blk(9)[..]);
        store.pinned.borrow_mut().clear();
        c.shrink_to(0).unwrap();
        assert_eq!(c.cached_blocks(), 0);
        assert_eq!(store.live.get(), 0);
    }

    #[test]
    fn discard_drops_dirty_blocks_without_writing() {
        let mut c = BlockCache::new(RamDisk::new(8), 4);
        c.write_block(2, &blk(1)).unwrap();
        c.discard(2);
        c.flush().unwrap();
        assert_eq!(c.device().writes, 0);
        assert_eq!(c.cached_blocks(), 0);
        let mut b = blk(7);
        c.read_block(2, &mut b).unwrap();
        assert_eq!(b, blk(0));
    }

    #[test]
    fn shrink_clean_keeps_dirty_blocks() {
        let mut c = BlockCache::new(RamDisk::new(8), 8);
        let mut b = blk(0);
        c.read_block(0, &mut b).unwrap();
        c.read_block(1, &mut b).unwrap();
        c.write_block(2, &blk(3)).unwrap();
        assert_eq!(c.shrink_clean(10), 2);
        assert_eq!(c.cached_blocks(), 1);
        assert_eq!(c.dirty_blocks(), 1);
        assert_eq!(c.device().writes, 0);
    }

    #[test]
    fn flush_without_writes_does_not_touch_the_device() {
        let mut c = BlockCache::new(RamDisk::new(4), 4);
        c.flush().unwrap();
        assert_eq!(c.device().flushes, 0);
        c.write_block(1, &blk(1)).unwrap();
        c.flush().unwrap();
        c.flush().unwrap();
        assert_eq!(c.device().flushes, 1);
    }
}
