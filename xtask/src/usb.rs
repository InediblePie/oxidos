//! `cargo xtask usb*`: a bootable, `dd`-able disk image for real hardware: a complete rust_os
//! system disk (the installer stick is the same kind of image, see installer.rs).
//!
//! Layout (GPT, 512-byte sectors, 1 MiB aligned):
//!   1  EFI System Partition, FAT32, 64 MiB: `EFI/BOOT/BOOTX64.EFI` (Limine), `limine.conf`,
//!      `boot/kernel`, `boot/initramfs.tar`
//!   2  `rustos-root`, type `gpt::TYPE_RUSTOS_ROOT`: an RFS volume (docs/FS.md) with the staged
//!      root tree (`rootimg::stage`); the kernel mounts it at `/` (ADR 0012)
//! UEFI boot only (Limine's BIOS install is not set up).

use super::*;
use fat32::{self, Node};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::process::Stdio;

const ESP_MIB: u64 = 64;
const SECTORS_PER_MIB: u64 = 2048;

pub fn img_path() -> PathBuf {
    root().join("target/rustos-usb.img")
}

fn read_tree(dir: &Path, node: &mut Node, prefix: &str) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        if e.path().is_dir() {
            read_tree(&e.path(), node, &path);
        } else {
            node.insert(&path, fs::read(e.path()).unwrap());
        }
    }
}

/// Pseudo-random GUID (version 4 layout); only needs to differ between images. Seeded from the
/// clock, or, for reproducible builds (`SOURCE_DATE_EPOCH` set, ADR 0015), from that value and the
/// image's file name, so a rebuild gives the same bytes and different images still differ.
fn new_guid(image: &str, salt: u64) -> gpt::Guid {
    let seed = match env::var("SOURCE_DATE_EPOCH").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        // FNV-1a of the name, mixed with the epoch.
        Some(epoch) => image.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)) ^ epoch.rotate_left(32),
        None => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64,
    };
    let mut x = (seed ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1;
    let mut g = [0u8; 16];
    for b in g.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    g[7] = (g[7] & 0x0F) | 0x40;
    g[8] = (g[8] & 0x3F) | 0x80;
    g
}

/// Build `target/rustos-usb.img` from a release build (`size_mib`: default just big enough plus
/// 256 MiB free). The toolchain only with `RUSTOS_TOOLCHAIN=1`.
pub fn build_image(size_mib: Option<u64>, browser: bool) -> PathBuf {
    println!("xtask: release build");
    let esp_dir = image(true, "");
    let toolchain = rootimg::toolchain_wanted(false);
    if toolchain {
        rootimg::require_compilers("this image");
    }
    let stage = rootimg::stage(&esp_dir, toolchain);
    if browser {
        rootimg::install_browser(&stage);
    }
    build_from(&esp_dir, &stage, &img_path(), size_mib, "usb-root.img", true)
}

/// Default size of a system image holding `stage`: ESP + root (contents + a quarter + 256 MiB).
pub fn default_mib(stage: &Path) -> u64 {
    2 + ESP_MIB + rootimg::size_for(stage, 256)
}

