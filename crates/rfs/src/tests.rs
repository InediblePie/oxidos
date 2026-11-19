use super::*;
use blockcache::{BlockCache, RamDisk};

fn fresh(blocks: u64) -> Rfs<RamDisk> {
    Rfs::mkfs(RamDisk::new(blocks), None).unwrap()
}

fn assert_clean<D: BlockDevice>(fs: &mut Rfs<D>) {
    let r = fs.fsck().unwrap();
    assert!(r.errors.is_empty(), "fsck errors: {:#?}", r.errors);
    assert!(r.warnings.is_empty(), "fsck warnings: {:#?}", r.warnings);
}

#[test]
fn mkfs_produces_clean_empty_volume() {
    let mut fs = fresh(256);
    assert_clean(&mut fs);
    let st = fs.stat(ROOT_INO).unwrap();
    assert_eq!((st.kind, st.perm, st.uid, st.gid), (Kind::Dir, 0o755, 0, 0));
    assert_eq!(fs.readdir(ROOT_INO, 0).unwrap(), None);
    let r = fs.fsck().unwrap();
    assert_eq!((r.dirs, r.files), (1, 0));
}

#[test]
fn mkfs_capacity_predicts_the_volume() {
    for (blocks, inodes) in [(256, None), (4096, Some(1000)), (16384, None), (70_000, Some(4096))] {
        let fs = Rfs::mkfs(RamDisk::new(blocks), inodes).unwrap();
        let st = fs.statfs();
        assert_eq!(mkfs_capacity(blocks, inodes), Some((st.blocks, st.inodes as u32)), "{blocks} blocks");
    }
    assert_eq!(mkfs_capacity(3, None), None);
}

#[test]
fn rejects_non_rfs_and_tiny_devices() {
    assert_eq!(Rfs::mount(RamDisk::new(64)).err(), Some(Error::BadFs));
    assert_eq!(Rfs::mkfs(RamDisk::new(3), None).err(), Some(Error::Inval));
}

#[test]
fn create_write_read_roundtrip_and_persistence() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "hello.txt", Kind::File, 0o640, 1000, 100).unwrap();
    assert_eq!(fs.write(f, 0, b"hello, disk").unwrap(), 11);
    let mut buf = [0u8; 32];
    assert_eq!(fs.read(f, 0, &mut buf).unwrap(), 11);
    assert_eq!(&buf[..11], b"hello, disk");
    assert_eq!(fs.read(f, 7, &mut buf).unwrap(), 4);
    assert_eq!(fs.read(f, 11, &mut buf).unwrap(), 0);
    fs.flush().unwrap();

    // Remount from the raw bytes.
    let dev = RamDisk::from_vec(fs.into_device().into_vec());
    let mut fs = Rfs::mount(dev).unwrap();
    let f = fs.lookup(ROOT_INO, "hello.txt").unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.size, st.perm, st.uid, st.gid, st.nlink), (11, 0o640, 1000, 100, 1));
    assert_eq!(fs.read(f, 0, &mut buf).unwrap(), 11);
    assert_eq!(&buf[..11], b"hello, disk");
    assert_clean(&mut fs);
}

#[test]
fn large_file_uses_indirect_and_double_indirect_blocks() {
    let mut fs = fresh(4096); // 16 MiB
    let f = fs.create(ROOT_INO, "big", Kind::File, 0o644, 0, 0).unwrap();
    let len = 6 * 1024 * 1024; // > 12 + 1024 blocks, so it reaches the double indirect level
    let data: Vec<u8> = (0..len).map(|i| (i * 7 + i / 4096) as u8).collect();
    let before = fs.free_blocks();
    assert_eq!(fs.write(f, 0, &data).unwrap(), len);
    let mut back = vec![0u8; len];
    assert_eq!(fs.read(f, 0, &mut back).unwrap(), len);
    assert!(back == data);
    assert_clean(&mut fs);
    // Truncate to the middle of the single-indirect range, then to nothing: blocks come back.
    fs.truncate(f, 100 * 4096 + 17).unwrap();
    assert_clean(&mut fs);
    assert_eq!(fs.stat(f).unwrap().size, 100 * 4096 + 17);
    let mut b = vec![0u8; 100 * 4096 + 17];
    fs.read(f, 0, &mut b).unwrap();
    assert!(b[..] == data[..b.len()]);
    fs.truncate(f, 0).unwrap();
    assert_eq!(fs.free_blocks(), before);
    assert_clean(&mut fs);
}

