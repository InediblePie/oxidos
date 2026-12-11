//! install: copy the running rust_os system onto another disk, or into a disk image file
//! (ADR 0012: the root filesystem is the disk; an installer stick is just a rust_os system disk).
//!
//!   install                    list disks and show usage
//!   install [options] DISK     wipe DISK (e.g. disk0) and install this system on it
//!     --yes                    do not ask for confirmation
//!     --root-mib N             size of the root partition (default: the rest of the disk)
//!     --no-toolchain           leave out the development toolchain (rustc, cargo)
//!     --hostname NAME          the new machine's name
//!     --user NAME              create this user (in group `wheel`: may use sudo)
//!     --password PW            the user's password     } for unattended installs only:
//!     --root-password PW       root's password         } the text is visible in `ps`
//!   Without `--yes`, install asks for the host name, root's password and a first user.
//!   install --image FILE [options]
//!                            write a bootable disk image *file* instead (M18e: the image a
//!                            kernel built on the machine boots from)
//!     --size-mib N           image size (default: just big enough)
//!     --root-mib N           size of the root partition (default: what the system needs + 64 MiB)
//!     --kernel FILE          boot this kernel instead of /boot/kernel (one built on the machine)
//!     --toolchain            include the development toolchain (images leave it out by default)
//!
//! What is installed: the *system*, i.e. `/bin`, `/lib`, `/etc`, `/boot` and `/usr` (the
//! toolchain lives in `/usr/lib/rustos`, with links in `/usr/bin`), on a fresh root filesystem
//! with empty `/home`, `/root`, `/var/log`, `/var/tmp`, `/opt`, `/src` and the mount points
//! `/dev`, `/sys`, `/tmp`. Users' files (`/home`, `/root`, `/var`, ...) are not copied. The EFI
//! system partition is made from `/boot` (`BOOTX64.EFI`, `limine.conf`, `kernel`,
//! `initramfs.tar`). Everything is measured first: if it does not fit, install stops before it
//! writes anything.
//!
//! Files that only make sense on the installer stick stay behind (`INSTALLER_ONLY`): this
//! program, the automatic root login (`/etc/autologin`) and the stick's greeting
//! (`/etc/installer/`, whose `motd` becomes the new system's `/etc/motd`). The installed system
//! boots to a login prompt.

use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError, Partition};
use fat32::Node;
use rfs::{Kind, ROOT_INO, Rfs};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::rustos::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::exit;
use utils::msg;

const ESP_MIB: u64 = 64;
const SECTORS_PER_MIB: u64 = 2048;
const MIN_ROOT_MIB: u64 = 16;

/// The directories that make up the system; copied whole (within the root filesystem).
const SYSTEM: [&str; 5] = ["bin", "lib", "etc", "boot", "usr"];
/// Created empty on the new root: (path, permission bits).
const SKELETON: [(&str, u16); 12] = [
    ("dev", 0o755),
    ("sys", 0o755),
    ("tmp", 0o1777),
    ("run", 0o755),
    ("mnt", 0o755),
    ("home", 0o755),
    ("root", 0o700),
    ("var", 0o755),
    ("var/log", 0o755),
    ("var/tmp", 0o1777),
    ("opt", 0o755),
    ("src", 0o755),
];
/// Installer-stick files that are not copied to the new system.
const INSTALLER_ONLY: [&str; 3] = ["/bin/install", "/etc/autologin", "/etc/installer"];
/// What the stick keeps for the installed system's `/etc/motd`.
const INSTALLED_MOTD: &str = "/etc/installer/motd";

/// Where the toolchain lives (and the links to it), left out with `--no-toolchain`.
const TOOLCHAIN: &str = "/usr/lib/rustos";
const TOOLCHAIN_LINKS: [&str; 2] = ["/usr/bin/rustc", "/usr/bin/cargo"];

fn die(m: &str) -> ! {
    eprintln!("install: {m}");
    exit(1)
}

/// Whole disk as a block device (4 KiB blocks); I/O goes through `/dev/diskN`.
struct DiskDev {
    f: File,
    blocks: u64,
}

