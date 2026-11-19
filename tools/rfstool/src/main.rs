//! Host-side tool for RFS disk images: build (`mkfs`), check (`fsck`) and inspect (`ls`, `cat`).
//!
//!   rfstool mkfs <image> <size-MiB> [--inodes N] [--populate DIR]
//!   rfstool fsck <image>
//!   rfstool ls   <image> [path]
//!   rfstool cat  <image> <path>
//!   rfstool sync <image> <DIR> [--replace PATH]... [--keep PATH]...
//!                                     copy DIR's tree into the image: directories are merged, files
//!                                     and links replaced; each `--replace` path (relative to the
//!                                     root) is deleted first, so what DIR no longer has disappears;
//!                                     a `--keep` path that the image already has is left as it is
//!                                     (state made on the machine: `etc/passwd`, ...)
//!   rfstool upgrade <image>           version 1 -> 2 (journal); a no-op on version 2
//!   rfstool info <image>              geometry, space and journal statistics
//!
//! Mounting replays a committed journal transaction (that is the recovery after a crash) and
//! upgrades version 1 volumes, so even `fsck` and `ls` write to the image in those cases.
//!
//! Add `--part` to `fsck`/`ls`/`cat`/`sync` to operate on the `rustos-root` partition of a GPT
//! disk image (as built by `cargo xtask usb`/`installer`) instead of a bare RFS image.
//!
//! `--populate` copies a host directory tree into the new filesystem (owner root, permission
//! bits taken from the host files).

use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};
use rfs::{Error, Ino, Kind, ROOT_INO, Rfs};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::exit;

struct FileDev {
    f: File,
    /// Byte offset of block 0 inside the file (non-zero for a partition).
    base: u64,
    blocks: u64,
}

static PART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl FileDev {
    fn open(path: &str) -> FileDev {
        let f = OpenOptions::new().read(true).write(true).open(path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
        let len = f.metadata().unwrap().len();
        if !PART.load(std::sync::atomic::Ordering::Relaxed) {
            return FileDev { f, base: 0, blocks: len / BLOCK_SIZE as u64 };
        }
        let mut raw = vec![0u8; gpt::PRIMARY_SECTORS * gpt::SECTOR];
        (&f).read_exact(&mut raw).unwrap_or_else(|e| die(&format!("{path}: reading partition table: {e}")));
        let entries = gpt::parse(&raw).unwrap_or_else(|e| die(&format!("{path}: bad GPT: {e:?}")));
        let p = gpt::find_type(&entries, &gpt::TYPE_RUSTOS_ROOT).unwrap_or_else(|| die(&format!("{path}: no rustos-root partition")));
        FileDev { f, base: p.first_lba * gpt::SECTOR as u64, blocks: p.sectors() * gpt::SECTOR as u64 / BLOCK_SIZE as u64 }
    }
}

impl BlockDevice for FileDev {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.f.seek(SeekFrom::Start(self.base + n * BLOCK_SIZE as u64)).map_err(|_| IoError::Device)?;
        self.f.read_exact(buf).map_err(|_| IoError::Device)
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.f.seek(SeekFrom::Start(self.base + n * BLOCK_SIZE as u64)).map_err(|_| IoError::Device)?;
        self.f.write_all(buf).map_err(|_| IoError::Device)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.f.sync_all().map_err(|_| IoError::Device)
    }
}

fn die(msg: &str) -> ! {
    eprintln!("rfstool: {msg}");
    exit(1)
}

fn ck<T>(r: Result<T, Error>, what: &str) -> T {
    r.unwrap_or_else(|e| die(&format!("{what}: {e:?}")))
}