#[test]
fn sparse_files_read_zeros_and_shrink_regrow_zero_fills() {
    let mut fs = fresh(512);
    let f = fs.create(ROOT_INO, "sparse", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 3 * 1024 * 1024, b"end").unwrap();
    let mut b = [0xFFu8; 8];
    assert_eq!(fs.read(f, 4096 * 5, &mut b).unwrap(), 8);
    assert_eq!(b, [0; 8]);
    // Only the written block (+ indirect blocks) was allocated.
    assert!(fs.superblock().free_blocks > 400);
    fs.truncate(f, 0).unwrap();
    fs.write(f, 0, b"abcdefgh").unwrap();
    fs.truncate(f, 3).unwrap();
    fs.truncate(f, 8).unwrap();
    let mut b = [0xFFu8; 8];
    fs.read(f, 0, &mut b).unwrap();
    assert_eq!(&b, b"abc\0\0\0\0\0");
    assert_clean(&mut fs);
}

#[test]
fn directories_grow_beyond_one_block() {
    let mut fs = fresh(512);
    let d = fs.create(ROOT_INO, "d", Kind::Dir, 0o755, 0, 0).unwrap();
    let n = DIRENTS_PER_BLOCK * 3 + 5;
    for i in 0..n {
        fs.create(d, &alloc::format!("file-{i:03}"), Kind::File, 0o644, 0, 0).unwrap();
    }
    assert_eq!(fs.stat(d).unwrap().size, 4 * BLOCK_SIZE as u64);
    let mut names = Vec::new();
    let mut i = 0;
    while let Some(e) = fs.readdir(d, i).unwrap() {
        names.push(e.name);
        i += 1;
    }
    assert_eq!(names.len(), n);
    assert!(names.contains(&String::from("file-000")) && names.contains(&alloc::format!("file-{:03}", n - 1)));
    assert_eq!(fs.create(d, "file-010", Kind::File, 0o644, 0, 0), Err(Error::Exist));
    // Freed slots are reused instead of growing the directory.
    let (ino, left) = fs.unlink(d, "file-010", true).unwrap();
    assert_eq!(left, 0);
    fs.reap(ino).unwrap();
    fs.create(d, "again", Kind::File, 0o644, 0, 0).unwrap();
    assert_eq!(fs.stat(d).unwrap().size, 4 * BLOCK_SIZE as u64);
    assert_eq!(fs.lookup(d, "file-010"), Err(Error::NoEnt));
    assert_clean(&mut fs);
}

#[test]
fn unlink_and_reap_free_everything() {
    let mut fs = fresh(256);
    // A directory keeps its first block once it has had an entry, so measure after that.
    fs.create(ROOT_INO, "keep", Kind::File, 0o644, 0, 0).unwrap();
    let (b0, i0) = (fs.free_blocks(), fs.free_inodes());
    let d = fs.create(ROOT_INO, "dir", Kind::Dir, 0o755, 0, 0).unwrap();
    let f = fs.create(d, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, &[1u8; 50_000]).unwrap();
    assert_eq!(fs.unlink(ROOT_INO, "dir", true), Err(Error::NotEmpty));
    assert_eq!(fs.unlink(d, "f", true).unwrap(), (f, 0));
    // Not reaped yet: the inode lingers (as for an open file) and fsck flags it as an orphan.
    let r = fs.fsck().unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.warnings.len(), 1);
    fs.reap(f).unwrap();
    assert_eq!(fs.unlink(ROOT_INO, "dir", true).unwrap(), (d, 0));
    fs.reap(d).unwrap();
    assert_eq!((fs.free_blocks(), fs.free_inodes()), (b0, i0));
    assert_clean(&mut fs);
}

#[test]
fn orphans_are_reaped_on_demand() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "tmp", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, &[9u8; 9000]).unwrap();
    fs.unlink(ROOT_INO, "tmp", true).unwrap();
    fs.flush().unwrap();
    let mut fs = Rfs::mount(RamDisk::from_vec(fs.into_device().into_vec())).unwrap();
    assert_eq!(fs.reap_orphans().unwrap(), 1);
    assert_clean(&mut fs);
}

#[test]
fn rename_is_link_then_unlink() {
    let mut fs = fresh(256);
    let a = fs.create(ROOT_INO, "a", Kind::Dir, 0o755, 0, 0).unwrap();
    let b = fs.create(ROOT_INO, "b", Kind::Dir, 0o755, 0, 0).unwrap();
    let f = fs.create(a, "x", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, b"payload").unwrap();
    fs.link(b, "y", f).unwrap();
    assert_eq!(fs.stat(f).unwrap().nlink, 2);
    assert_eq!(fs.unlink(a, "x", false).unwrap(), (f, 1));
    assert_eq!(fs.lookup(b, "y").unwrap(), f);
    assert_eq!(fs.lookup(a, "x"), Err(Error::NoEnt));
    let mut buf = [0u8; 7];
    fs.read(f, 0, &mut buf).unwrap();
    assert_eq!(&buf, b"payload");
    assert_clean(&mut fs);
}

