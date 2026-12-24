//! Virtual-memory checks: lazy allocation, zero page / copy-on-write, unmap and address reuse,
//! `mprotect`, file mappings (private and shared) on tmpfs and rfs, limits, stack growth, and a
//! multi-threaded map/touch/unmap stress loop. Also the child modes used for crash/OOM tests.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::rustos::mem::*;
use std::ptr::{read_volatile, write_volatile};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const PAGE: usize = 4096;
const RW: u32 = PROT_READ | PROT_WRITE;

fn kv(path: &str, key: &str) -> u64 {
    let text = fs::read_to_string(path).unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix(key).and_then(|r| r.trim().parse().ok()))
        .unwrap_or_else(|| panic!("{key} missing in {path}"))
}

fn free_kib() -> u64 {
    kv("/sys/mem", "free_kib")
}

/// (resident KiB, mapped KiB) of this process.
fn mine() -> (u64, u64) {
    let pid = std::process::id().to_string();
    let text = fs::read_to_string("/sys/memprocs").unwrap();
    let row = text.lines().skip(1).find(|l| l.split(' ').next() == Some(&pid)).expect("own row in /sys/memprocs");
    let mut f = row.split(' ').skip(1);
    (f.next().unwrap().parse().unwrap(), f.next().unwrap().parse().unwrap())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn pat(i: usize) -> u8 {
    (i * 7 + i / PAGE) as u8
}

// --- child modes (each is expected to be killed by the kernel) ---------------------------------

/// Returns true if `mode` was a child mode (and it did its thing).
pub fn child(mode: &str) -> bool {
    match mode {
        "crash-ro" => {
            let p = map(PAGE, RW).unwrap();
            // SAFETY: deliberately violating the protection after the check below.
            unsafe {
                write_volatile(p, 1);
                protect(p, PAGE, PROT_READ).unwrap();
                write_volatile(p, 2); // must kill us
            }
        }
        "crash-none" => {
            let p = map(PAGE, RW).unwrap();
            // SAFETY: as above.
            unsafe {
                write_volatile(p, 1);
                protect(p, PAGE, 0).unwrap();
                read_volatile(p); // must kill us
            }
        }
        "crash-unmapped" => {
            let p = map(2 * PAGE, RW).unwrap();
            // SAFETY: as above.
            unsafe {
                write_volatile(p.add(PAGE), 1);
                unmap(p, PAGE).unwrap();
                read_volatile(p.add(PAGE)); // still mapped: fine
                read_volatile(p); // unmapped: must kill us
            }
        }
        "crash-bus" => {
            fs::write("/tmp/bus-test", vec![1u8; PAGE + 10]).unwrap();
            let f = File::open("/tmp/bus-test").unwrap();
            // SAFETY: the second page past the end is touched on purpose.
            unsafe {
                let p = map_file(&f, 0, 4 * PAGE, PROT_READ, false).unwrap();
                assert_eq!(read_volatile(p.add(PAGE)), 1);
                read_volatile(p.add(3 * PAGE)); // beyond EOF: must kill us
            }
        }
        "mmap-exit" => {
            // Store through a shared mapping and exit without msync/unmap: the kernel must write
            // the page back when the process goes away.
            let path = std::env::args().nth(2).unwrap();
            let f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            // SAFETY: the file is at least one page long.
            unsafe {
                let p = map_file(&f, 0, PAGE, RW, true).unwrap();
                for i in 0..16 {
                    write_volatile(p.add(100 + i), 0xC0 + i as u8);
                }
            }
            return true;
        }
        "print-limit" => {
            println!("limit {}", memory_limit());
            return true;
        }
        "oom-volunteer" => {
            // Offer to go first, hold much less than the hog will, and wait to be killed.
            std::fs::write("/dev/oom", "first").unwrap();
            assert_eq!(std::fs::read_to_string("/dev/oom").unwrap(), "first\n");
            let held = 64 << 20;
            let p = map(held, RW).unwrap();
            for i in (0..held).step_by(PAGE) {
                // SAFETY: inside the mapping.
                unsafe { write_volatile(p.add(i), 1) };
            }
            println!("ready");
            std::thread::sleep(std::time::Duration::from_secs(600));
            return true;
        }
        "hold" => {
            // By hand: put the machine under memory pressure (`HOLD_MIB`) until killed.
            let mib = std::env::var("HOLD_MIB").unwrap().parse::<usize>().unwrap();
            // In pieces: one `map` call gives at most 4 GiB.
            for _ in 0..mib / 256 {
                let p = map(256 << 20, RW).unwrap();
                for i in (0..256 << 20).step_by(PAGE) {
                    // SAFETY: inside the mapping.
                    unsafe { write_volatile(p.add(i), 1) };
                }
            }
            println!("holding {} MiB", mib / 256 * 256);
            std::thread::sleep(std::time::Duration::from_secs(600));
            return true;
        }
        "oom" => {
            // Touch twice the machine's memory in 256 MiB chunks; the kernel must kill us first.
            let total = kv("/sys/mem", "total_kib") as usize * 1024;
            let chunk = 256 << 20;
            for _ in 0..(2 * total).div_ceil(chunk) {
                let p = map(chunk, RW).unwrap();
                for i in (0..chunk).step_by(PAGE) {
                    // SAFETY: inside the mapping.
                    unsafe { write_volatile(p.add(i), 1) };
                }
            }
            println!("oom child survived?!");
            return true;
        }
        _ => return false,
    }
    println!("child {mode} was not killed?!");
    true
}

// --- checks -----------------------------------------------------------------------------------

fn lazy_zero_cow() {
    let (free0, (rss0, _)) = (free_kib(), mine());
    let len = 64 << 20;
    let p = map(len, RW).unwrap();
    let pages = len / PAGE;
    assert!(free0.saturating_sub(free_kib()) < 64, "map must not allocate pages");
    // SAFETY: all accesses are inside the mapping.
    unsafe {
        for i in 0..pages {
            assert_eq!(read_volatile(p.add(i * PAGE)), 0);
        }
    }
    // Reading maps the shared zero page: only page tables are used.
    let used = free0.saturating_sub(free_kib());
    assert!(used < 512, "reads of untouched memory used {used} KiB");
    assert_eq!(mine().0, rss0, "zero-page mappings must not count as resident");
    // SAFETY: inside the mapping.
    unsafe {
        for i in 0..pages {
            write_volatile(p.add(i * PAGE), 1);
        }
    }
    // Background cache write-back/shrinking may move free memory by a little either way.
    let used = free0 as i64 - free_kib() as i64;
    assert!((64 * 1024 - 8192..64 * 1024 + 8192).contains(&used), "writes used {used} KiB");
    assert_eq!(mine().0 - rss0, (len / 1024) as u64);
    // SAFETY: nothing uses the mapping afterwards.
    unsafe { unmap(p, len).unwrap() };
    assert!(free_kib() + 512 > free0, "unmap did not return the memory");
    assert_eq!(mine().0, rss0);
    // The address space is reused.
    let q = map(len, RW).unwrap();
    assert_eq!(q, p, "first fit must reuse the freed range");
    // SAFETY: as above.
    unsafe { unmap(q, len).unwrap() };
}

fn holes_and_hints() {
    let p = map(8 * PAGE, RW).unwrap();
    // SAFETY: inside the mapping / on ranges we own.
    unsafe {
        for i in 0..8 {
            write_volatile(p.add(i * PAGE), i as u8 + 1);
        }
        unmap(p.add(2 * PAGE), 2 * PAGE).unwrap();
        assert_eq!(read_volatile(p.add(PAGE)), 2);
        assert_eq!(read_volatile(p.add(4 * PAGE)), 5);
        // Unmapping an already-unmapped range is fine; protecting it is an error.
        unmap(p.add(2 * PAGE), PAGE).unwrap();
        assert!(protect(p.add(PAGE), 4 * PAGE, PROT_READ).is_err());
        let h = map_at(p.add(2 * PAGE), 2 * PAGE, RW).unwrap();
        assert_eq!(h, p.add(2 * PAGE));
        assert_eq!(read_volatile(h), 0, "reused pages are zero");
        // A hint that is taken is ignored.
        let other = map_at(p, PAGE, RW).unwrap();
        assert_ne!(other, p);
        unmap(other, PAGE).unwrap();
        // mprotect splits and merges areas.
        protect(p.add(PAGE), 2 * PAGE, PROT_READ).unwrap();
        assert_eq!(read_volatile(p.add(PAGE)), 2);
        write_volatile(p.add(3 * PAGE), 9);
        protect(p.add(PAGE), 2 * PAGE, RW).unwrap();
        write_volatile(p.add(PAGE), 42);
        assert_eq!(read_volatile(p.add(PAGE)), 42);
        unmap(p, 8 * PAGE).unwrap();
    }
    assert!(map(0, RW).is_err());
}

fn file_mappings(dir: &str) {
    let path = format!("{dir}/mmap-test");
    let len = 3 * PAGE + 100;
    let data: Vec<u8> = (0..len).map(pat).collect();
    fs::write(&path, &data).unwrap();
    let f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    // SAFETY: all pointers stay inside their mappings; the files are ours.
    unsafe {
        // Private mapping: contents match, stores stay private, untouched pages follow the file.
        let p = map_file(&f, 0, 4 * PAGE, RW, false).unwrap();
        for i in 0..len {
            assert_eq!(read_volatile(p.add(i)), pat(i), "private read at {i}");
        }
        assert_eq!(read_volatile(p.add(len)), 0, "bytes past EOF read as zero");
        write_volatile(p, 0xAA); // page 0 becomes a private copy
        assert_eq!(fs::read(&path).unwrap()[0], pat(0), "private store leaked into the file");
        (&f).seek(SeekFrom::Start(0)).unwrap();
        (&f).write_all(&[0x11]).unwrap();
        assert_eq!(read_volatile(p), 0xAA, "a copied page no longer follows the file");
        (&f).seek(SeekFrom::Start(PAGE as u64 + 5)).unwrap();
        (&f).write_all(&[0x55]).unwrap();
        assert_eq!(read_volatile(p.add(PAGE + 5)), 0x55, "an unmodified private page follows the file");

        // Shared mappings: both see each other's stores and so does read().
        let a = map_file(&f, 0, 4 * PAGE, RW, true).unwrap();
        let b = map_file(&f, PAGE as u64, 2 * PAGE, RW, true).unwrap();
        write_volatile(a.add(PAGE + 7), 0x77);
        assert_eq!(read_volatile(b.add(7)), 0x77, "second mapping must see the store");
        assert_eq!(fs::read(&path).unwrap()[PAGE + 7], 0x77, "read() must see shared stores");
        write_volatile(b.add(PAGE + 9), 0x66);
        msync(a, 4 * PAGE).unwrap();
        // Stores past EOF in the last page are not written to the file.
        write_volatile(a.add(len + 3), 0x99);
        unmap(a, 4 * PAGE).unwrap();
        unmap(b, 2 * PAGE).unwrap();
        let after = fs::read(&path).unwrap();
        assert_eq!(after.len(), len, "mapping must not grow the file");
        assert_eq!(after[2 * PAGE + 9], 0x66);
        assert_eq!(after[PAGE + 5], 0x55);
        assert_eq!(after[0], 0x11);
        assert_eq!(read_volatile(p.add(PAGE + 7)), 0x77, "private page follows shared stores");
        unmap(p, 4 * PAGE).unwrap();

        // Write access needs a writable handle; protections cannot exceed the mapping's.
        let ro = File::open(&path).unwrap();
        assert!(map_file(&ro, 0, PAGE, RW, true).is_err());
        let m = map_file(&ro, 0, PAGE, PROT_READ, true).unwrap();
        assert!(protect(m, PAGE, RW).is_err());
        let pm = map_file(&ro, 0, PAGE, RW, false).unwrap(); // private+write is fine
        write_volatile(pm, 3);
        assert_eq!(fs::read(&path).unwrap()[0], 0x11);
        unmap(m, PAGE).unwrap();
        unmap(pm, PAGE).unwrap();
        assert!(map_file(&f, 1, PAGE, RW, true).is_err(), "offset must be aligned");

        // Exit-time writeback: a shared mapping that is never unmapped explicitly is tested by
        // the persistence check in the kernel selftests (the file is written by a child).
    }
    fs::remove_file(&path).unwrap();
    println!("ok mmap {dir}");
}

fn exit_writeback(dir: &str) {
    let path = format!("{dir}/mmap-exit-test");
    fs::write(&path, vec![0u8; 2 * PAGE]).unwrap();
    let out = std::process::Command::new("/bin/stdtest").arg("mmap-exit").arg(&path).output().unwrap();
    assert!(out.status.success());
    let data = fs::read(&path).unwrap();
    assert_eq!(data.len(), 2 * PAGE);
    assert!((0..16).all(|i| data[100 + i] == 0xC0 + i as u8), "shared stores were lost at process exit");
    fs::remove_file(&path).unwrap();
}

fn limits() {
    let (_, vm) = mine();
    let old = set_memory_limit(vm * 1024 + (16 << 20)).unwrap();
    assert_eq!(old, 1 << 62);
    assert!(map(32 << 20, RW).is_err(), "mapping over the limit must fail");
    let ok = map(8 << 20, RW).unwrap();
    let out = std::process::Command::new("/bin/stdtest").arg("print-limit").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text.trim(), format!("limit {}", memory_limit()), "children inherit the limit");
    // SAFETY: we own the mapping.
    unsafe { unmap(ok, 8 << 20).unwrap() };
    set_memory_limit(1 << 62).unwrap();
    assert!(map(32 << 20, RW).is_ok());
}