/// File times for what this tool writes: the clock, or `SOURCE_DATE_EPOCH` (seconds) when set, so
/// images made by the build are reproducible (ADR 0015).
fn now_ns() -> u64 {
    if let Some(s) = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        return s.saturating_mul(1_000_000_000);
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

fn mount(image: &str) -> Rfs<FileDev> {
    let mut fs = ck(Rfs::mount(FileDev::open(image)), image);
    fs.set_clock(now_ns);
    fs
}

fn resolve(fs: &mut Rfs<FileDev>, path: &str) -> Ino {
    let mut ino = ROOT_INO;
    for c in path.split('/').filter(|c| !c.is_empty()) {
        ino = ck(fs.lookup(ino, c), path);
    }
    ino
}

/// Remove `name` from `dir`, with everything below it if it is a directory.
fn remove_tree(fs: &mut Rfs<FileDev>, dir: Ino, name: &str) {
    let ino = ck(fs.lookup(dir, name), name);
    if ck(fs.stat(ino), name).kind == Kind::Dir {
        while let Some(e) = ck(fs.readdir(ino, 0), name) {
            remove_tree(fs, ino, &e.name);
        }
    }
    let (ino, left) = ck(fs.unlink(dir, name, false), name);
    if left == 0 {
        ck(fs.reap(ino), name);
    }
}

/// Copy the host tree `host` into directory `dir`: directories are merged (and get the host's
/// permission bits), files and symbolic links replace whatever had their name. Everything is
/// owned by root; permission bits come from the host files.
/// Host paths `populate` leaves out (`sync --keep`).
static SKIP: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

fn populate(fs: &mut Rfs<FileDev>, dir: Ino, host: &Path) {
    let mut entries: Vec<_> = fs::read_dir(host).unwrap_or_else(|e| die(&format!("{}: {e}", host.display()))).flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if SKIP.lock().unwrap().contains(&e.path()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        let meta = fs::symlink_metadata(e.path()).unwrap();
        let perm = (meta.permissions().mode() & 0o7777) as u16;
        let existing = fs.lookup(dir, &name).ok().map(|ino| (ino, ck(fs.stat(ino), &name).kind));
        if meta.is_dir() {
            let d = match existing {
                Some((ino, Kind::Dir)) => {
                    ck(fs.set_attr(ino, Some(perm), None, None), &name);
                    ino
                }
                other => {
                    if other.is_some() {
                        remove_tree(fs, dir, &name);
                    }
                    ck(fs.create(dir, &name, Kind::Dir, perm, 0, 0), &name)
                }
            };
            populate(fs, d, &e.path());
            continue;
        }
        if existing.is_some() {
            remove_tree(fs, dir, &name);
        }
        if meta.file_type().is_symlink() {
            let target = fs::read_link(e.path()).unwrap();
            ck(fs.symlink(dir, &name, &target.to_string_lossy(), 0, 0), &name);
        } else if meta.is_file() {
            let f = ck(fs.create(dir, &name, Kind::File, perm, 0, 0), &name);
            let data = fs::read(e.path()).unwrap();
            let mut off = 0;
            while off < data.len() {
                off += ck(fs.write(f, off as u64, &data[off..]), &name);
            }
        }
    }
}

fn cmd_sync(args: &[String]) {
    let (image, dir) = match args {
        [i, d, ..] => (i, d),
        _ => die("usage: rfstool sync <image> <DIR> [--replace PATH]..."),
    };
    let mut replace = Vec::new();
    let mut keep = Vec::new();
    let mut it = args[2..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--replace" => replace.push(it.next().cloned().unwrap_or_else(|| die("--replace needs a path"))),
            "--keep" => keep.push(it.next().cloned().unwrap_or_else(|| die("--keep needs a path"))),
            other => die(&format!("unknown option {other}")),
        }
    }
    let mut fs = mount(image);
    for path in &replace {
        let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let Some((name, parents)) = comps.split_last() else { die("--replace: not the root itself") };
        let mut d = ROOT_INO;
        let mut found = true;
        for c in parents {
            match fs.lookup(d, c) {
                Ok(i) => d = i,
                Err(_) => {
                    found = false;
                    break;
                }
            }
        }
        if found && fs.lookup(d, name).is_ok() {
            remove_tree(&mut fs, d, name);
        }
    }
    for path in &keep {
        let mut d = Some(ROOT_INO);
        for c in path.split('/').filter(|c| !c.is_empty()) {
            d = d.and_then(|i| fs.lookup(i, c).ok());
        }
        if d.is_some() {
            SKIP.lock().unwrap().push(Path::new(dir).join(path));
        }
    }
    populate(&mut fs, ROOT_INO, Path::new(dir));
    ck(fs.flush(), "flush");
    let s = fs.statfs();
    println!("{image}: synced from {dir}, {} of {} blocks free", s.free_blocks, s.blocks);
}