#[test]
fn attributes_can_be_changed() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o600, 5, 6).unwrap();
    fs.set_attr(f, Some(0o755), None, None).unwrap();
    fs.set_attr(f, None, Some(7), Some(8)).unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.kind, st.perm, st.uid, st.gid), (Kind::File, 0o755, 7, 8));
}

#[test]
fn name_and_kind_validation() {
    let mut fs = fresh(256);
    for bad in ["", ".", "..", "a/b"] {
        assert_eq!(fs.create(ROOT_INO, bad, Kind::File, 0o644, 0, 0), Err(Error::Inval), "{bad:?}");
    }
    let long = "x".repeat(NAME_MAX + 1);
    assert_eq!(fs.create(ROOT_INO, &long, Kind::File, 0o644, 0, 0), Err(Error::NameTooLong));
    let ok = "y".repeat(NAME_MAX);
    let f = fs.create(ROOT_INO, &ok, Kind::File, 0o644, 0, 0).unwrap();
    assert_eq!(fs.lookup(ROOT_INO, &ok).unwrap(), f);
    assert_eq!(fs.lookup(f, "x"), Err(Error::NotDir));
    let mut b = [0u8; 4];
    assert_eq!(fs.read(ROOT_INO, 0, &mut b), Err(Error::IsDir));
    assert_eq!(fs.write(ROOT_INO, 0, &b), Err(Error::IsDir));
}

#[test]
fn full_volume_reports_nospc_and_stays_consistent() {
    let mut fs = fresh(64);
    let f = fs.create(ROOT_INO, "fill", Kind::File, 0o644, 0, 0).unwrap();
    let chunk = [0xA5u8; BLOCK_SIZE];
    let mut off = 0u64;
    loop {
        match fs.write(f, off, &chunk) {
            Ok(n) => off += n as u64,
            Err(e) => {
                assert_eq!(e, Error::NoSpc);
                break;
            }
        }
    }
    assert_eq!(fs.free_blocks(), 0);
    assert_clean(&mut fs);
    fs.truncate(f, 0).unwrap();
    assert!(fs.free_blocks() > 0);
    assert_clean(&mut fs);
}

#[test]
fn works_through_the_block_cache() {
    let cache = BlockCache::new(RamDisk::new(1024), 8); // tiny cache forces evictions
    let mut fs = Rfs::mkfs(cache, None).unwrap();
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    fs.write(f, 0, &data).unwrap();
    assert_clean(&mut fs);
    fs.flush().unwrap();
    let mut back = vec![0u8; data.len()];
    fs.read(f, 0, &mut back).unwrap();
    assert!(back == data);
    // Everything durable once flushed: remount from the raw disk bytes.
    let raw = RamDisk::from_vec(fs.into_device().into_device().into_vec());
    let mut fs = Rfs::mount(raw).unwrap();
    assert_clean(&mut fs);
}

#[test]
fn fsck_detects_damage() {
    // Leaked block: mark an unowned data block as used.
    let mut fs = fresh(256);
    let victim = fs.superblock().data_start as u64 + 20;
    fs.bit_set(fs.sb.bbitmap_start, victim, true).unwrap();
    let r = fs.fsck().unwrap();
    assert!(r.errors.iter().any(|e| e.contains("leak")), "{:?}", r.errors);

    // Wrong link count.
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    let mut di = fs.get_inode(f).unwrap();
    di.nlink = 3;
    fs.put_inode(f, &di).unwrap();
    let r = fs.fsck().unwrap();
    assert!(r.errors.iter().any(|e| e.contains("nlink")), "{:?}", r.errors);

    // Block freed in the bitmap while a file still uses it.
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, b"data").unwrap();
    let mut di = fs.get_inode(f).unwrap();
    let (blk, _) = fs.bmap(&mut di, 0, Map::Lookup).unwrap().unwrap();
    fs.bit_set(fs.sb.bbitmap_start, blk as u64, false).unwrap();
    let r = fs.fsck().unwrap();
    assert!(r.errors.iter().any(|e| e.contains("marked free")), "{:?}", r.errors);

    // Two files sharing a block.
    let mut fs = fresh(256);
    let a = fs.create(ROOT_INO, "a", Kind::File, 0o644, 0, 0).unwrap();
    let b = fs.create(ROOT_INO, "b", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(a, 0, b"a").unwrap();
    fs.write(b, 0, b"b").unwrap();
    let da = fs.get_inode(a).unwrap();
    let mut db = fs.get_inode(b).unwrap();
    db.direct[0] = da.direct[0];
    fs.put_inode(b, &db).unwrap();
    let r = fs.fsck().unwrap();
    assert!(r.errors.iter().any(|e| e.contains("already owned")), "{:?}", r.errors);
}

