//! `fsck`: read-only consistency check of every on-disk invariant (see `docs/FS.md`).

use super::*;

/// Result of [`Rfs::fsck`].
#[derive(Debug, Default)]
pub struct FsckReport {
    /// Structural problems: the volume is damaged.
    pub errors: Vec<String>,
    /// Harmless inconsistencies (orphaned inodes awaiting [`Rfs::reap_orphans`]).
    pub warnings: Vec<String>,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub used_blocks: u64,
}

impl FsckReport {
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
    }
}

/// One block reachable from an inode: its number, whether it is an indirect (metadata) block,
/// and for data blocks the file block index.
struct Owned {
    blk: u32,
    meta: bool,
    idx: u64,
}

impl<D: BlockDevice> Rfs<D> {
    /// Check every on-disk invariant (read-only; sees the running transaction too).
    pub fn fsck(&mut self) -> Result<FsckReport> {
        Ok(self.fsck_with_owners()?.0)
    }

    fn walk_table(&mut self, ino: Ino, ptr: u32, depth: u8, base: u64, out: &mut Vec<Owned>, r: &mut FsckReport) -> Result<()> {
        if ptr == 0 {
            return Ok(());
        }
        if ptr < self.sb.data_start || ptr >= self.sb.journal_start {
            r.errors.push(alloc::format!("inode {ino}: indirect block {ptr} out of range"));
            return Ok(());
        }
        out.push(Owned { blk: ptr, meta: true, idx: u64::MAX });
        let mut t = [0u8; BLOCK_SIZE];
        self.meta_read(ptr as u64, &mut t)?;
        let child_span = P.pow(depth as u32 - 1);
        for slot in 0..PTRS_PER_BLOCK {
            let e = get_u32(&t, slot * 4);
            if e == 0 {
                continue;
            }
            if depth == 1 {
                out.push(Owned { blk: e, meta: false, idx: base + slot as u64 });
            } else {
                self.walk_table(ino, e, depth - 1, base + slot as u64 * child_span, out, r)?;
            }
        }
        Ok(())
    }

    fn inode_blocks(&mut self, ino: Ino, di: &DiskInode, r: &mut FsckReport) -> Result<Vec<Owned>> {
        let mut out = Vec::new();
        for (i, &b) in di.direct.iter().enumerate() {
            if b != 0 {
                out.push(Owned { blk: b, meta: false, idx: i as u64 });
            }
        }
        self.walk_table(ino, di.indirect, 1, NDIRECT as u64, &mut out, r)?;
        self.walk_table(ino, di.dindirect, 2, NDIRECT as u64 + P, &mut out, r)?;
        self.walk_table(ino, di.tindirect, 3, NDIRECT as u64 + P + P * P, &mut out, r)?;
        Ok(out)
    }

