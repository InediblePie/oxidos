//! Directory operations with an in-memory index.
//!
//! A directory is a file of 256-byte slots. Scanning it for every lookup made creating N files in
//! one directory quadratic, so the first operation on a directory reads it once into a
//! [`DirIndex`] (name -> slot, slot -> entry, set of free slots) and later lookups, inserts and
//! removals are logarithmic. The index only mirrors what is on disk (all changes go through the
//! functions here) and is dropped whenever an operation is rolled back or the inode is freed.

use super::*;

/// A directory holds at most this many entries (so its index stays small).
pub const DIR_MAX_ENTRIES: u64 = 32768;
/// Entries held in all cached indexes together; beyond this the cache is emptied.
const CACHE_BUDGET: usize = 65536;

struct DirIndex {
    entries: BTreeMap<u64, (Ino, u8, String)>,
    names: BTreeMap<String, u64>,
    free: BTreeSet<u64>,
    nslots: u64,
    /// Position of the last `readdir` answer: (index, slot); makes sequential listing linear.
    cursor: Option<(usize, u64)>,
}

#[derive(Default)]
pub(crate) struct DirCache {
    map: BTreeMap<Ino, DirIndex>,
    total: usize,
}

impl DirCache {
    pub fn clear(&mut self) {
        self.map.clear();
        self.total = 0;
    }
    pub fn forget(&mut self, ino: Ino) {
        if let Some(ix) = self.map.remove(&ino) {
            self.total -= ix.entries.len();
        }
    }
}

impl<D: BlockDevice> Rfs<D> {
    pub(crate) fn dir_inode(&mut self, dir: Ino) -> Result<DiskInode> {
        let di = self.get_inode(dir)?;
        if di.kind() != Some(Kind::Dir) {
            return Err(Error::NotDir);
        }
        Ok(di)
    }

    /// Read directory `dir` into the cache unless it is there already.
    fn dir_load(&mut self, dir: Ino) -> Result<()> {
        if self.dirs.map.contains_key(&dir) {
            return Ok(());
        }
        let mut di = self.dir_inode(dir)?;
        let nslots = di.size / DIRENT_SIZE as u64;
        let mut ix = DirIndex { entries: BTreeMap::new(), names: BTreeMap::new(), free: BTreeSet::new(), nslots, cursor: None };
        for bi in 0..di.size / BLOCK_SIZE as u64 {
            let mapped = self.bmap(&mut di, bi, Map::Lookup)?;
            let mut b = [0u8; BLOCK_SIZE];
            if let Some((blk, _)) = mapped {
                self.meta_read(blk as u64, &mut b)?;
            }
            for s in 0..DIRENTS_PER_BLOCK {
                let e = &b[s * DIRENT_SIZE..(s + 1) * DIRENT_SIZE];
                let slot = bi * DIRENTS_PER_BLOCK as u64 + s as u64;
                let ino = get_u32(e, 0);
                if ino == 0 {
                    ix.free.insert(slot);
                    continue;
                }
                let len = (e[4] as usize).min(NAME_MAX);
                let name = String::from_utf8(e[6..6 + len].to_vec()).map_err(|_| Error::Corrupt)?;
                ix.names.insert(name.clone(), slot);
                ix.entries.insert(slot, (ino, e[5], name));
            }
        }
        if self.dirs.total + ix.entries.len() > CACHE_BUDGET {
            self.dirs.clear();
        }
        self.dirs.total += ix.entries.len();
        self.dirs.map.insert(dir, ix);
        Ok(())
    }

    pub(crate) fn dir_lookup(&mut self, dir: Ino, name: &str) -> Result<Option<(Ino, u8)>> {
        self.dir_load(dir)?;
        let ix = &self.dirs.map[&dir];
        Ok(ix.names.get(name).map(|slot| {
            let (ino, kind, _) = &ix.entries[slot];
            (*ino, *kind)
        }))
    }