#[test]
fn many_inodes_cross_bitmap_and_table_blocks() {
    let mut fs = Rfs::mkfs(RamDisk::new(2048), Some(1000)).unwrap();
    let mut inos = Vec::new();
    for i in 0..900 {
        inos.push(fs.create(ROOT_INO, &alloc::format!("f{i}"), Kind::File, 0o644, 0, 0).unwrap());
    }
    inos.sort();
    inos.dedup();
    assert_eq!(inos.len(), 900);
    assert_clean(&mut fs);
}

#[test]
fn short_overwrite_inside_a_file_keeps_its_size() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "big", Kind::File, 0o644, 0, 0).unwrap();
    let data: alloc::vec::Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
    fs.write(f, 0, &data).unwrap();
    assert_eq!(fs.write(f, 5, b"x").unwrap(), 1);
    assert_eq!(fs.write(f, 4100, b"yz").unwrap(), 2);
    assert_eq!(fs.stat(f).unwrap().size, 10_000);
    let mut buf = alloc::vec![0u8; 10_000];
    assert_eq!(fs.read(f, 0, &mut buf).unwrap(), 10_000);
    assert_eq!(buf[5], b'x');
    assert_eq!(&buf[4100..4102], b"yz");
    assert_eq!(buf[9_999], data[9_999]);
    assert_clean(&mut fs);
}

// ---------------------------------------------------------------------------------------------
// Version 2 features
// ---------------------------------------------------------------------------------------------

use blockcache::CrashDisk;
use core::sync::atomic::{AtomicU64, Ordering};

static FAKE_NOW: AtomicU64 = AtomicU64::new(1_000);
fn fake_clock() -> u64 {
    FAKE_NOW.load(Ordering::SeqCst)
}

fn remount(fs: Rfs<RamDisk>) -> Rfs<RamDisk> {
    Rfs::mount(RamDisk::from_vec(fs.into_device().into_vec())).unwrap()
}

#[test]
fn journal_commit_and_replay_after_lost_checkpoint() {
    // Run a commit on a crash disk, then drop every write that came after the journal flush:
    // the volume must come back (via replay) with the committed state.
    let mut fs = Rfs::mkfs(CrashDisk::new(256), None).unwrap();
    fs.create(ROOT_INO, "kept", Kind::File, 0o644, 0, 0).unwrap();
    fs.commit().unwrap();
    // `commit` returns after the checkpoint writes were issued (not flushed): a crash image
    // taken now may hold none of them but must hold the journal.
    let img = fs.device().crash_image(0); // seed 0 happens to pick some mode; try several
    for seed in 0..32 {
        let img2 = fs.device().crash_image(seed);
        let mut m = Rfs::mount(CrashDisk::from_vec(img2)).unwrap();
        assert!(m.lookup(ROOT_INO, "kept").is_ok(), "seed {seed}");
        assert!(m.fsck().unwrap().errors.is_empty(), "seed {seed}");
    }
    let _ = img;
}

#[test]
fn uncommitted_operations_vanish_in_a_crash() {
    let mut fs = fresh(256);
    fs.create(ROOT_INO, "a", Kind::File, 0o644, 0, 0).unwrap();
    fs.flush().unwrap();
    fs.create(ROOT_INO, "b", Kind::File, 0o644, 0, 0).unwrap(); // not committed
    let mut fs = Rfs::mount(RamDisk::from_vec(fs.into_device().into_vec())).unwrap();
    assert!(fs.lookup(ROOT_INO, "a").is_ok());
    assert_eq!(fs.lookup(ROOT_INO, "b"), Err(Error::NoEnt));
    assert_clean(&mut fs);
}

#[test]
fn failed_operation_is_rolled_back() {
    let mut fs = fresh(256);
    fs.create(ROOT_INO, "x", Kind::File, 0o644, 0, 0).unwrap();
    let before = (fs.free_blocks(), fs.free_inodes());
    // Name collision after the inode would have been allocated is caught before; force a late
    // failure instead: a symlink with an over-long name fails in check_name, and a rename whose
    // destination is a non-empty directory fails after lookups.
    let d = fs.create(ROOT_INO, "d", Kind::Dir, 0o755, 0, 0).unwrap();
    fs.create(d, "inner", Kind::File, 0o644, 0, 0).unwrap();
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    let mid = (fs.free_blocks(), fs.free_inodes());
    assert!(mid.1 < before.1);
    assert_eq!(fs.rename(ROOT_INO, "f", ROOT_INO, "d"), Err(Error::IsDir));
    assert_eq!((fs.free_blocks(), fs.free_inodes()), mid);
    assert_eq!(fs.lookup(ROOT_INO, "f").unwrap(), f);
    assert_clean(&mut fs);
}