    /// `fsck`, also returning which inode owns each block (0 = nobody, `u32::MAX` = metadata).
    pub(crate) fn fsck_with_owners(&mut self) -> Result<(FsckReport, Vec<u32>)> {
        let mut r = FsckReport::default();
        let sb = self.sb;
        let nblocks = sb.block_count as usize;
        let ninodes = sb.inode_count as usize;
        let mut block_owner = vec![0u32; nblocks];
        let mut refs = vec![0u32; ninodes];
        let mut visited = vec![false; ninodes];
        for b in 0..sb.data_start as usize {
            block_owner[b] = u32::MAX; // metadata
        }
        for b in sb.journal_start as usize..nblocks {
            block_owner[b] = u32::MAX; // journal
        }
        refs[ROOT_INO as usize] = 1;
        let mut stack = vec![ROOT_INO];
        while let Some(ino) = stack.pop() {
            if visited[ino as usize] {
                continue;
            }
            visited[ino as usize] = true;
            let di = match self.get_inode(ino) {
                Ok(d) => d,
                Err(_) => {
                    r.errors.push(alloc::format!("inode {ino}: referenced but free"));
                    continue;
                }
            };
            let kind = di.kind().unwrap();
            match kind {
                Kind::Dir => r.dirs += 1,
                Kind::File => r.files += 1,
                Kind::Symlink => r.symlinks += 1,
            }
            self.claim_blocks(ino, &di, &mut block_owner, &mut r)?;
            if kind == Kind::Symlink && (di.size == 0 || di.size > SYMLINK_MAX as u64) {
                r.errors.push(alloc::format!("inode {ino}: symlink with bad length {}", di.size));
            }
            if kind == Kind::Dir {
                if di.size % BLOCK_SIZE as u64 != 0 {
                    r.errors.push(alloc::format!("dir {ino}: size {} is not a whole number of blocks", di.size));
                }
                let entries = self.dir_entries_raw(ino)?;
                let mut names: BTreeSet<Vec<u8>> = BTreeSet::new();
                for (eino, ekind, nlen, name) in entries {
                    if eino as usize >= ninodes || eino == 0 {
                        r.errors.push(alloc::format!("dir {ino}: entry points at bad inode {eino}"));
                        continue;
                    }
                    if nlen as usize > NAME_MAX || name.is_empty() || name.contains(&b'/') {
                        r.errors.push(alloc::format!("dir {ino}: bad entry name for inode {eino}"));
                    }
                    if !names.insert(name.clone()) {
                        r.errors.push(alloc::format!("dir {ino}: duplicate name {:?}", String::from_utf8_lossy(&name)));
                    }
                    match self.get_inode(eino) {
                        Ok(t) => {
                            if t.kind().map(Kind::code) != Some(ekind) {
                                r.errors.push(alloc::format!("dir {ino}: entry kind mismatch for inode {eino}"));
                            }
                            if t.kind() == Some(Kind::Dir) && refs[eino as usize] > 0 {
                                r.errors.push(alloc::format!("dir {eino}: linked from more than one place"));
                                continue;
                            }
                        }
                        Err(_) => {
                            r.errors.push(alloc::format!("dir {ino}: entry points at free inode {eino}"));
                            continue;
                        }
                    }
                    refs[eino as usize] += 1;
                    stack.push(eino);
                }
            }
        }
        // Link counts and orphans.
        let ibits = self.read_bitmap(sb.ibitmap_start, ninodes as u64)?;
        let bbits = self.read_bitmap(sb.bbitmap_start, nblocks as u64)?;
        let bit = |bits: &[u8], i: usize| bits[i / 8] & (1 << (i % 8)) != 0;
        for ino in 1..sb.inode_count {
            let allocated = bit(&ibits, ino as usize);
            let live = self.get_inode(ino).ok();
            match (allocated, &live) {
                (true, None) => r.errors.push(alloc::format!("inode {ino}: marked allocated but empty")),
                (false, Some(_)) => r.errors.push(alloc::format!("inode {ino}: in use but marked free")),
                _ => {}
            }
            if let Some(di) = live {
                if !visited[ino as usize] {
                    if di.nlink == 0 {
                        r.warnings.push(alloc::format!("inode {ino}: orphan (unlinked but allocated)"));
                        // Its blocks are still allocated; account for them below.
                        let mut quiet = FsckReport::default();
                        for o in self.inode_blocks(ino, &di, &mut quiet)? {
                            if (o.blk as usize) < nblocks && block_owner[o.blk as usize] == 0 {
                                block_owner[o.blk as usize] = ino;
                            }
                        }
                    } else {
                        r.errors.push(alloc::format!("inode {ino}: allocated but unreachable (nlink {})", di.nlink));
                    }
                } else if di.nlink as u32 != refs[ino as usize] {
                    r.errors.push(alloc::format!("inode {ino}: nlink {} but {} directory entries", di.nlink, refs[ino as usize]));
                }
            }
        }
        // Block bitmap.
        let mut used = 0u32;
        for b in 0..nblocks {
            let marked = bit(&bbits, b);
            if marked {
                used += 1;
            }
            if marked && block_owner[b] == 0 {
                r.errors.push(alloc::format!("block {b}: marked used but not owned by any inode (leak)"));
            } else if !marked && block_owner[b] != 0 {
                r.errors.push(alloc::format!("block {b}: in use by inode {} but marked free", block_owner[b]));
            }
        }
        r.used_blocks = used as u64;
        let free_blocks = nblocks as u32 - used;
        if free_blocks != sb.free_blocks {
            r.errors.push(alloc::format!("free block count {} but bitmap says {free_blocks}", sb.free_blocks));
        }
        let free_inodes = (1..ninodes).filter(|&i| !bit(&ibits, i)).count() as u32;
        if free_inodes != sb.free_inodes {
            r.errors.push(alloc::format!("free inode count {} but bitmap says {free_inodes}", sb.free_inodes));
        }
        Ok((r, block_owner))
    }

    fn claim_blocks(&mut self, ino: Ino, di: &DiskInode, owner: &mut [u32], r: &mut FsckReport) -> Result<()> {
        let nfile_blocks = di.size.div_ceil(BLOCK_SIZE as u64);
        for o in self.inode_blocks(ino, di, r)? {
            let what = if o.meta { "indirect" } else { "data" };
            if o.blk < self.sb.data_start || o.blk >= self.sb.journal_start {
                r.errors.push(alloc::format!("inode {ino}: {what} block {} out of range", o.blk));
            } else if owner[o.blk as usize] != 0 {
                r.errors.push(alloc::format!("inode {ino}: {what} block {} already owned by inode {}", o.blk, owner[o.blk as usize]));
            } else {
                owner[o.blk as usize] = ino;
                if !o.meta && o.idx >= nfile_blocks {
                    r.errors.push(alloc::format!("inode {ino}: data block {} (file block {}) lies beyond the end of the file", o.blk, o.idx));
                }
            }
        }
        Ok(())
    }

    /// All live entries of a directory as stored: (inode, kind code, name length, name).
    fn dir_entries_raw(&mut self, dir: Ino) -> Result<Vec<(u32, u8, u8, Vec<u8>)>> {
        let mut di = self.dir_inode(dir)?;
        let mut out = Vec::new();
        for bi in 0..di.size / BLOCK_SIZE as u64 {
            let Some((blk, _)) = self.bmap(&mut di, bi, Map::Lookup)? else { continue };
            let mut b = [0u8; BLOCK_SIZE];
            self.meta_read(blk as u64, &mut b)?;
            for s in 0..DIRENTS_PER_BLOCK {
                let e = &b[s * DIRENT_SIZE..(s + 1) * DIRENT_SIZE];
                let eino = get_u32(e, 0);
                if eino != 0 {
                    let len = (e[4] as usize).min(NAME_MAX);
                    out.push((eino, e[5], e[4], e[6..6 + len].to_vec()));
                }
            }
        }
        Ok(out)
    }
}
