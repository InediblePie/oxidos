//! `cargo xtask installer*`: the installer stick (ADR 0012). It is an ordinary rust_os system
//! disk (the USB image, usb.rs): it boots into its own root partition, and `install DISK` copies
//! that running system (`/bin /lib /etc /boot /usr`) onto the internal disk, building the GPT,
//! the FAT32 ESP (from `/boot`) and the RFS root volume itself (programs/std/bin/install).
//!
//! The development toolchain (rustc, cargo, the std sysroot: `/usr/lib/rustos`) is on the stick
//! by default, so the installed machine can build software out of the box; `RUSTOS_TOOLCHAIN=0`
//! leaves it out (a much smaller stick), and `install --no-toolchain` skips it on one install.
//! Building the stick needs rustc and cargo for rust_os (tools/rustc/build.sh and
//! build-cargo.sh) unless the toolchain is left out.

use super::*;
use crate::usb;

pub fn img_path() -> PathBuf {
    root().join("target/rustos-installer.img")
}

fn target_path() -> PathBuf {
    root().join("target/installer-target.img")
}

pub fn hwtest_img_path() -> PathBuf {
    root().join("target/rustos-hwtest-installer.img")
}

/// Build `target/rustos-installer.img`: the production installer, no test code or test programs.
pub fn build_image(size_mib: Option<u64>, browser: bool) -> PathBuf {
    build_variant(size_mib, false, browser)
}

/// Build `target/rustos-hwtest-installer.img`: the same installer, but its kernel (and the system
/// it installs) has the on-hardware test suite built in and runs it at every boot.
pub fn build_hwtest_image(size_mib: Option<u64>, browser: bool) -> PathBuf {
    build_variant(size_mib, true, browser)
}

/// The stick's greeting (its `/etc/motd`). The normal one moves to `/etc/installer/motd`,
/// which `install` makes the new system's `/etc/motd`; `/etc/installer` itself is not copied.
const MOTD: &str = "Welcome to rust_os.\n\n\
                    This is the installer stick: a complete rust_os system running from the stick.\n\
                    To install it on this machine's disk:\n\
                    \x20 install            lists the disks\n\
                    \x20 install disk0      ERASES disk0 and installs; it then asks for a host name,\n\
                    \x20                    root's password and your user account\n\
                    \x20                    (--no-toolchain: without rustc/cargo)\n";

fn build_variant(size_mib: Option<u64>, hwtest: bool, browser: bool) -> PathBuf {
    let toolchain = rootimg::toolchain_wanted(true);
    if toolchain {
        rootimg::require_compilers(if hwtest { "the hardware-test installer" } else { "the installer" });
    }
    println!(
        "xtask: release build{}, {}",
        if hwtest { " with the hardware test suite" } else { "" },
        if toolchain { "with the toolchain (RUSTOS_TOOLCHAIN=0 leaves it out)" } else { "without the toolchain (RUSTOS_TOOLCHAIN=0)" }
    );
    let esp_dir = image(true, if hwtest { "hwtest" } else { "" });
    let stage = rootimg::stage(&esp_dir, toolchain);
    if browser {
        rootimg::install_browser(&stage);
    }
    let mut motd = String::from(MOTD);
    if hwtest {
        motd.push_str("\nTEST BUILD: the hardware tests ran at boot. Report: less /var/log/hwtest-report.txt\nThe system `install` writes also contains the tests and runs them at every boot.\n");
    }
    fs::create_dir_all(stage.join("etc/installer")).unwrap();
    fs::rename(stage.join("etc/motd"), stage.join("etc/installer/motd")).unwrap();
    fs::write(stage.join("etc/motd"), motd).unwrap();
    let (img, part_file) = if hwtest { (hwtest_img_path(), "hwtest-installer-root.img") } else { (img_path(), "installer-root.img") };
    let out = usb::build_from(&esp_dir, &stage, &img, size_mib, part_file, false);
    let mib = fs::metadata(&out).unwrap().len() >> 20;
    let with = if toolchain { "with rustc and cargo" } else { "without the toolchain" };
    if hwtest {
        println!(
            "\nxtask: wrote {} ({mib} MiB, TEST BUILD, {with})\n\nWrite it to a stick like the normal installer:\n\x20   sudo dd if={} of=/dev/sdX bs=4M conv=fsync status=progress\n\
             Boot it: the tests run first and print PASS/FAIL per line, then press a key for the shell.\n\
             The report is saved on the stick; read it later on this PC with:\n\x20   cargo xtask hwtest-report /dev/sdX   (or the .img)",
            out.display(),
            out.display()
        );
        return out;
    }
    println!(
        "\nxtask: wrote {} ({mib} MiB, {with})\n\nWrite it to a USB stick (ERASES the stick; check the device with `lsblk`):\n\
         \x20   sudo dd if={} of=/dev/sdX bs=4M conv=fsync status=progress\n\
         Boot the machine from it (UEFI, Secure Boot off): it is a complete rust_os system. Then:\n\
         \x20   install            # lists the disks\n\
         \x20   install disk0      # wipes disk0 and installs this system (asks you to type 'erase')",
        out.display(),
        out.display()
    );
    out
}