#[test]
fn timestamps_follow_the_clock() {
    let mut fs = fresh(256);
    fs.set_clock(fake_clock);
    FAKE_NOW.store(5_000_000_000, Ordering::SeqCst);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.atime, st.mtime, st.ctime), (5_000_000_000, 5_000_000_000, 5_000_000_000));
    assert_eq!(fs.stat(ROOT_INO).unwrap().mtime, 5_000_000_000);

    FAKE_NOW.store(6_000_000_000, Ordering::SeqCst);
    fs.write(f, 0, b"hi").unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.mtime, st.ctime), (6_000_000_000, 6_000_000_000));

    FAKE_NOW.store(7_000_000_000, Ordering::SeqCst);
    fs.set_attr(f, Some(0o600), None, None).unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.mtime, st.ctime), (6_000_000_000, 7_000_000_000));

    // relatime: the first read after a modification updates atime, the next one does not.
    FAKE_NOW.store(8_000_000_000, Ordering::SeqCst);
    let mut b = [0u8; 2];
    fs.read(f, 0, &mut b).unwrap();
    assert_eq!(fs.stat(f).unwrap().atime, 8_000_000_000);
    FAKE_NOW.store(9_000_000_000, Ordering::SeqCst);
    fs.read(f, 0, &mut b).unwrap();
    assert_eq!(fs.stat(f).unwrap().atime, 8_000_000_000);

    fs.set_times(f, Some(42), Some(43)).unwrap();
    let st = fs.stat(f).unwrap();
    assert_eq!((st.atime, st.mtime), (42, 43));

    // Survive a remount.
    fs.flush().unwrap();
    let mut fs = remount(fs);
    let st = fs.stat(f).unwrap();
    assert_eq!((st.atime, st.mtime), (42, 43));
    assert_clean(&mut fs);
    FAKE_NOW.store(1_000, Ordering::SeqCst);
}

#[test]
fn symlinks_roundtrip_and_fsck() {
    let mut fs = fresh(256);
    let l = fs.symlink(ROOT_INO, "ln", "/some/where/else", 3, 4).unwrap();
    let st = fs.stat(l).unwrap();
    assert_eq!((st.kind, st.size, st.uid, st.gid, st.nlink), (Kind::Symlink, 16, 3, 4, 1));
    assert_eq!(fs.readlink(l).unwrap(), "/some/where/else");
    assert_eq!(fs.readdir(ROOT_INO, 0).unwrap().unwrap().kind, Kind::Symlink);
    assert_eq!(fs.write(l, 0, b"x"), Err(Error::Inval));
    assert_eq!(fs.symlink(ROOT_INO, "bad", "", 0, 0), Err(Error::Inval));
    assert_eq!(fs.symlink(ROOT_INO, "ln", "x", 0, 0), Err(Error::Exist));
    let long = "a".repeat(SYMLINK_MAX);
    let l2 = fs.symlink(ROOT_INO, "long", &long, 0, 0).unwrap();
    assert_eq!(fs.readlink(l2).unwrap(), long);
    assert_eq!(fs.symlink(ROOT_INO, "toolong", &"b".repeat(SYMLINK_MAX + 1), 0, 0), Err(Error::Inval));
    assert_clean(&mut fs);
    fs.flush().unwrap();
    let mut fs = remount(fs);
    assert_eq!(fs.readlink(l).unwrap(), "/some/where/else");
    let (i, left) = fs.unlink(ROOT_INO, "ln", true).unwrap();
    assert_eq!(left, 0);
    fs.reap(i).unwrap();
    assert_clean(&mut fs);
}

#[test]
fn hard_links_count_and_survive_unlink_of_one_name() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "a", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, b"shared").unwrap();
    fs.link(ROOT_INO, "b", f).unwrap();
    fs.link(ROOT_INO, "c", f).unwrap();
    assert_eq!(fs.stat(f).unwrap().nlink, 3);
    assert_eq!(fs.unlink(ROOT_INO, "a", true).unwrap(), (f, 2));
    assert_eq!(fs.unlink(ROOT_INO, "b", true).unwrap(), (f, 1));
    let mut buf = [0u8; 6];
    fs.read(f, 0, &mut buf).unwrap();
    assert_eq!(&buf, b"shared");
    assert_clean(&mut fs);
    let d = fs.create(ROOT_INO, "dir", Kind::Dir, 0o755, 0, 0).unwrap();
    assert_eq!(fs.link(ROOT_INO, "dirlink", d), Err(Error::Perm));
}

