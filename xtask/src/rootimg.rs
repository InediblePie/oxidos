//! The root filesystem (ADR 0012): one staged tree that every disk xtask builds is made from.
//!
//! ```text
//! /bin /lib            programs and shared libraries (the same files as the initramfs)
//! /etc                 rootfs/etc
//! /boot                BOOTX64.EFI limine.conf kernel initramfs.tar (what the ESP is made from)
//! /usr/lib/rustos      the toolchain, with /usr/bin/{rustc,cargo} links (when included)
//! /home /root /var/lib /var/log /var/tmp /opt /src     empty
//! /dev /sys /tmp       mount points
//! ```
//!
//! `disk` makes a fresh whole-disk RFS image from it (`cargo xtask test` and the on-target
//! tests), `dev_disk` keeps the persistent `target/root.img` of `run`/`start` up to date, and
//! `usb::build_from` puts it in the `rustos-root` partition of a GPT image (USB and installer
//! sticks). Extra files for on-target tests go to root's home: `RUSTOS_DISK_BINS="name=path ..."`
//! (files) and `RUSTOS_DISK_TREES="dest=srcdir ..."` (source trees without `target/`, `.git`) land
//! in `/root/<name>`.
//!
//! The toolchain: `RUSTOS_TOOLCHAIN=1` includes it, `RUSTOS_TOOLCHAIN=0` leaves it out; without
//! the variable each command has its own default (`toolchain_wanted`): installer images include
//! it, test and development disks do not.

use super::*;
use std::os::unix::fs::PermissionsExt;

/// Mount points and empty directories every root has: (path, mode).
const SKELETON: &[(&str, u32)] = &[
    ("dev", 0o755),
    ("sys", 0o755),
    ("tmp", 0o1777),
    ("run", 0o755),
    ("home", 0o755),
    ("root", 0o700),
    ("usr/bin", 0o755),
    ("usr/lib", 0o755),
    ("var/lib", 0o700),
    ("var/log", 0o755),
    ("var/tmp", 0o1777),
    ("opt", 0o755),
    ("src", 0o755),
];

/// Files of `rootfs/etc` that the machine changes itself (users, passwords, its name, which services start): a
/// refresh of the development disk does not overwrite them once they exist.
const KEEP_ON_SYNC: &[&str] = &["etc/passwd", "etc/group", "etc/shadow", "etc/hostname", "etc/autologin", "etc/service.d/enabled"];

/// Should this image carry the toolchain? `RUSTOS_TOOLCHAIN` decides (`0`/`no`/`off` = no,
/// anything else = yes), otherwise `default`.
pub fn toolchain_wanted(default: bool) -> bool {
    match env::var("RUSTOS_TOOLCHAIN") {
        Ok(v) => !matches!(v.trim(), "0" | "no" | "off" | "false" | ""),
        Err(_) => default,
    }
}

/// Fail early, with what to do, when the toolchain is wanted but rustc or cargo was not built.
pub fn require_compilers(what: &str) {
    let missing: Vec<&str> = [("rustc (tools/rustc/build.sh)", toolchain::rustc_bin()), ("cargo (tools/rustc/build-cargo.sh)", toolchain::cargo_bin())]
        .into_iter()
        .filter(|(_, b)| b.is_none())
        .map(|(n, _)| n)
        .collect();
    if !missing.is_empty() {
        die(&format!(
            "{what} includes the development toolchain by default, but {} for rust_os {} not been built yet.\n\
             Build {} (docs/SELFHOST.md), or leave the toolchain out with RUSTOS_TOOLCHAIN=0.",
            missing.join(" and "),
            if missing.len() == 1 { "has" } else { "have" },
            if missing.len() == 1 { "it" } else { "them" },
        ));
    }
    toolchain::check_built_against_current_std("rustc", &toolchain::rustc_bin().unwrap());
    toolchain::check_built_against_current_std("cargo", &toolchain::cargo_bin().unwrap());
}

/// Size of a tree in bytes (files only; links and directories count a block each).
pub fn tree_bytes(p: &Path) -> u64 {
    fs::read_dir(p).map_or(0, |rd| {
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => 4096 + tree_bytes(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len().div_ceil(4096) * 4096),
                _ => 4096,
            })
            .sum()
    })
}

/// Where the built browser and its license texts are (`RUSTOS_WEBKIT_DIR`: the dev container).
pub fn webkit_dir() -> PathBuf {
    env::var_os("RUSTOS_WEBKIT_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target/webkit"))
}

/// Add the web browser (`tools/webkit/build.sh`, docs/BROWSER.md) to a staged root as
/// `/bin/browser`, if it has been built. `RUSTOS_BROWSER=0` leaves it out.
pub fn install_browser(stage: &Path) {
    let built = webkit_dir().join("browser");
    if env::var("RUSTOS_BROWSER").is_ok_and(|v| matches!(v.trim(), "0" | "no" | "off" | "false" | "")) || !built.exists() {
        return;
    }
    let to = stage.join("bin/browser");
    fs::copy(&built, &to).unwrap_or_else(|e| die(&format!("{}: {e}", built.display())));
    fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).unwrap();
    crate::licenses::install_browser(&stage.join("usr/share/doc/rustos/licenses"));
}