impl BlockDevice for DiskDev {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.f.seek(SeekFrom::Start(n * BLOCK_SIZE as u64)).map_err(|_| IoError::Device)?;
        self.f.read_exact(buf).map_err(|_| IoError::Device)
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.f.seek(SeekFrom::Start(n * BLOCK_SIZE as u64)).map_err(|_| IoError::Device)?;
        self.f.write_all(buf).map_err(|_| IoError::Device)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        std::os::rustos::fs::sync().map_err(|_| IoError::Device)
    }
}

fn write_at(f: &mut File, off: u64, data: &[u8]) {
    f.seek(SeekFrom::Start(off)).unwrap_or_else(|e| die(&format!("seek: {}", msg(&e))));
    f.write_all(data).unwrap_or_else(|e| die(&format!("write at byte {off}: {}", msg(&e))));
}

fn guid(f: &mut File) -> gpt::Guid {
    let mut g = [0u8; 16];
    f.read_exact(&mut g).unwrap_or_else(|e| die(&format!("/dev/random: {}", msg(&e))));
    g[7] = (g[7] & 0x0F) | 0x40;
    g[8] = (g[8] & 0x3F) | 0x80;
    g
}

fn ck<T>(r: Result<T, rfs::Error>, p: &Path) -> T {
    r.unwrap_or_else(|e| die(&format!("{}: {e:?}", p.display())))
}

fn read(p: &Path) -> Vec<u8> {
    fs::read(p).unwrap_or_else(|e| die(&format!("{}: {}", p.display(), msg(&e))))
}

/// Which entries of the running system to leave out of the copy.
struct Filter {
    /// The root filesystem's id: nothing on another filesystem (a mount point) is copied.
    root_dev: u64,
    /// The image file being written, if it lies inside the tree: (filesystem, inode).
    output: Option<(u64, u64)>,
    toolchain: bool,
    /// A disk install (not `--image`, which copies the running system as it is).
    installing: bool,
}

impl Filter {
    fn skip(&self, p: &Path, m: &Metadata) -> bool {
        if m.dev() != self.root_dev || self.output == Some((m.dev(), m.inode())) {
            return true;
        }
        if self.installing && INSTALLER_ONLY.iter().any(|x| p == Path::new(x)) {
            return true;
        }
        !self.toolchain && (p == Path::new(TOOLCHAIN) || TOOLCHAIN_LINKS.iter().any(|l| p == Path::new(l)))
    }
}