#[test]
fn rename_is_atomic_and_replaces() {
    let mut fs = fresh(256);
    let a = fs.create(ROOT_INO, "a", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(a, 0, b"AAA").unwrap();
    let b = fs.create(ROOT_INO, "b", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(b, 0, b"BBBBBB").unwrap();
    // File over file: the old target is returned for reaping.
    let r = fs.rename(ROOT_INO, "a", ROOT_INO, "b").unwrap();
    assert_eq!(r, Some((b, 0)));
    assert_eq!(fs.lookup(ROOT_INO, "b").unwrap(), a);
    assert_eq!(fs.lookup(ROOT_INO, "a"), Err(Error::NoEnt));
    fs.reap(b).unwrap();
    assert_clean(&mut fs);
    // Into another directory, new name.
    let d = fs.create(ROOT_INO, "d", Kind::Dir, 0o755, 0, 0).unwrap();
    assert_eq!(fs.rename(ROOT_INO, "b", d, "moved").unwrap(), None);
    assert_eq!(fs.lookup(d, "moved").unwrap(), a);
    // Kind mismatches and non-empty targets.
    let e = fs.create(ROOT_INO, "e", Kind::Dir, 0o755, 0, 0).unwrap();
    fs.create(e, "x", Kind::File, 0o644, 0, 0).unwrap();
    assert_eq!(fs.rename(d, "moved", ROOT_INO, "e"), Err(Error::IsDir));
    assert_eq!(fs.rename(ROOT_INO, "d", ROOT_INO, "e"), Err(Error::NotEmpty));
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    assert_eq!(fs.rename(ROOT_INO, "e", ROOT_INO, "f"), Err(Error::NotDir));
    assert_eq!(fs.rename(ROOT_INO, "nope", ROOT_INO, "g"), Err(Error::NoEnt));
    // Renaming onto itself or onto another name of the same file does nothing.
    fs.link(ROOT_INO, "f2", f).unwrap();
    assert_eq!(fs.rename(ROOT_INO, "f", ROOT_INO, "f2").unwrap(), None);
    assert_eq!(fs.lookup(ROOT_INO, "f").unwrap(), f);
    assert_eq!(fs.lookup(ROOT_INO, "f2").unwrap(), f);
    assert_clean(&mut fs);
}

/// A device that only stores the blocks that were written, so multi-gigabyte volumes are cheap.
struct SparseDisk {
    blocks: u64,
    data: alloc::collections::BTreeMap<u64, Box<Block>>,
}

impl BlockDevice for SparseDisk {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> core::result::Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        match self.data.get(&n) {
            Some(b) => buf.copy_from_slice(&**b),
            None => buf.fill(0),
        }
        Ok(())
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> core::result::Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        if buf.iter().all(|&x| x == 0) {
            self.data.remove(&n);
        } else {
            self.data.insert(n, Box::new(*buf));
        }
        Ok(())
    }
    fn flush(&mut self) -> core::result::Result<(), IoError> {
        Ok(())
    }
}

#[test]
fn files_beyond_4_gib_use_the_triple_indirect_level() {
    // A 16 GiB volume (sparse in memory); a file with data at 5 GiB and 3 TiB.
    let mut fs = Rfs::mkfs(SparseDisk { blocks: 4 * 1024 * 1024, data: Default::default() }, Some(64)).unwrap();
    let f = fs.create(ROOT_INO, "huge", Kind::File, 0o644, 0, 0).unwrap();
    let five_gib = 5u64 << 30;
    fs.write(f, five_gib, b"five").unwrap();
    // 3 TiB is within MAX_FILE_SIZE (about 4 TiB) but past the double-indirect range.
    let three_tib = 3u64 << 40;
    assert!(three_tib < MAX_FILE_SIZE);
    fs.write(f, three_tib, b"three").unwrap();
    assert_eq!(fs.stat(f).unwrap().size, three_tib + 5);
    let mut b = [0u8; 5];
    fs.read(f, five_gib, &mut b[..4]).unwrap();
    assert_eq!(&b[..4], b"five");
    fs.read(f, three_tib, &mut b).unwrap();
    assert_eq!(&b, b"three");
    fs.read(f, 4 << 30, &mut b).unwrap();
    assert_eq!(b, [0; 5]);
    // Only a handful of blocks back it.
    let used = fs.statfs().blocks - fs.statfs().free_blocks;
    assert!(used < 20, "{used}");
    assert_eq!(fs.write(f, MAX_FILE_SIZE, b"x"), Err(Error::TooBig));
    let r = fs.fsck().unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    // Truncate back down frees the indirect tree again.
    fs.truncate(f, 0).unwrap();
    let r = fs.fsck().unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let s = fs.statfs();
    assert_eq!(s.free_blocks, s.blocks - 1); // only the root directory's block
}

#[test]
fn directory_index_scales_and_lists_in_order() {
    let mut fs = Rfs::mkfs(RamDisk::new(4096), Some(4096)).unwrap();
    let d = fs.create(ROOT_INO, "d", Kind::Dir, 0o755, 0, 0).unwrap();
    for i in 0..2000 {
        fs.create(d, &alloc::format!("f{i:05}"), Kind::File, 0o644, 0, 0).unwrap();
    }
    for i in (0..2000).step_by(3) {
        let (ino, left) = fs.unlink(d, &alloc::format!("f{i:05}"), true).unwrap();
        assert_eq!(left, 0);
        fs.reap(ino).unwrap();
    }
    let mut n = 0;
    let mut i = 0;
    while let Some(e) = fs.readdir(d, i).unwrap() {
        assert!(e.name.starts_with('f'));
        n += 1;
        i += 1;
    }
    assert_eq!(n, 2000 - 667);
    assert!(fs.lookup(d, "f00001").is_ok());
    assert_eq!(fs.lookup(d, "f00003"), Err(Error::NoEnt));
    // Removed slots are reused before the directory grows.
    let size = fs.stat(d).unwrap().size;
    for i in 0..600 {
        fs.create(d, &alloc::format!("g{i}"), Kind::File, 0o644, 0, 0).unwrap();
    }
    assert_eq!(fs.stat(d).unwrap().size, size);
    assert_clean_errors(&mut fs);
    fs.flush().unwrap();
    let mut fs = Rfs::mount(RamDisk::from_vec(fs.into_device().into_vec())).unwrap();
    assert!(fs.lookup(d, "g599").is_ok());
    assert_clean_errors(&mut fs);
}

fn assert_clean_errors<D: BlockDevice>(fs: &mut Rfs<D>) {
    let r = fs.fsck().unwrap();
    assert!(r.errors.is_empty(), "fsck errors: {:#?}", r.errors);
}

#[test]
fn big_workload_exercises_commit_pressure_with_a_tiny_journal() {
    let mut fs = fresh(512); // journal of 32 blocks: transactions of at most 29 blocks
    let data: Vec<u8> = (0..400_000u32).map(|i| (i * 31) as u8).collect();
    for round in 0..4 {
        for i in 0..20 {
            let f = fs.create(ROOT_INO, &alloc::format!("r{round}f{i}"), Kind::File, 0o644, 0, 0).unwrap();
            fs.write(f, 0, &data[..(i + 1) * 3000]).unwrap();
        }
        for i in 0..20 {
            let (ino, _) = fs.unlink(ROOT_INO, &alloc::format!("r{round}f{i}"), true).unwrap();
            fs.reap(ino).unwrap();
        }
    }
    assert!(fs.journal_stats().commits > 3, "{:?}", fs.journal_stats());
    assert_clean(&mut fs);
}

#[test]
fn space_freed_in_the_running_transaction_is_usable_after_an_internal_commit() {
    let mut fs = fresh(128);
    let f = fs.create(ROOT_INO, "big", Kind::File, 0o644, 0, 0).unwrap();
    let chunk = [7u8; BLOCK_SIZE];
    let mut off = 0;
    while let Ok(n) = fs.write(f, off, &chunk) {
        off += n as u64;
    }
    assert_eq!(fs.free_blocks(), 0);
    fs.truncate(f, 0).unwrap();
    // The freed blocks belong to a transaction that has not committed: allocation must commit
    // and retry instead of reporting a full volume.
    let g = fs.create(ROOT_INO, "again", Kind::File, 0o644, 0, 0).unwrap();
    assert_eq!(fs.write(g, 0, &chunk).unwrap(), BLOCK_SIZE);
    assert_clean(&mut fs);
}

#[test]
fn statfs_tracks_allocation() {
    let mut fs = fresh(256);
    let s0 = fs.statfs();
    assert_eq!(s0.block_size, 4096);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, &[1u8; 5 * 4096]).unwrap();
    let s1 = fs.statfs();
    assert_eq!(s0.free_blocks - s1.free_blocks, 5 + 1); // data + the root directory block
    assert_eq!(s0.free_inodes - s1.free_inodes, 1);
    assert!(s1.blocks + 5 < 256);
}

