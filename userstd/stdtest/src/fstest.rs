//! Filesystem feature checks (M15): symlinks, hard links, timestamps, fsync, statfs, rename,
//! large sparse files. `run` is executed on tmpfs (`/tmp`) and on the root disk's RFS volume
//! (`/var/tmp`, when the system runs from a disk). `stress` is the workload the crash test kills
//! at random times.
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::rustos::fs::{MetadataExt, statfs, symlink};

/// Scratch directory on the root disk: `/var/tmp`, if it exists and is on another filesystem
/// than the `/tmp` tmpfs (it is not when the system runs from RAM).
pub fn disk_dir() -> Option<&'static str> {
    let (disk, tmp) = (fs::metadata("/var/tmp").ok()?, fs::metadata("/tmp").ok()?);
    (disk.is_dir() && disk.dev() != tmp.dev()).then_some("/var/tmp")
}

pub fn run() {
    check("/tmp/fst", false);
    if let Some(d) = disk_dir() {
        check(&format!("{d}/fst"), true);
    }
    println!("ok fs features");
}

fn check(root: &str, on_disk: bool) {
    let _ = fs::remove_dir_all(root);
    fs::create_dir(root).unwrap();
    let p = |n: &str| format!("{root}/{n}");

    // Timestamps: set on create, advance on write.
    fs::write(p("a"), b"hello").unwrap();
    let m0 = fs::metadata(p("a")).unwrap();
    let t0 = m0.modified().expect("mtime");
    assert!(t0 > std::time::UNIX_EPOCH, "{root}: mtime should be a real date");
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::OpenOptions::new().append(true).open(p("a")).unwrap().write_all(b" world").unwrap();
    assert!(fs::metadata(p("a")).unwrap().modified().unwrap() > t0, "{root}: mtime must advance");

    // Symlinks: relative, absolute, dangling, lstat vs stat, readlink, loops, canonicalize.
    symlink("a", p("rel")).unwrap();
    symlink(p("a"), p("abs")).unwrap();
    symlink("nothing", p("dangling")).unwrap();
    assert_eq!(fs::read_to_string(p("rel")).unwrap(), "hello world");
    assert_eq!(fs::read_to_string(p("abs")).unwrap(), "hello world");
    assert!(fs::read(p("dangling")).is_err());
    assert!(fs::symlink_metadata(p("dangling")).unwrap().file_type().is_symlink());
    assert!(!fs::metadata(p("rel")).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_link(p("rel")).unwrap().to_str(), Some("a"));
    assert_eq!(fs::symlink_metadata(p("rel")).unwrap().len(), 1);
    symlink("l2", p("l1")).unwrap();
    symlink("l1", p("l2")).unwrap();
    assert!(fs::read(p("l1")).is_err(), "symlink loop must fail");
    fs::create_dir(p("sub")).unwrap();
    symlink("../a", p("sub/up")).unwrap();
    symlink("sub", p("subl")).unwrap();
    assert_eq!(fs::read_to_string(p("subl/up")).unwrap(), "hello world");
    assert_eq!(fs::canonicalize(p("subl/up")).unwrap().to_str().unwrap(), p("a"));
    // Removing a link leaves the target alone.
    fs::remove_file(p("rel")).unwrap();
    assert!(fs::metadata(p("a")).is_ok());

    // Hard links: shared contents, link counts, survives removal of the first name.
    fs::hard_link(p("a"), p("b")).unwrap();
    assert_eq!(fs::metadata(p("a")).unwrap().nlink(), 2);
    assert_eq!(fs::metadata(p("a")).unwrap().inode(), fs::metadata(p("b")).unwrap().inode());
    fs::remove_file(p("a")).unwrap();
    assert_eq!(fs::read_to_string(p("b")).unwrap(), "hello world");
    assert_eq!(fs::metadata(p("b")).unwrap().nlink(), 1);
    assert!(fs::hard_link(p("sub"), p("sublink")).is_err(), "directories cannot be hard linked");

    // Rename: replaces atomically; the old name is gone.
    fs::write(p("c"), b"new").unwrap();
    fs::rename(p("c"), p("b")).unwrap();
    assert_eq!(fs::read_to_string(p("b")).unwrap(), "new");
    assert!(fs::metadata(p("c")).is_err());

    // fsync / fdatasync / sync_all.
    let mut f = fs::File::create(p("d")).unwrap();
    f.write_all(&[7u8; 10_000]).unwrap();
    f.sync_all().unwrap();
    f.sync_data().unwrap();
    drop(f);

    // statfs: free space shrinks when a file grows and comes back when it is removed.
    let s0 = statfs(root).unwrap();
    assert!(s0.blocks > 0 && s0.free_blocks <= s0.blocks);
    fs::write(p("big"), vec![1u8; 1 << 20]).unwrap();
    let s1 = statfs(root).unwrap();
    if on_disk {
        assert!(s1.free_blocks + 200 <= s0.free_blocks, "{root}: 1 MiB file must use space");
        fs::remove_file(p("big")).unwrap();
        let s2 = statfs(root).unwrap();
        assert!(s2.free_blocks + 8 >= s0.free_blocks, "{root}: space must come back");
    } else {
        fs::remove_file(p("big")).unwrap();
    }

    // Sparse file far beyond 4 GiB (RFS only: a tmpfs file is limited by RAM).
    if on_disk {
        let mut f = fs::OpenOptions::new().read(true).write(true).create(true).open(p("sparse")).unwrap();
        let at = (5u64 << 30) + 123;
        f.seek(SeekFrom::Start(at)).unwrap();
        f.write_all(b"far").unwrap();
        assert_eq!(f.metadata().unwrap().len(), at + 3);
        f.seek(SeekFrom::Start(at - 2)).unwrap();
        let mut b = [9u8; 5];
        f.read_exact(&mut b).unwrap();
        assert_eq!(&b, &[0, 0, b'f', b'a', b'r']);
        drop(f);
        drop(fs::OpenOptions::new().write(true).truncate(true).open(p("sparse")).unwrap()); // O_TRUNC (no ftruncate call yet)
        assert!(statfs(root).unwrap().free_blocks + 64 >= s0.free_blocks, "sparse file must not leak blocks");
    }

    // Many small files.
    for i in 0..200 {
        fs::write(p(&format!("m{i}")), format!("{i}")).unwrap();
    }
    assert_eq!(fs::read_dir(root).unwrap().count() >= 200, true);
    for i in 0..200 {
        assert_eq!(fs::read_to_string(p(&format!("m{i}"))).unwrap(), format!("{i}"));
        fs::remove_file(p(&format!("m{i}"))).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

/// Endless metadata-heavy workload for the crash test: create, link, rename, symlink, truncate
/// and delete files under `/var/tmp/stress` (on the root disk), with a periodic `sync`.
pub fn stress(secs: u64) {
    let root = "/var/tmp/stress";
    let _ = fs::create_dir_all(root);
    let start = std::time::Instant::now();
    let mut n: u64 = 1;
    let mut rng = 0x9E3779B97F4A7C15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    while start.elapsed().as_secs() < secs {
        let r = next();
        let a = format!("{root}/f{}", r % 40);
        let b = format!("{root}/f{}", (r >> 8) % 40);
        match (r >> 16) % 9 {
            0 | 1 => {
                let len = ((r >> 24) % 30_000) as usize;
                let _ = fs::write(&a, vec![(n & 0xff) as u8; len]);
            }
            2 => {
                let _ = fs::remove_file(&a);
            }
            3 => {
                let _ = fs::rename(&a, &b);
            }
            4 => {
                let _ = fs::hard_link(&a, &b);
            }
            5 => {
                let _ = fs::remove_file(&a);
                let _ = symlink(format!("f{}", (r >> 8) % 40), &a);
            }
            6 => {
                if let Ok(mut f) = fs::OpenOptions::new().write(true).truncate(true).open(&a) {
                    let _ = f.write_all(&vec![3u8; ((r >> 24) % 50_000) as usize]);
                    let _ = f.sync_all();
                }
            }
            7 => {
                let d = format!("{root}/d{}", r % 6);
                if fs::create_dir(&d).is_err() {
                    let _ = fs::remove_dir(&d);
                }
            }
            _ => {
                let _ = fs::read(&a);
            }
        }
        n += 1;
        if n % 50 == 0 {
            let _ = std::os::rustos::fs::sync();
        }
    }
    println!("fsstress: {n} ops");
}