fn blank_target(mib: u64) -> PathBuf {
    let p = target_path();
    let f = fs::File::create(&p).unwrap();
    f.set_len(mib * 1024 * 1024).unwrap();
    p
}

/// Boot the hardware-test image in QEMU (the tests run against the virtual machine).
pub fn qemu_run_hwtest(headless: bool) {
    let img = hwtest_img_path();
    if !img.exists() {
        die("no target/rustos-hwtest-installer.img yet: run `cargo xtask hwtest-installer` first");
    }
    let mut cmd = usb::qemu_cmd_disks(&[(&img, "usb".into())], "ovmf_vars_hwtest.fd");
    cmd.args(["-serial", "stdio"]);
    if headless {
        cmd.args(["-display", "none"]);
    }
    let _ = cmd.status().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
}

/// Print `hwtest-report.txt` from a test stick (image file or block device).
pub fn hwtest_report(path: Option<&str>) {
    let default = hwtest_img_path();
    let p = path.map(PathBuf::from).unwrap_or(default);
    if !rfstool(&["cat", "--part", p.to_str().unwrap(), "/var/log/hwtest-report.txt"]) {
        die(&format!("no /var/log/hwtest-report.txt on {} (did the tests run and save? the stick must be the one that was booted)", p.display()));
    }
}

/// Build the test image, boot it in QEMU, and check the suite ran and produced a clean report.
pub fn hwtest_test() {
    let img = build_hwtest_image(None, false);
    println!("xtask: boot the test image in QEMU");
    let cmd = usb::qemu_cmd_disks(&[(&img, "usb".into())], "ovmf_vars_hwtest.fd");
    let log = usb::boot_answering(cmd, &[("Press any key to continue", "")], &["cat /var/log/hwtest-report.txt", "poweroff"]);
    if log.contains("no key pressed") {
        die(&format!("hwtest: a key press did not end the wait after the tests:\n{log}"));
    }
    for needle in ["==== rust_os hardware test ====", "PASS clock: accuracy vs the RTC", "PASS userland: /bin/stdtest", "PASS root disk: write, sync and read back", "report saved to: /var/log/hwtest-report.txt"] {
        if !log.contains(needle) {
            die(&format!("hwtest: missing {needle:?} in the console output:\n{log}"));
        }
    }
    // The summary is "==== N passed, M failed, K skipped ====".
    let summary = log.lines().find(|l| l.contains(" passed, ") && l.contains(" failed")).unwrap_or("");
    if !summary.contains(" 0 failed") {
        let failed: Vec<&str> = log.lines().filter(|l| l.trim_start().starts_with("FAIL ") || l.contains(" FAIL ")).collect();
        die(&format!("hwtest: a test failed ({}): {}\n{log}", summary.trim(), failed.join(" | ")));
    }
    println!("xtask: the report must be readable on the host");
    hwtest_report(Some(img.to_str().unwrap()));
    println!("xtask: hwtest-installer-test PASSED");
}

/// Boot the installer in QEMU with a blank SATA disk as the "internal drive".
pub fn qemu_run(headless: bool, target_only: bool, fresh: bool) {
    let img = img_path();
    if !img.exists() {
        die("no target/rustos-installer.img yet: run `cargo xtask installer` first");
    }
    let target = if fresh || !target_path().exists() { blank_target(1024) } else { target_path() };
    let mut cmd = if target_only {
        usb::qemu_cmd_disks(&[(&target, "sata".into())], "ovmf_vars_installer.fd")
    } else {
        usb::qemu_cmd_disks(&[(&img, "usb".into()), (&target, "sata".into())], "ovmf_vars_installer.fd")
    };
    cmd.args(["-serial", "stdio"]);
    if headless {
        cmd.args(["-display", "none"]);
    }
    let _ = cmd.status().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
}