/// Build a bootable GPT image at `out`: the ESP tree `esp_dir` and a `rustos-root` partition
/// holding the staged root `stage` (the rest of the image).
pub fn build_from(esp_dir: &Path, stage: &Path, out: &Path, size_mib: Option<u64>, part_file: &str, hint: bool) -> PathBuf {
    let need = default_mib(stage);
    let size_mib = size_mib.unwrap_or(need);
    if size_mib + 256 < need {
        die(&format!("--size {size_mib} is too small for this system (about {} MiB needed)", need - 256));
    }
    let total = size_mib * SECTORS_PER_MIB;
    let esp_first = SECTORS_PER_MIB;
    let esp_sectors = ESP_MIB * SECTORS_PER_MIB;
    let data_first = esp_first + esp_sectors;
    let data_last = (gpt::last_usable_lba(total) + 1) / SECTORS_PER_MIB * SECTORS_PER_MIB - 1;
    let data_mib = (data_last + 1 - data_first) / SECTORS_PER_MIB;

    let mut tree = Node::dir();
    read_tree(esp_dir, &mut tree, "");
    let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let new_guid = |salt| new_guid(&name, salt);
    let esp = fat32::build(esp_sectors as u32, esp_first as u32, "RUSTOSESP", new_guid(1)[0] as u32 | 0x1000_0000, &tree)
        .unwrap_or_else(|e| die(&e));

    println!("xtask: formatting the {data_mib} MiB root partition");
    let data = root().join("target").join(part_file);
    if !rfstool(&["mkfs", data.to_str().unwrap(), &data_mib.to_string(), "--populate", stage.to_str().unwrap()]) {
        die(&format!("rfstool mkfs of the root partition ({data_mib} MiB) failed; a bigger --size?"));
    }

    let parts = [
        gpt::Entry { type_guid: gpt::TYPE_ESP, unique_guid: new_guid(2), first_lba: esp_first, last_lba: esp_first + esp_sectors - 1, name: "EFI System".into() },
        gpt::Entry { type_guid: gpt::TYPE_RUSTOS_ROOT, unique_guid: new_guid(3), first_lba: data_first, last_lba: data_last, name: "rustos-root".into() },
    ];
    let tables = gpt::build(total, &new_guid(4), &parts);

    let out = out.to_path_buf();
    let f = File::create(&out).unwrap_or_else(|e| die(&format!("{}: {e}", out.display())));
    f.set_len(total * 512).unwrap();
    f.write_all_at(&tables.primary, 0).unwrap();
    f.write_all_at(&esp, esp_first * 512).unwrap();
    let mut src = File::open(&data).unwrap();
    let mut buf = vec![0u8; 1 << 20];
    let mut at = data_first * 512;
    loop {
        let n = src.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        f.write_all_at(&buf[..n], at).unwrap();
        at += n as u64;
    }
    f.write_all_at(&tables.backup, (total - gpt::ENTRY_SECTORS - 1) * 512).unwrap();
    f.sync_all().unwrap();

    if hint {
        println!(
            "\nxtask: wrote {} ({size_mib} MiB: ESP {ESP_MIB} MiB + root {data_mib} MiB)\n\n\
             Write it to a USB stick (this ERASES the stick; check the device name with `lsblk`):\n\
             \x20   sudo dd if={} of=/dev/sdX bs=4M conv=fsync status=progress\n\
             Boot the machine in UEFI mode (disable Secure Boot). If the stick is larger than the image,\n\
             `sudo sgdisk -e /dev/sdX` moves the backup GPT to the end; it is optional.",
            out.display(),
            out.display()
        );

    }
    out
}

fn ensure_image() -> PathBuf {
    let p = img_path();
    if !p.exists() {
        die("no target/rustos-usb.img yet: run `cargo xtask usb` first");
    }
    p
}

/// QEMU command that boots `img` as the machine's only disk, like a stick would be.
fn qemu_cmd(img: &Path, vars_name: &str) -> Command {
    qemu_cmd_disks(&[(img, env::var("RUSTOS_BUS").unwrap_or_else(|_| "virtio".into()))], vars_name)
}

/// QEMU with several disks, each attached as `virtio`, `nvme`, `sata` or `usb` (xHCI stick).
/// The firmware tries them in list order (bootindex) and boots the first with an EFI system partition.
pub fn qemu_cmd_disks(disks: &[(&Path, String)], vars_name: &str) -> Command {
    let (code, vars) = find_ovmf();
    let vars_copy = root().join("target").join(vars_name);
    fs::copy(vars, &vars_copy).unwrap();
    let smp = env::var("RUSTOS_SMP").unwrap_or_else(|_| "4".into());
    let mem = env::var("RUSTOS_MEM").unwrap_or_else(|_| "256M".into());
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args(["-machine", "q35", "-m", &mem, "-smp", &smp, "-no-reboot"]).args(crate::accel_args())
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,readonly=on,file={}", code.display()))
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars_copy.display()))
        // An xHCI controller with a keyboard is always present, as on a real PC.
        .args(["-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0"]);
    // Bus choices: virtio (default), nvme, sata (the q35 AHCI controller), usb (a stick on xHCI).
    let mut sata_port = 0;
    for (i, (img, bus)) in disks.iter().enumerate() {
        let id = format!("d{i}");
        cmd.arg("-drive").arg(format!("if=none,id={id},format=raw,file={}", img.display()));
        match bus.as_str() {
            "nvme" => cmd.args(["-device", &format!("nvme,drive={id},serial=rustos{i},bootindex={i}")]),
            "sata" => {
                sata_port += 1;
                cmd.args(["-device", &format!("ide-hd,drive={id},bus=ide.{},bootindex={i}", sata_port - 1)])
            }
            "usb" => cmd.args(["-device", &format!("usb-storage,bus=xhci.0,drive={id},bootindex={i}")]),
            _ => cmd.args(["-device", &format!("virtio-blk-pci,drive={id},disable-legacy=on,bootindex={i}")]),
        };
    }
    cmd
}