fn deep(n: usize) -> usize {
    let buf = [n as u8; 1024];
    let r = if n == 0 { 0 } else { deep(n - 1) };
    r + std::hint::black_box(buf)[n % 1024] as usize
}

/// `threads` workers map/touch/verify/unmap for `secs` seconds; memory must come back.
pub fn stress(threads: usize, secs: u64) {
    let (free0, (rss0, _)) = (free_kib(), mine());
    let stop = &AtomicBool::new(false);
    let ops = &AtomicU64::new(0);
    std::thread::scope(|s| {
        for t in 0..threads {
            s.spawn(move || {
                let mut rng = Rng(0x9E3779B97F4A7C15 ^ (t as u64 + 1) * 0x1234567);
                let mut live: Vec<(*mut u8, usize, u8)> = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let r = rng.next();
                    if live.len() < 16 && r % 3 != 0 {
                        let pages = 1 + (rng.next() % 96) as usize;
                        let tag = (r >> 8) as u8;
                        let p = map(pages * PAGE, RW).unwrap();
                        // SAFETY: inside the mapping.
                        unsafe {
                            for i in (0..pages).step_by(1 + (rng.next() % 3) as usize) {
                                write_volatile(p.add(i * PAGE), tag);
                                write_volatile(p.add(i * PAGE + PAGE - 1), tag ^ i as u8);
                            }
                        }
                        live.push((p, pages, tag));
                    } else if !live.is_empty() {
                        let k = (rng.next() % live.len() as u64) as usize;
                        let (p, pages, tag) = live.swap_remove(k);
                        // SAFETY: the mapping is ours; verify untouched-or-tagged contents.
                        unsafe {
                            for i in 0..pages {
                                let v = read_volatile(p.add(i * PAGE));
                                assert!(v == tag || v == 0, "corrupt page {i}: {v} != {tag}");
                            }
                            if pages > 2 && rng.next() % 2 == 0 {
                                // Punch a hole, then free the rest.
                                unmap(p.add(PAGE), PAGE).unwrap();
                                unmap(p, PAGE).unwrap();
                                unmap(p.add(2 * PAGE), (pages - 2) * PAGE).unwrap();
                            } else {
                                unmap(p, pages * PAGE).unwrap();
                            }
                        }
                    }
                    ops.fetch_add(1, Ordering::Relaxed);
                }
                for (p, pages, _) in live {
                    // SAFETY: ours.
                    unsafe { unmap(p, pages * PAGE).unwrap() };
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
    });
    let (free1, (rss1, _)) = (free_kib(), mine());
    println!("stress: {} operations on {threads} threads in {secs}s", ops.load(Ordering::Relaxed));
    // The std allocator and thread bookkeeping may keep a little; a leak per operation would be
    // many megabytes.
    assert!(rss1.abs_diff(rss0) < 1024, "resident pages leaked: {rss0} -> {rss1} KiB");
    assert!(free0.abs_diff(free1) < 2048, "free memory drifted: {free0} -> {free1} KiB");
}

pub fn run() {
    lazy_zero_cow();
    println!("ok vm-lazy-zero-cow");
    holes_and_hints();
    println!("ok vm-holes-hints-mprotect");
    let dirs: Vec<&str> = ["/tmp"].into_iter().chain(crate::fstest::disk_dir()).collect();
    for dir in &dirs {
        file_mappings(dir);
    }
    for dir in &dirs {
        exit_writeback(dir);
    }
    println!("ok vm-exit-writeback");
    limits();
    println!("ok vm-limits");
    // The stack grows beyond the part that was mapped up front (128 KiB): 3 MiB deep.
    assert!(deep(3000) > 0);
    println!("ok vm-stack-growth");
    // Crash children: each must die with SIGSEGV (139) or SIGBUS (135).
    for (mode, status) in [("crash-ro", 139), ("crash-none", 139), ("crash-unmapped", 139), ("crash-bus", 135)] {
        let out = std::process::Command::new("/bin/stdtest").arg(mode).output().unwrap();
        assert_eq!(out.status.code(), Some(status), "{mode}: {}", String::from_utf8_lossy(&out.stdout));
    }
    println!("ok vm-protection-faults");
    stress(4, 2);
    println!("ok vm-stress");
}