fn entries(dir: &Path) -> Vec<(String, PathBuf, Metadata)> {
    let rd = fs::read_dir(dir).unwrap_or_else(|e| die(&format!("{}: {}", dir.display(), msg(&e))));
    let mut v: Vec<_> = rd
        .flatten()
        .map(|e| {
            let p = e.path();
            let m = fs::symlink_metadata(&p).unwrap_or_else(|e| die(&format!("{}: {}", p.display(), msg(&e))));
            (e.file_name().to_string_lossy().into_owned(), p, m)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// What copying the tree `host` with `populate` takes on a new volume: `(blocks, inodes)`, a
/// slight overestimate (each file's data rounded up to blocks, one block of block pointers per
/// 1024 data blocks plus one, one block per directory per 64 entries, one block per link).
fn tree_usage(host: &Path, filter: &Filter) -> (u64, u64) {
    let (mut blocks, mut inodes, mut n) = (1u64, 1u64, 0u64);
    for (_, p, m) in entries(host) {
        if filter.skip(&p, &m) {
            continue;
        }
        n += 1;
        if m.file_type().is_symlink() {
            (blocks, inodes) = (blocks + 1, inodes + 1);
        } else if m.is_dir() {
            let (b, i) = tree_usage(&p, filter);
            (blocks, inodes) = (blocks + b, inodes + i);
        } else {
            let data = m.len().div_ceil(BLOCK_SIZE as u64);
            (blocks, inodes) = (blocks + data + data / 1024 + 1, inodes + 1);
        }
    }
    (blocks + n / 64, inodes)
}

/// Copy the tree `host` into directory `dir` of the new volume. Symbolic links stay links;
/// files are streamed (the toolchain has files of 100+ MiB).
fn populate(fs: &mut Rfs<Partition<DiskDev>>, dir: u32, host: &Path, filter: &Filter) {
    let mut buf = vec![0u8; 1 << 20];
    for (name, p, meta) in entries(host) {
        if filter.skip(&p, &meta) {
            continue;
        }
        let perm = (meta.mode() & 0o7777) as u16;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&p).unwrap_or_else(|e| die(&format!("{}: {}", p.display(), msg(&e))));
            ck(fs.symlink(dir, &name, &target.to_string_lossy(), 0, 0), &p);
        } else if meta.is_dir() {
            let d = ck(fs.create(dir, &name, Kind::Dir, perm, 0, 0), &p);
            populate(fs, d, &p, filter);
        } else if meta.is_file() {
            let f = ck(fs.create(dir, &name, Kind::File, perm, 0, 0), &p);
            let mut src = File::open(&p).unwrap_or_else(|e| die(&format!("{}: {}", p.display(), msg(&e))));
            write_stream(fs, f, &mut src, &mut buf, &p);
        }
    }
}

fn write_stream(fs: &mut Rfs<Partition<DiskDev>>, f: u32, src: &mut File, buf: &mut [u8], p: &Path) {
    let mut off = 0u64;
    loop {
        let n = src.read(buf).unwrap_or_else(|e| die(&format!("{}: {}", p.display(), msg(&e))));
        if n == 0 {
            break;
        }
        let mut done = 0;
        while done < n {
            done += ck(fs.write(f, off + done as u64, &buf[done..n]), p);
        }
        off += n as u64;
    }
}

/// The directory `path` (relative, `/`-separated) under `dir` of the new volume, created as needed.
fn mkdirs(fs: &mut Rfs<Partition<DiskDev>>, mut dir: u32, path: &str, perm: u16) -> u32 {
    for c in path.split('/').filter(|c| !c.is_empty()) {
        dir = match fs.lookup(dir, c) {
            Ok(d) => d,
            Err(_) => ck(fs.create(dir, c, Kind::Dir, perm, 0, 0), Path::new(c)),
        };
    }
    dir
}

/// How the new machine is set up: its name, root's password, a first user.
#[derive(Default)]
struct Setup {
    hostname: Option<String>,
    root_password: Option<String>,
    user: Option<String>,
    password: Option<String>,
}

/// Ask until two typed passwords agree; an empty one is allowed only if `allow_empty`.
fn ask_new_password(what: &str, allow_empty: bool) -> String {
    loop {
        let Some(p1) = utils::read_password(&format!("Password for {what}: ")) else { die("aborted, nothing was written") };
        if p1.is_empty() && !allow_empty {
            println!("The password may not be empty.");
            continue;
        }
        let Some(p2) = utils::read_password("Type it again: ") else { die("aborted, nothing was written") };
        if p1 == p2 {
            return p1;
        }
        println!("The passwords differ; try again.");
    }
}

impl Setup {
    /// Ask whatever the command line did not say.
    fn ask(&mut self) {
        println!();
        println!("Setting up the new system (Enter keeps the suggestion in brackets).");
        if self.hostname.is_none() {
            let h = utils::ask("Host name [rustos]: ").unwrap_or_default();
            self.hostname = Some(if h.is_empty() { "rustos".into() } else { h });
        }
        if self.root_password.is_none() {
            println!("Root (the administrator) can do anything. Leave the password empty for none.");
            self.root_password = Some(ask_new_password("root", true));
        }
        if self.user.is_none() {
            loop {
                let u = utils::ask("Your user name (empty: no user, only root): ").unwrap_or_default();
                if u.is_empty() {
                    break;
                }
                if accounts::valid_name(&u) && u != "root" {
                    self.user = Some(u);
                    break;
                }
                println!("Use lower-case letters, digits, '-' and '_', starting with a letter.");
            }
        }
        if let (Some(u), None) = (&self.user, &self.password) {
            self.password = Some(ask_new_password(u, false));
        }
    }

    fn check(&self) {
        if let Some(h) = &self.hostname {
            if h.is_empty() || h.len() > 63 || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
                die(&format!("'{h}' is not a valid host name"));
            }
        }
        if let Some(u) = &self.user {
            if !accounts::valid_name(u) || u == "root" {
                die(&format!("'{u}' is not a valid user name"));
            }
        }
    }
}