pub fn run(headless: bool) {
    let img = ensure_image();
    let mut cmd = qemu_cmd(&img, "ovmf_vars_usb.fd");
    cmd.args(["-serial", "stdio"]);
    if headless {
        cmd.args(["-display", "none"]);
    }
    let _ = cmd.status().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
}

pub fn fsck() {
    let img = ensure_image();
    if !rfstool(&["fsck", "--part", img.to_str().unwrap()]) {
        exit(1);
    }
}

/// Boot the image headless, type `commands` at the shell prompt one by one (the last should power
/// the machine off), and return everything the serial console printed.
fn boot_script(img: &Path, commands: &[&str]) -> String {
    boot_script_with(qemu_cmd(img, "ovmf_vars_usb.fd"), commands)
}

/// Like `boot_script`, with the QEMU command (disks) chosen by the caller.
pub fn boot_script_with(cmd: Command, commands: &[&str]) -> String {
    boot_session(cmd, &[], commands)
}

/// `boot_script_with` for a system that asks for a login: answer `login: ` and `Password: `
/// with `user` and `password` first.
pub fn boot_login(cmd: Command, user: &str, password: &str, commands: &[&str]) -> String {
    boot_answering(cmd, &[("login: ", user), ("Password: ", password)], commands)
}

/// `boot_script_with` for a boot that stops to ask something: for each `(wait, answer)`, wait for
/// the text and type the answer before the first command.
pub fn boot_answering(cmd: Command, answers: &[(&str, &str)], commands: &[&str]) -> String {
    boot_session(cmd, answers, commands)
}

/// `text` without terminal control sequences (`ESC [ ...`), which the boot menu puts between
/// every two characters.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.clone().next() == Some('[') {
            chars.next();
            chars.by_ref().find(|c| ('@'..='~').contains(c));
        } else {
            out.push(c);
        }
    }
    out
}