    pub(crate) fn dir_is_empty(&mut self, dir: Ino) -> Result<bool> {
        self.dir_load(dir)?;
        Ok(self.dirs.map[&dir].entries.is_empty())
    }

    pub(crate) fn dir_nth(&mut self, dir: Ino, index: usize) -> Result<Option<DirEntry>> {
        self.dir_load(dir)?;
        let ix = self.dirs.map.get_mut(&dir).unwrap();
        let found = match ix.cursor {
            Some((i, slot)) if i + 1 == index => ix.entries.range(slot + 1..).next(),
            Some((i, slot)) if i == index => ix.entries.range(slot..).next(),
            _ => ix.entries.iter().nth(index),
        }
        .map(|(&slot, (ino, kind, name))| (slot, *ino, *kind, name.clone()));
        match found {
            None => Ok(None),
            Some((slot, ino, kind, name)) => {
                ix.cursor = Some((index, slot));
                Ok(Some(DirEntry { name, kind: Kind::from_code(kind).ok_or(Error::Corrupt)?, ino }))
            }
        }
    }

    fn write_slot(&mut self, di: &mut DiskInode, slot: u64, entry: &[u8; DIRENT_SIZE]) -> Result<()> {
        let (bi, s) = (slot / DIRENTS_PER_BLOCK as u64, (slot % DIRENTS_PER_BLOCK as u64) as usize);
        let (blk, _) = self.bmap(di, bi, Map::Meta)?.ok_or(Error::Corrupt)?;
        self.meta_update(blk as u64, |b| b[s * DIRENT_SIZE..(s + 1) * DIRENT_SIZE].copy_from_slice(entry))
    }

    /// Add an entry to directory `dir` (the name must not exist).
    pub(crate) fn dir_add(&mut self, dir: Ino, name: &str, ino: Ino, kind: Kind) -> Result<()> {
        self.dir_load(dir)?;
        let mut di = self.dir_inode(dir)?;
        let ix = &self.dirs.map[&dir];
        let (slot, grow) = match ix.free.iter().next() {
            Some(&s) => (s, false),
            None => {
                if ix.nslots >= DIR_MAX_ENTRIES {
                    return Err(Error::NoSpc);
                }
                (ix.nslots, true)
            }
        };
        let mut e = [0u8; DIRENT_SIZE];
        put_u32(&mut e, 0, ino);
        e[4] = name.len() as u8;
        e[5] = kind.code();
        e[6..6 + name.len()].copy_from_slice(name.as_bytes());
        self.write_slot(&mut di, slot, &e)?;
        let ix = self.dirs.map.get_mut(&dir).unwrap();
        if grow {
            // A new block: its other slots are free.
            ix.free.extend(slot + 1..slot + DIRENTS_PER_BLOCK as u64);
            ix.nslots += DIRENTS_PER_BLOCK as u64;
            di.size += BLOCK_SIZE as u64;
        } else {
            ix.free.remove(&slot);
        }
        ix.entries.insert(slot, (ino, kind.code(), String::from(name)));
        ix.names.insert(String::from(name), slot);
        ix.cursor = None;
        self.dirs.total += 1;
        let now = self.now();
        di.mtime = now;
        di.ctime = now;
        self.put_inode(dir, &di)
    }

    /// Remove the entry `name` from directory `dir`.
    pub(crate) fn dir_remove(&mut self, dir: Ino, name: &str) -> Result<()> {
        self.dir_load(dir)?;
        let mut di = self.dir_inode(dir)?;
        let slot = *self.dirs.map[&dir].names.get(name).ok_or(Error::NoEnt)?;
        self.write_slot(&mut di, slot, &[0u8; DIRENT_SIZE])?;
        let ix = self.dirs.map.get_mut(&dir).unwrap();
        ix.names.remove(name);
        ix.entries.remove(&slot);
        ix.free.insert(slot);
        ix.cursor = None;
        self.dirs.total -= 1;
        let now = self.now();
        di.mtime = now;
        di.ctime = now;
        self.put_inode(dir, &di)
    }
}