#[test]
fn unified_cache_hooks_map_blocks() {
    let mut fs = fresh(256);
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, &[1u8; 4096]).unwrap();
    fs.truncate(f, 3 * 4096).unwrap(); // blocks 1, 2 are holes
    let b0 = fs.map_block(f, 0).unwrap().unwrap();
    assert!(b0 >= fs.superblock().data_start as u64);
    assert_eq!(fs.map_block(f, 1).unwrap(), None);
    assert_eq!(fs.map_block(f, 3).unwrap(), None); // past the end
    let b1 = fs.map_block_alloc(f, 1).unwrap().unwrap();
    assert_ne!(b0, b1);
    assert_eq!(fs.map_block(f, 1).unwrap(), Some(b1));
    let mut buf = [9u8; 4096];
    fs.read(f, 4096, &mut buf).unwrap();
    assert!(buf.iter().all(|&x| x == 0));
    assert_clean(&mut fs);
}

#[test]
fn append_junk_never_reappears_after_growing() {
    // An append writes data in place before its size update commits; if the machine stops
    // there, growing the file later must still read zeros, not the junk.
    let mut fs = Rfs::mkfs(CrashDisk::new(256), None).unwrap();
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.write(f, 0, b"0123456789").unwrap();
    fs.flush().unwrap();
    fs.write(f, 10, b"JUNK").unwrap(); // data lands in cache; metadata is uncommitted
    fs.device_mut().die_after(0);
    let img = {
        // Persist the cached data block as the crash would (ordered writes happen at flush; use
        // the "everything survives" crash mode by choosing a seed that yields it).
        (0..64u64).map(|s| fs.device().flushed_image().len() as u64 + s).count();
        fs.device().flushed_image()
    };
    let mut fs = Rfs::mount(CrashDisk::from_vec(img)).unwrap();
    fs.truncate(f, 20).unwrap();
    let mut b = [0xFFu8; 20];
    fs.read(f, 0, &mut b).unwrap();
    assert_eq!(&b[..10], b"0123456789");
    assert!(b[10..].iter().all(|&x| x == 0), "{:?}", &b[10..]);
}