/// Replace (or create) the file `path` (relative to the root) of the new volume.
fn put_file(fs: &mut Rfs<Partition<DiskDev>>, path: &str, data: &[u8], perm: u16, owner: (u32, u32)) {
    let (dir_part, name) = path.rsplit_once('/').unwrap_or(("", path));
    let dir = mkdirs(fs, ROOT_INO, dir_part, 0o755);
    let f = match fs.lookup(dir, name) {
        Ok(f) => {
            ck(fs.truncate(f, 0), Path::new(path));
            f
        }
        Err(_) => ck(fs.create(dir, name, Kind::File, perm, owner.0, owner.1), Path::new(path)),
    };
    ck(fs.set_attr(f, Some(perm), Some(owner.0), Some(owner.1)), Path::new(path));
    let mut off = 0;
    while off < data.len() {
        off += ck(fs.write(f, off as u64, &data[off..]), Path::new(path));
    }
}

/// Write the machine's identity and accounts into the new volume (after the system was
/// copied, so the stick's `/etc` is the starting point).
fn configure(fs: &mut Rfs<Partition<DiskDev>>, setup: &Setup) {
    if let Ok(motd) = fs::read(INSTALLED_MOTD) {
        put_file(fs, "etc/motd", &motd, 0o644, (0, 0));
    }
    let host = setup.hostname.clone().unwrap_or_else(utils::hostname);
    put_file(fs, "etc/hostname", format!("{host}\n").as_bytes(), 0o644, (0, 0));
    put_file(fs, "etc/hosts", format!("127.0.0.1 localhost {host}\n").as_bytes(), 0o644, (0, 0));
    let mut users = utils::users();
    let mut groups = utils::groups();
    let mut shadow = accounts::parse_shadow(&fs::read_to_string(utils::SHADOW).unwrap_or_default());
    // Only root (and system accounts) come from the stick: users made there stay there.
    users.retain(|u| u.uid < accounts::FIRST_USER_ID);
    shadow.retain(|e| users.iter().any(|u| u.name == e.name));
    for g in &mut groups {
        g.members.retain(|m| users.iter().any(|u| u.name == *m));
    }
    if !groups.iter().any(|g| g.name == "wheel") {
        groups.push(accounts::Group { name: "wheel".into(), gid: 10, members: Vec::new() });
    }
    if !groups.iter().any(|g| g.name == "users") {
        groups.push(accounts::Group { name: "users".into(), gid: accounts::USERS_GID, members: Vec::new() });
    }
    let hash = |pw: &str| if pw.is_empty() { String::new() } else { utils::new_hash(pw) };
    if let Some(pw) = &setup.root_password {
        accounts::set_hash(&mut shadow, "root", &hash(pw));
    } else if !shadow.iter().any(|s| s.name == "root") {
        accounts::set_hash(&mut shadow, "root", "");
    }
    if let Some(name) = &setup.user {
        let uid = accounts::FIRST_USER_ID;
        let gid = accounts::USERS_GID;
        let home = format!("/home/{name}");
        users.push(accounts::User { name: name.clone(), uid, gid, gecos: String::new(), home: home.clone(), shell: "/bin/sh".into() });
        if let Some(w) = groups.iter_mut().find(|g| g.name == "wheel") {
            w.members.push(name.clone());
        }
        accounts::set_hash(&mut shadow, name, &setup.password.as_deref().map_or(accounts::LOCKED.to_string(), hash));
        // The home directory, from /etc/skel, owned by the user.
        let homes = mkdirs(fs, ROOT_INO, "home", 0o755);
        let h = ck(fs.create(homes, name, Kind::Dir, 0o700, uid, gid), Path::new(&home));
        for (fname, p, m) in fs::read_dir("/etc/skel").map(|_| entries(Path::new("/etc/skel"))).unwrap_or_default() {
            if m.is_file() {
                let f = ck(fs.create(h, &fname, Kind::File, (m.mode() & 0o777) as u16, uid, gid), &p);
                let data = read(&p);
                let mut off = 0;
                while off < data.len() {
                    off += ck(fs.write(f, off as u64, &data[off..]), &p);
                }
            }
        }
    }
    put_file(fs, "etc/passwd", accounts::format_passwd(&users).as_bytes(), 0o644, (0, 0));
    put_file(fs, "etc/group", accounts::format_group(&groups).as_bytes(), 0o644, (0, 0));
    put_file(fs, "etc/shadow", accounts::format_shadow(&shadow).as_bytes(), 0o600, (0, 0));
}