/// End-to-end: install onto a blank SATA disk from the installer stick, then boot that disk alone.
/// When the stick carries the toolchain (the default), the installed system must run rustc and
/// cargo.
pub fn test() {
    let toolchain = rootimg::toolchain_wanted(true);
    if toolchain && std::env::var_os("RUSTOS_MEM").is_none() {
        // SAFETY: single-threaded at this point. rustc needs more than the default 256 MiB.
        unsafe { std::env::set_var("RUSTOS_MEM", "2G") };
    }
    if std::env::var_os("RUSTOS_BOOT_TIMEOUT").is_none() {
        // SAFETY: single-threaded at this point. Building a cargo project takes a while.
        unsafe { std::env::set_var("RUSTOS_BOOT_TIMEOUT", "400") };
    }
    let img = build_image(None, false);
    let stick_mib = fs::metadata(&img).unwrap().len() >> 20;
    let target = blank_target(1024);
    println!("xtask: boot the installer, run `install disk0` on a blank 1 GiB SATA disk");
    let cmd = usb::qemu_cmd_disks(&[(&img, "usb".into()), (&target, "sata".into())], "ovmf_vars_installer.fd");
    let install = "install --yes --hostname testbox --user alice --password pw1 --root-password rootpw disk0";
    let log = usb::boot_script_with(cmd, &["cat /sys/disks", install, "poweroff"]);
    for needle in ["root filesystem on disk", "disk0 sata", "in-use(root)", "[5/6] copying the system", "[6/6] writing the partition table", "Installed.", "Log in as alice"] {
        if !log.contains(needle) {
            die(&format!("installer: missing {needle:?} in the console output:\n{log}"));
        }
    }
    println!("xtask: fsck of the installed root partition");
    if !rfstool(&["fsck", "--part", target.to_str().unwrap()]) {
        die("installed root partition failed fsck");
    }
    let part = target.to_str().unwrap();
    for gone in ["/bin/install", "/etc/autologin", "/etc/installer/motd"] {
        if rfstool(&["cat", "--part", part, gone]) {
            die(&format!("the installed system has the installer-only file {gone}"));
        }
    }
    if rfstool_output(&["cat", "--part", part, "/etc/motd"]).contains("installer stick") {
        die("the installed system shows the installer's greeting");
    }
    println!("xtask: boot the installed disk alone, log in as the user made by install");
    let cmd = usb::qemu_cmd_disks(&[(&target, "sata".into())], "ovmf_vars_installer2.fd");
    let mut script = vec![
        "id",
        "hostname",
        "ls /",
        "cat /sys/disks",
        "echo pw1 | sudo sh -c 'echo it-works > /root/installed.txt'",
        "sudo cat /root/installed.txt",
        "cat /etc/shadow",
        "test -e /etc/autologin || echo no-autologin",
    ];
    let mut needles = vec![
        "uid=1000(alice) gid=100(users) groups=100(users),10(wheel)",
        "testbox",
        "root filesystem on disk",
        "disk0 sata 1024 in-use(root)",
        "it-works",
        "cat: /etc/shadow: permission denied",
        "no-autologin",
        "boot",
        "home",
        "var",
    ];
    if toolchain {
        // On the PATH: no /usr/bin prefix.
        // On the PATH, and usable as typed: a new cargo project builds and runs.
        script.extend(["rustc --version", "cargo --version", "type rustc", "cargo new -q demo && cd demo && cargo build -q && ./target/debug/demo; echo cargo-status $?", "cd"]);
        needles.extend(["rustc 1.100.0", "cargo 1.100.0", "rustc is /usr/bin/rustc", "Hello, world!", "cargo-status 0"]);
    }
    script.push("echo pw1 | sudo poweroff");
    let log = usb::boot_login(cmd, "alice", "pw1", &script);
    for needle in needles {
        if !log.contains(needle) {
            die(&format!("installed system: missing {needle:?} in the console output:\n{log}"));
        }
    }
    if log.contains("Login incorrect") {
        die(&format!("installed system: the login was refused:\n{log}"));
    }
    if !rfstool(&["fsck", "--part", target.to_str().unwrap()]) {
        die("root partition failed fsck after the first boot of the installed system");
    }
    if rfstool_output(&["cat", "--part", target.to_str().unwrap(), "/root/installed.txt"]).trim() != "it-works" {
        die("the file written on the installed system is not on its root partition");
    }
    println!("xtask: boot the installed SATA disk with the stick still plugged in (the root must come from SATA)");
    let cmd = usb::qemu_cmd_disks(&[(&target, "sata".into()), (&img, "usb".into())], "ovmf_vars_installer2.fd");
    let log = usb::boot_login(cmd, "root", "rootpw", &["cat /sys/disks", "cat /root/installed.txt", "poweroff"]);
    for needle in ["disk0 sata 1024 in-use(root)".to_string(), format!("disk1 usb {stick_mib} free"), "it-works".to_string()] {
        if !log.contains(&needle) {
            die(&format!("boot from SATA with the stick plugged in: missing {needle:?} in the console output:\n{log}"));
        }
    }
    println!("xtask: reinstall over the existing install (the stick must stay the protected boot medium)");
    let cmd = usb::qemu_cmd_disks(&[(&img, "usb".into()), (&target, "sata".into())], "ovmf_vars_installer.fd");
    let log = usb::boot_script_with(cmd, &["cat /sys/disks", "install --yes disk0", "poweroff"]);
    for needle in ["disk0 sata 1024 free".to_string(), format!("disk1 usb {stick_mib} in-use(root)"), "Installed.".to_string()] {
        if !log.contains(needle.as_str()) {
            die(&format!("reinstall: missing {needle:?} in the console output:\n{log}"));
        }
    }
    if !rfstool(&["fsck", "--part", target.to_str().unwrap()]) {
        die("root partition failed fsck after the reinstall");
    }
    if rfstool(&["cat", "--part", target.to_str().unwrap(), "/root/installed.txt"]) {
        die("the reinstall kept a user file of the old system (it must start from a fresh root)");
    }
    println!("xtask: installer-test PASSED (installed to SATA, booted from it, the root is the disk)");
}