fn boot_session(mut cmd: Command, answers: &[(&str, &str)], commands: &[&str]) -> String {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    cmd.args(["-display", "none", "-serial", "stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let o2 = out.clone();
    // The console is also written to a file as it arrives, so a machine that hangs or is killed
    // (by the deadline below or from outside) still leaves its output behind.
    let live = root().join("target/qemu/console.log");
    let _ = fs::create_dir_all(live.parent().unwrap());
    let mut live_file = File::create(&live).ok();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut b) {
            if n == 0 {
                break;
            }
            if let Some(f) = live_file.as_mut() {
                let _ = f.write_all(&b[..n]);
            }
            o2.lock().unwrap().extend_from_slice(&b[..n]);
        }
    });
    let text = || String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
    let fail = |child: &mut std::process::Child, why: &str, text: String| -> ! {
        let _ = child.kill();
        let tail: String = text.lines().rev().take(25).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        die(&format!("{why} (full console output: {}); last console output:\n{tail}", live.display()))
    };
    // Long commands (a compile on the machine) need more than the default.
    let limit: u64 = env::var("RUSTOS_BOOT_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let start = Instant::now();
    for &(wait, answer) in answers {
        while !plain(&text()).contains(wait) {
            if start.elapsed() > Duration::from_secs(limit) || child.try_wait().unwrap().is_some() {
                fail(&mut child, &format!("no {wait:?} prompt"), text());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = stdin.write_all(format!("{answer}\r").as_bytes());
        let _ = stdin.flush();
    }
    for (i, c) in commands.iter().enumerate() {
        // The interactive shell sets the terminal title before each prompt.
        while text().matches(crate::PROMPT_MARK).count() < i + 1 {
            if start.elapsed() > Duration::from_secs(limit) || child.try_wait().unwrap().is_some() {
                fail(&mut child, "shell prompt never appeared", text());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = stdin.write_all(format!("{c}\r").as_bytes());
        let _ = stdin.flush();
    }
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(limit + 60) {
            fail(&mut child, "machine did not power off", text());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    text()
}

pub fn test() {
    let img = build_image(None, false);
    println!("xtask: boot 1 (write a file, power off)");
    let log = boot_script(&img, &["echo usb-persist-ok > /root/usb.txt", "ls /root", "poweroff"]);
    for needle in ["gpt: partition \"rustos-root\"", "root filesystem on disk", "filesystems synced"] {
        if !log.contains(needle) {
            die(&format!("boot 1: missing {needle:?} in console output:\n{log}"));
        }
    }
    println!("xtask: fsck of the root partition");
    fsck();
    println!("xtask: boot 2 (read it back)");
    let log = boot_script(&img, &["cat /root/usb.txt", "poweroff"]);
    if !log.lines().any(|l| l.trim_end_matches('\r') == "usb-persist-ok") {
        die(&format!("boot 2: the file did not survive the reboot; console output:\n{log}"));
    }
    fsck();
    println!("xtask: usb-test PASSED (booted from the GPT image's root partition, files persisted across power cycles)");
}

/// `kupdate` on a disk-booted system, in QEMU: replace the kernel, boot the new one, boot the
/// fallback entry, and give a second installed disk this kernel.
pub fn kupdate_test() {
    let img = build_image(None, false);
    let other = root().join("target/kupdate-other.img");
    fs::copy(&img, &other).unwrap();
    let expect = |log: &str, needle: &str, boot: &str| {
        if !plain(log).contains(needle) {
            die(&format!("{boot}: missing {needle:?} in console output:\n{log}"));
        }
    };

    println!("xtask: boot 1 (update the kernel)");
    let log = boot_script(&img, &["kupdate /bin/sh", "cp /boot/kernel /root/new", "kupdate /root/new", "kupdate --good", "poweroff"]);
    expect(&log, "/bin/sh is not a kernel", "boot 1");
    expect(&log, "Done. `reboot` starts the new kernel", "boot 1");
    expect(&log, "reboot into it first", "boot 1");
    fsck();

    println!("xtask: boot 2 (the new kernel, default entry)");
    let log = boot_script(&img, &["echo cmdline=[$(cat /sys/cmdline)]", "kupdate --good", "poweroff"]);
    expect(&log, "previous kernel", "boot 2 (boot menu)");
    expect(&log, "cmdline=[]", "boot 2");
    expect(&log, "The running kernel is now the fallback", "boot 2");

    println!("xtask: boot 3 (the fallback entry, chosen in the menu)");
    let cmd = qemu_cmd(&img, "ovmf_vars_usb.fd");
    let log = boot_answering(cmd, &[("previous kernel", "\x1b[B")], &["echo cmdline=[$(cat /sys/cmdline)]", "kupdate --good", "poweroff"]);
    expect(&log, "cmdline=[previous]", "boot 3");
    expect(&log, "this is the previous kernel", "boot 3");
    fsck();

    println!("xtask: boot 4 (from one disk, update another)");
    let bus = |b: &str| b.to_string();
    let cmd = qemu_cmd_disks(&[(&img, bus("virtio")), (&other, bus("nvme"))], "ovmf_vars_usb.fd");
    let log = boot_script_with(cmd, &["kupdate --disk disk1", "poweroff"]);
    expect(&log, "disk1 now boots this kernel", "boot 4");
    if !rfstool(&["fsck", "--part", other.to_str().unwrap()]) {
        die("boot 4 left the other disk's root volume damaged");
    }

    println!("xtask: boot 5 (the updated disk alone)");
    let cmd = qemu_cmd_disks(&[(&other, bus("nvme"))], "ovmf_vars_usb.fd");
    let log = boot_script_with(cmd, &["ls /boot", "poweroff"]);
    expect(&log, "previous kernel", "boot 5 (boot menu)");
    expect(&log, "kernel.good", "boot 5");
    println!("xtask: kupdate-test PASSED");
}