/// Stage the root tree for the ESP tree `esp` (made by `image()`, which also staged the matching
/// `target/initramfs`) into `target/rootfs-stage`.
pub fn stage(esp: &Path, toolchain: bool) -> PathBuf {
    let st = root().join("target/rootfs-stage");
    let _ = fs::remove_dir_all(&st);
    fs::create_dir_all(&st).unwrap();
    // bin/, lib/, etc/: exactly what the initramfs (the system when it runs from RAM) has.
    copy_tree(&root().join("target/initramfs"), &st);
    for (d, mode) in SKELETON {
        let p = st.join(d);
        fs::create_dir_all(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(*mode)).unwrap();
    }
    // /boot: the files the EFI system partition is made of, flat.
    let boot = st.join("boot");
    fs::create_dir_all(&boot).unwrap();
    for (from, to) in [("EFI/BOOT/BOOTX64.EFI", "BOOTX64.EFI"), ("limine.conf", "limine.conf"), ("boot/kernel", "kernel"), ("boot/initramfs.tar", "initramfs.tar")] {
        fs::copy(esp.join(from), boot.join(to)).unwrap_or_else(|e| die(&format!("{}: {e}", esp.join(from).display())));
    }
    if toolchain {
        toolchain::install_into(&st);
    }
    // The license texts of everything on the disk (ADR 0015).
    crate::licenses::install(&st.join("usr/share/doc/rustos/licenses"), toolchain);
    // Device firmware, unmodified and with its license next to the others (ADR 0023).
    for (source, dir) in [("iwlwifi-8265", "lib/firmware"), ("iwlwifi-license", "usr/share/doc/rustos/licenses")] {
        let from = crate::sources::fetch(source);
        let to = st.join(dir);
        fs::create_dir_all(&to).unwrap();
        fs::copy(&from, to.join(from.file_name().unwrap())).unwrap_or_else(|e| die(&format!("{}: {e}", from.display())));
    }
    // Live and development systems log root in on the console without a password. `install`
    // leaves this file out: an installed system asks who you are.
    fs::write(st.join("etc/autologin"), "root\n").unwrap();
    let home = st.join("root");
    if let Some(p) = env::var_os("RUSTOS_LLVMTEST") {
        // M18d-4: the 40 MiB LLVM smoke test (tools/llvm/README) rides along as /root/llvmtest.
        let dest = home.join("llvmtest");
        fs::copy(&p, &dest).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
    }
    if let Ok(list) = env::var("RUSTOS_DISK_BINS") {
        for item in list.split_whitespace() {
            let (name, path) = item.split_once('=').unwrap_or_else(|| die("RUSTOS_DISK_BINS: expected name=path"));
            let dest = home.join(name);
            fs::copy(path, &dest).unwrap_or_else(|e| die(&format!("RUSTOS_DISK_BINS: {path}: {e}")));
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    if let Ok(list) = env::var("RUSTOS_DISK_TREES") {
        for item in list.split_whitespace() {
            let (name, path) = item.split_once('=').unwrap_or_else(|| die("RUSTOS_DISK_TREES: expected dest=srcdir"));
            let dest = home.join(name);
            fs::create_dir_all(&dest).unwrap();
            copy_tree_filtered(Path::new(path), &dest);
        }
    }
    st
}

/// MiB for a root volume holding `stage`: the contents plus a quarter, plus `free` MiB.
pub fn size_for(stage: &Path, free: u64) -> u64 {
    let used = tree_bytes(stage) >> 20;
    (used + used / 4 + free).max(64)
}

/// Make `target/<name>`, a fresh whole-disk RFS root volume for the ESP tree `esp`.
/// `RUSTOS_DISK_MIB` sets the size; otherwise `mib`, otherwise just big enough (+64 MiB free).
pub fn disk(name: &str, esp: &Path, toolchain: bool, mib: Option<u64>) -> PathBuf {
    disk_with(name, esp, toolchain, mib, |_| {})
}

/// `disk`, with the staged tree changed by `edit` first.
pub fn disk_with(name: &str, esp: &Path, toolchain: bool, mib: Option<u64>, edit: impl FnOnce(&Path)) -> PathBuf {
    let st = stage(esp, toolchain);
    edit(&st);
    let mib = env::var("RUSTOS_DISK_MIB").ok().and_then(|v| v.parse().ok()).or(mib).unwrap_or_else(|| size_for(&st, 64));
    let img = root().join("target").join(name);
    if !rfstool(&["mkfs", img.to_str().unwrap(), &mib.to_string(), "--populate", st.to_str().unwrap()]) {
        die(&format!("rfstool mkfs of {} ({mib} MiB) failed", img.display()));
    }
    img
}

/// The persistent development disk of `run`/`start` (`target/root.img`, 2 GiB, sparse). Made on
/// first use; afterwards every run refreshes the system on it from the current build: `/bin`,
/// `/lib` and `/boot` are replaced, the files from `rootfs/` overwritten (except the account
/// files and settings in `KEEP_ON_SYNC`, which belong to the machine), and the toolchain (with
/// `RUSTOS_TOOLCHAIN=1`) replaced. Everything else on it (homes, `/var`, files you made) stays.
/// Delete the file to start over.
pub fn dev_disk(esp: &Path) -> PathBuf {
    let toolchain = toolchain_wanted(false);
    let img = root().join("target/root.img");
    if !img.exists() {
        let mib = env::var("RUSTOS_DISK_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or(2048);
        return disk_with("root.img", esp, toolchain, Some(mib), install_browser);
    }
    let st = stage(esp, toolchain);
    install_browser(&st);
    let mut args = vec!["sync", img.to_str().unwrap(), st.to_str().unwrap(), "--replace", "bin", "--replace", "lib", "--replace", "boot"];
    // Accounts and settings made on the machine survive the refresh.
    for f in KEEP_ON_SYNC {
        args.extend(["--keep", f]);
    }
    if toolchain {
        args.extend(["--replace", "usr/lib/rustos"]);
    }
    if !rfstool(&args) {
        die(&format!("could not update the system on {} (full? delete it to make a new one)", img.display()));
    }
    img
}