fn list_disks() {
    match fs::read_to_string("/sys/disks") {
        Ok(s) => print!("{s}"),
        Err(e) => die(&format!("/sys/disks: {}", msg(&e))),
    }
}

fn usage() -> ! {
    println!("usage: install [--yes] [--root-mib N] [--no-toolchain] [--hostname NAME] [--user NAME] DISK");
    println!("       install --image FILE [--size-mib N] [--root-mib N] [--kernel FILE] [--toolchain]");
    println!("Wipes DISK and installs this system (/bin /lib /etc /boot /usr) on it.");
    println!("Disks (state 'free' ones can be installed to):");
    list_disks();
    exit(2)
}

fn main() {
    let mut yes = false;
    let mut root_mib = None;
    let mut disk = None;
    let mut image: Option<String> = None;
    let mut size_mib = None;
    let mut kernel: Option<String> = None;
    // None = the default: a disk install copies the toolchain if this system has one; an image
    // (a boot image for a kernel just built) gets it only when asked for.
    let mut toolchain: Option<bool> = None;
    let mut setup = Setup::default();
    let mut args = std::env::args().skip(1);
    let num = |v: Option<String>, what: &str| -> u64 { v.and_then(|v| v.parse().ok()).unwrap_or_else(|| die(&format!("{what} needs a number"))) };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--yes" => yes = true,
            "--root-mib" => root_mib = Some(num(args.next(), "--root-mib")),
            "--size-mib" => size_mib = Some(num(args.next(), "--size-mib")),
            "--image" => image = Some(args.next().unwrap_or_else(|| die("--image needs a file name"))),
            "--kernel" => kernel = Some(args.next().unwrap_or_else(|| die("--kernel needs a file name"))),
            "--no-toolchain" => toolchain = Some(false),
            "--toolchain" => toolchain = Some(true),
            "--hostname" => setup.hostname = Some(args.next().unwrap_or_else(|| die("--hostname needs a name"))),
            "--user" => setup.user = Some(args.next().unwrap_or_else(|| die("--user needs a name"))),
            "--password" => setup.password = Some(args.next().unwrap_or_else(|| die("--password needs a value"))),
            "--root-password" => setup.root_password = Some(args.next().unwrap_or_else(|| die("--root-password needs a value"))),
            "-h" | "--help" => usage(),
            d if !d.starts_with('-') && disk.is_none() => disk = Some(d.trim_start_matches("/dev/").to_string()),
            other => die(&format!("unknown option {other}")),
        }
    }
    if image.is_none() && disk.is_none() || image.is_some() && disk.is_some() {
        usage()
    }
    setup.check();
    let is_image = image.is_some();
    let have_toolchain = Path::new(TOOLCHAIN).join("bin/rustc").exists();
    let toolchain = match toolchain {
        Some(true) if !have_toolchain => die(&format!("--toolchain: this system has no toolchain ({TOOLCHAIN}/bin/rustc)")),
        Some(t) => t,
        None => have_toolchain && !is_image,
    };

    // The boot files: the EFI system partition is made from them.
    let kernel_path = kernel.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/boot/kernel"));
    for f in ["/boot/BOOTX64.EFI", "/boot/limine.conf", "/boot/initramfs.tar"] {
        if !Path::new(f).is_file() {
            die(&format!("{f} is missing: this system has no complete /boot"));
        }
    }
    if !kernel_path.is_file() {
        die(&format!("{}: no such kernel", kernel_path.display()));
    }

    // Everything the root volume will hold, measured before anything is written.
    let root_dev = fs::metadata("/").unwrap_or_else(|e| die(&format!("/: {}", msg(&e)))).dev();
    let mut filter = Filter { root_dev, output: None, toolchain, installing: !is_image };
    if let Some(img) = &image {
        if let Ok(m) = fs::metadata(img) {
            filter.output = Some((m.dev(), m.inode()));
        }
    }
    let (mut need_blocks, mut need_inodes) = (SKELETON.len() as u64 + 2, SKELETON.len() as u64 + 2);
    for d in SYSTEM {
        let (b, i) = tree_usage(&Path::new("/").join(d), &filter);
        need_blocks += b;
        need_inodes += i;
    }
    // A replacement kernel can be bigger than the one in /boot.
    need_blocks += fs::metadata(&kernel_path).map_or(0, |m| m.len().div_ceil(BLOCK_SIZE as u64));
    // The smallest root partition (MiB) whose fresh volume holds that, with 10% to spare.
    let fits = |mib: u64| -> bool {
        let blocks = mib * 1024 * 1024 / BLOCK_SIZE as u64;
        let inodes = (blocks / 16).clamp(1024, 262_144) as u32;
        rfs::mkfs_capacity(blocks, Some(inodes)).is_some_and(|(b, i)| b >= need_blocks + need_blocks / 10 && i as u64 >= need_inodes + need_inodes / 10)
    };
    let need_mib = (MIN_ROOT_MIB..).find(|&m| fits(m)).unwrap();

    // (name shown to the user, path to open, bus, model, size shown)
    let (disk, path, bus, size_mib_shown, model) = match &image {
        Some(img) => {
            let root = root_mib.unwrap_or(need_mib + 64).max(MIN_ROOT_MIB);
            let total = size_mib.unwrap_or(1 + ESP_MIB + root + 1);
            let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(img).unwrap_or_else(|e| die(&format!("{img}: {}", msg(&e))));
            if f.set_len(total * 1024 * 1024).is_err() {
                let mut f = &f;
                f.seek(SeekFrom::Start(total * 1024 * 1024 - 1)).and_then(|_| f.write_all(&[0])).unwrap_or_else(|e| die(&format!("{img}: cannot size the image: {}", msg(&e))));
            }
            if let Ok(m) = f.metadata() {
                filter.output = Some((m.dev(), m.inode()));
            }
            (img.clone(), img.clone(), "file".to_string(), total.to_string(), String::new())
        }
        None => {
            let disk = disk.unwrap();
            let path = format!("/dev/{disk}");
            let table = fs::read_to_string("/sys/disks").unwrap_or_default();
            let Some(row) = table.lines().skip(1).find(|l| l.split(' ').next() == Some(disk.as_str())) else {
                die(&format!("no such disk: {disk} (run `install` to list them)"));
            };
            let mut cols = row.splitn(5, ' ');
            let (_, bus, size_mib, state, model) = (cols.next(), cols.next().unwrap_or("?"), cols.next().unwrap_or("0"), cols.next().unwrap_or("?"), cols.next().unwrap_or(""));
            if state != "free" {
                die(&format!("{disk} is in use ({state}): it is the disk the system runs from"));
            }
            (disk.clone(), path, bus.to_string(), size_mib.to_string(), model.to_string())
        }
    };

    let mut f = OpenOptions::new().read(true).write(true).open(&path).unwrap_or_else(|e| die(&format!("{path}: {} (run as root)", msg(&e))));
    let bytes = f.metadata().unwrap().len();
    let total = bytes / 512;
    let total_mib = bytes / (1024 * 1024);
    let usable_mib = (gpt::last_usable_lba(total) + 1) / SECTORS_PER_MIB;
    if usable_mib < 1 + ESP_MIB + MIN_ROOT_MIB {
        die(&format!("{disk} is too small ({total_mib} MiB); need at least {} MiB", 1 + ESP_MIB + MIN_ROOT_MIB));
    }
    let esp_first = SECTORS_PER_MIB;
    let esp_sectors = ESP_MIB * SECTORS_PER_MIB;
    let root_first = esp_first + esp_sectors;
    let fit_mib = usable_mib - 1 - ESP_MIB;
    let root_mib = root_mib.unwrap_or(fit_mib).clamp(MIN_ROOT_MIB, fit_mib);
    let root_last = root_first + root_mib * SECTORS_PER_MIB - 1;
    if !fits(root_mib) {
        let hint = if toolchain { " (or install without the toolchain: --no-toolchain)" } else { "" };
        die(&format!("{disk}: the root partition would be {root_mib} MiB, but the system needs about {need_mib} MiB{hint}; nothing was installed"));
    }

    println!("Target : {disk} ({bus}, {model}, {size_mib_shown} MiB)");
    println!(
        "Layout : {ESP_MIB} MiB EFI system partition + {root_mib} MiB rustos-root ({} MiB of the disk stays unused)",
        fit_mib - root_mib
    );
    println!("System : about {need_mib} MiB{}", if toolchain { ", with the toolchain (rustc, cargo)" } else { "" });
    println!("ALL DATA ON {disk} WILL BE ERASED.");
    if !yes && !is_image {
        print!("Type 'erase' to continue: ");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        if line.trim() != "erase" {
            die("aborted, nothing was written");
        }
        setup.ask();
    }

    // 1. Read the boot files before touching the disk.
    println!("[1/6] reading the boot files (/boot)");
    let mut tree = Node::dir();
    tree.insert("EFI/BOOT/BOOTX64.EFI", read(Path::new("/boot/BOOTX64.EFI")));
    tree.insert("limine.conf", read(Path::new("/boot/limine.conf")));
    tree.insert("boot/kernel", read(&kernel_path));
    tree.insert("boot/initramfs.tar", read(Path::new("/boot/initramfs.tar")));
    let mut rnd = File::open("/dev/random").unwrap_or_else(|e| die(&format!("/dev/random: {}", msg(&e))));
    let vol_id = u32::from_le_bytes(guid(&mut rnd)[..4].try_into().unwrap()) | 0x1000_0000;
    let esp = fat32::build(esp_sectors as u32, esp_first as u32, "RUSTOSESP", vol_id, &tree).unwrap_or_else(|e| die(&e));
    drop(tree);

    // 2. Destroy old partition tables first, so a failed install never looks bootable.
    println!("[2/6] wiping old partition tables");
    let zeros = vec![0u8; 1 << 20];
    write_at(&mut f, 0, &zeros);
    write_at(&mut f, (total_mib - 1) * 1024 * 1024, &zeros);
    let tail = bytes - total_mib * 1024 * 1024;
    if tail > 0 {
        write_at(&mut f, total_mib * 1024 * 1024, &zeros[..tail as usize]);
    }

    // 3. EFI system partition.
    println!("[3/6] writing the EFI system partition ({ESP_MIB} MiB)");
    for (i, chunk) in esp.chunks(1 << 20).enumerate() {
        write_at(&mut f, esp_first * 512 + (i as u64) * (1 << 20), chunk);
    }
    std::os::rustos::fs::sync().unwrap_or_else(|e| die(&format!("sync: {}", msg(&e))));
    println!("      verifying");
    let mut back = vec![0u8; 1 << 20];
    for (i, chunk) in esp.chunks(1 << 20).enumerate() {
        f.seek(SeekFrom::Start(esp_first * 512 + (i as u64) * (1 << 20))).unwrap();
        f.read_exact(&mut back[..chunk.len()]).unwrap_or_else(|e| die(&format!("verify read: {}", msg(&e))));
        if &back[..chunk.len()] != chunk {
            die("verification failed: the disk returned different data than was written");
        }
    }
    drop(esp);

    // 4. Root volume.
    println!("[4/6] formatting the root partition ({root_mib} MiB)");
    drop(f);
    let whole = DiskDev { f: OpenOptions::new().read(true).write(true).open(&path).unwrap(), blocks: bytes / BLOCK_SIZE as u64 };
    let per_block = (BLOCK_SIZE / 512) as u64;
    let part = Partition::new(whole, root_first / per_block, (root_last + 1 - root_first) / per_block).unwrap_or_else(|| die("partition out of range"));
    let blocks = (root_last + 1 - root_first) / per_block;
    let inodes = (blocks / 16).clamp(1024, 262_144) as u32;
    let mut vol = Rfs::mkfs(part, Some(inodes)).unwrap_or_else(|e| die(&format!("mkfs: {e:?}")));

    // 5. The system, then the empty skeleton.
    println!("[5/6] copying the system (/{}){}", SYSTEM.join(" /"), if toolchain { ", with the toolchain" } else { "" });
    for d in SYSTEM {
        let host = Path::new("/").join(d);
        let Ok(m) = fs::symlink_metadata(&host) else { continue };
        let ino = ck(vol.create(ROOT_INO, d, Kind::Dir, (m.mode() & 0o7777) as u16, 0, 0), &host);
        populate(&mut vol, ino, &host, &filter);
    }
    if kernel_path != Path::new("/boot/kernel") {
        let boot = ck(vol.lookup(ROOT_INO, "boot"), Path::new("/boot"));
        let k = ck(vol.lookup(boot, "kernel"), Path::new("/boot/kernel"));
        ck(vol.truncate(k, 0), &kernel_path);
        let mut src = File::open(&kernel_path).unwrap_or_else(|e| die(&format!("{}: {}", kernel_path.display(), msg(&e))));
        write_stream(&mut vol, k, &mut src, &mut vec![0u8; 1 << 20], &kernel_path);
    }
    for (d, perm) in SKELETON {
        let ino = mkdirs(&mut vol, ROOT_INO, d, perm);
        ck(vol.set_attr(ino, Some(perm), None, None), Path::new(d));
    }
    if !is_image {
        configure(&mut vol, &setup);
    }
    vol.flush().unwrap_or_else(|e| die(&format!("flush: {e:?}")));
    drop(vol);

    // 6. Partition table last.
    println!("[6/6] writing the partition table");
    let parts = [
        gpt::Entry { type_guid: gpt::TYPE_ESP, unique_guid: guid(&mut rnd), first_lba: esp_first, last_lba: esp_first + esp_sectors - 1, name: "EFI System".into() },
        gpt::Entry { type_guid: gpt::TYPE_RUSTOS_ROOT, unique_guid: guid(&mut rnd), first_lba: root_first, last_lba: root_last, name: "rustos-root".into() },
    ];
    let tables = gpt::build(total, &guid(&mut rnd), &parts);
    let mut f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    write_at(&mut f, (total - gpt::ENTRY_SECTORS - 1) * 512, &tables.backup);
    write_at(&mut f, 0, &tables.primary);
    drop(f);
    std::os::rustos::fs::sync().unwrap_or_else(|e| die(&format!("sync: {}", msg(&e))));

    println!();
    if is_image {
        println!("Wrote the boot image {disk} ({size_mib_shown} MiB).");
        return;
    }
    println!("Installed. Remove the USB stick and run `reboot`.");
    match &setup.user {
        Some(u) => println!("Log in as {u} (use sudo for administration) or as root."),
        None => println!("Log in as root{}.", if setup.root_password.as_deref().unwrap_or("").is_empty() { " (no password)" } else { "" }),
    }
    println!("If the machine does not boot from {disk}, pick it in the firmware boot menu (UEFI mode, Secure Boot off).");
}