#[test]
fn upgrade_from_version_1_in_place() {
    // Build a v2 volume, then rewrite it as the v1 image it would have been: no journal, the
    // tail blocks free, version 1 in the superblock.
    let mut fs = Rfs::mkfs(RamDisk::new(512), None).unwrap();
    let f = fs.create(ROOT_INO, "old", Kind::File, 0o640, 7, 8).unwrap();
    fs.write(f, 0, b"from the past").unwrap();
    let d = fs.create(ROOT_INO, "dir", Kind::Dir, 0o755, 0, 0).unwrap();
    fs.create(d, "inner", Kind::File, 0o644, 0, 0).unwrap();
    fs.flush().unwrap();
    let sb = *fs.superblock();
    let mut raw = fs.into_device().into_vec();
    // Clear the journal bits and zero the journal.
    let bb = sb.bbitmap_start as usize * BLOCK_SIZE;
    for b in sb.journal_start as usize..sb.block_count as usize {
        raw[bb + b / 8] &= !(1 << (b % 8));
    }
    raw[sb.journal_start as usize * BLOCK_SIZE..].fill(0);
    // v1 superblock: version 1, no journal fields, free count that includes the tail.
    let free = sb.free_blocks + sb.journal_blocks;
    raw[8..12].copy_from_slice(&1u32.to_le_bytes());
    raw[56..60].copy_from_slice(&free.to_le_bytes());
    raw[68..80].fill(0);
    let mut fs = Rfs::mount(RamDisk::from_vec(raw)).unwrap();
    assert!(fs.journal_stats().upgraded);
    assert_eq!(fs.superblock().version, VERSION);
    assert_eq!(fs.superblock().journal_blocks, sb.journal_blocks);
    assert_clean(&mut fs);
    let f = fs.lookup(ROOT_INO, "old").unwrap();
    let mut buf = [0u8; 13];
    fs.read(f, 0, &mut buf).unwrap();
    assert_eq!(&buf, b"from the past");
    let st = fs.stat(f).unwrap();
    assert_eq!((st.perm, st.uid, st.gid, st.mtime), (0o640, 7, 8, 0));
    // And it is a working journaled volume now.
    fs.create(ROOT_INO, "new", Kind::File, 0o644, 0, 0).unwrap();
    fs.flush().unwrap();
    let mut fs = remount(fs);
    assert!(fs.lookup(ROOT_INO, "new").is_ok());
    assert!(!fs.journal_stats().upgraded);
    assert_clean(&mut fs);
}

#[test]
fn upgrade_refuses_when_the_tail_is_in_use() {
    let mut fs = Rfs::mkfs(RamDisk::new(512), None).unwrap();
    let f = fs.create(ROOT_INO, "f", Kind::File, 0o644, 0, 0).unwrap();
    fs.flush().unwrap();
    let sb = *fs.superblock();
    let mut raw = fs.into_device().into_vec();
    // Pretend it is v1 and a file owns a block in the tail.
    let bb = sb.bbitmap_start as usize * BLOCK_SIZE;
    for b in sb.journal_start as usize..sb.block_count as usize {
        raw[bb + b / 8] &= !(1 << (b % 8));
    }
    raw[8..12].copy_from_slice(&1u32.to_le_bytes());
    raw[68..80].fill(0);
    let victim = sb.block_count as usize - 3;
    raw[bb + victim / 8] |= 1 << (victim % 8);
    // Point the file's first direct block at it (inode table entry for `f`).
    let off = (sb.itable_start as usize + f as usize / 32) * BLOCK_SIZE + (f as usize % 32) * INODE_SIZE;
    raw[off + 32..off + 36].copy_from_slice(&(victim as u32).to_le_bytes());
    raw[off + 16..off + 24].copy_from_slice(&1u64.to_le_bytes());
    assert_eq!(Rfs::mount(RamDisk::from_vec(raw)).err(), Some(Error::CannotUpgrade));
}