fn cmd_mkfs(args: &[String]) {
    let (image, mib) = match args {
        [i, m, ..] => (i, m.parse::<u64>().unwrap_or_else(|_| die("size must be a number of MiB"))),
        _ => die("usage: rfstool mkfs <image> <size-MiB> [--inodes N] [--populate DIR]"),
    };
    let mut inodes = None;
    let mut pop = None;
    let mut it = args[2..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--inodes" => inodes = it.next().and_then(|v| v.parse().ok()),
            "--populate" => pop = it.next().cloned(),
            other => die(&format!("unknown option {other}")),
        }
    }
    let f = File::create(image).unwrap_or_else(|e| die(&format!("{image}: {e}")));
    f.set_len(mib * 1024 * 1024).unwrap();
    drop(f);
    let mut fs = ck(Rfs::mkfs(FileDev::open(image), inodes), "mkfs");
    fs.set_clock(now_ns);
    if let Some(dir) = pop {
        populate(&mut fs, ROOT_INO, Path::new(&dir));
    }
    ck(fs.flush(), "flush");
    let sb = *fs.superblock();
    println!(
        "{image}: {} blocks, {} inodes, {} blocks free, {} inodes free",
        sb.block_count, sb.inode_count, sb.free_blocks, sb.free_inodes
    );
}

fn cmd_fsck(args: &[String]) {
    let image = args.first().unwrap_or_else(|| die("usage: rfstool fsck <image>"));
    let mut fs = mount(image);
    let r = ck(fs.fsck(), "fsck");
    for w in &r.warnings {
        println!("warning: {w}");
    }
    for e in &r.errors {
        println!("ERROR: {e}");
    }
    println!("{image}: {} files, {} directories, {} symlinks, {} blocks used", r.files, r.dirs, r.symlinks, r.used_blocks);
    if !r.is_clean() {
        exit(1);
    }
    println!("clean");
}

fn cmd_ls(args: &[String]) {
    let image = args.first().unwrap_or_else(|| die("usage: rfstool ls <image> [path]"));
    let mut fs = mount(image);
    let dir = resolve(&mut fs, args.get(1).map_or("/", |s| s));
    let mut i = 0;
    while let Some(e) = ck(fs.readdir(dir, i), "readdir") {
        let st = ck(fs.stat(e.ino), "stat");
        let k = match st.kind {
            Kind::Dir => 'd',
            Kind::Symlink => 'l',
            Kind::File => '-',
        };
        let tail = if st.kind == Kind::Symlink { format!(" -> {}", ck(fs.readlink(e.ino), "readlink")) } else { String::new() };
        println!("{k}{:04o} {:>2} {:>5} {:>5} {:>9} {:>11} {}{tail}", st.perm, st.nlink, st.uid, st.gid, st.size, st.mtime / 1_000_000_000, e.name);
        i += 1;
    }
}

fn cmd_cat(args: &[String]) {
    let (image, path) = match args {
        [i, p] => (i, p),
        _ => die("usage: rfstool cat <image> <path>"),
    };
    let mut fs = mount(image);
    let ino = resolve(&mut fs, path);
    let mut off = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    let mut out = std::io::stdout().lock();
    loop {
        let n = ck(fs.read(ino, off, &mut buf), path);
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).unwrap();
        off += n as u64;
    }
}

fn cmd_upgrade(args: &[String]) {
    let image = args.first().unwrap_or_else(|| die("usage: rfstool upgrade <image>"));
    let fs = mount(image); // mounting upgrades a version 1 volume in place
    let st = fs.journal_stats();
    println!("{image}: version {}{}", fs.superblock().version, if st.upgraded { " (upgraded from version 1)" } else { " (already current)" });
}

fn cmd_info(args: &[String]) {
    let image = args.first().unwrap_or_else(|| die("usage: rfstool info <image>"));
    let fs = mount(image);
    let sb = *fs.superblock();
    let s = fs.statfs();
    println!("version        {}", sb.version);
    println!("block size     {}", s.block_size);
    println!("device blocks  {} ({} MiB)", sb.block_count, sb.block_count * 4096 / (1 << 20));
    println!("data blocks    {} ({} free)", s.blocks, s.free_blocks);
    println!("inodes         {} ({} free)", s.inodes, s.free_inodes);
    println!("journal        {} blocks at {}", sb.journal_blocks, sb.journal_start);
    let j = fs.journal_stats();
    println!("replayed       {} transaction(s), {} block(s) at this mount", j.replayed_txs, j.replayed_blocks);
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--part") {
        args.remove(i);
        PART.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    match args.first().map(String::as_str) {
        Some("mkfs") => cmd_mkfs(&args[1..]),
        Some("fsck") => cmd_fsck(&args[1..]),
        Some("ls") => cmd_ls(&args[1..]),
        Some("cat") => cmd_cat(&args[1..]),
        Some("sync") => cmd_sync(&args[1..]),
        Some("upgrade") => cmd_upgrade(&args[1..]),
        Some("info") => cmd_info(&args[1..]),
        _ => die("usage: rfstool <mkfs|fsck|ls|cat|sync|upgrade|info> ..."),
    }
}
