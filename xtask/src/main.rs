//! Build/run orchestration: `cargo xtask <command>`.
//!
//! Every image command builds all packages of `programs/` (the OS's programs and libraries, one
//! cargo package each) and installs what they build; `programs/README.md` says how to add one.
//!
//! Commands:
//!   build [--release]          build the kernel
//!   limine                     build Limine (BOOTX64.EFI) from its pinned source -> target/limine-uefi
//!   ovmf                       build the OVMF firmware from the pinned edk2 source -> target/ovmf
//!   unwind                     build libunwind.a (std's unwinder) from the pinned LLVM -> target/unwind
//!   fetch [NAME...]            download and verify pinned sources (tools/sources.toml) -> target/sources
//!   patch COMPONENT TREE       apply patches/COMPONENT to an upstream tree (with checksum checks)
//!   image [--release]          assemble a UEFI ESP directory in target/esp
//!   run [--release] [--gdb] [--headless]
//!                              build, assemble and boot in QEMU (OVMF), foreground, from the
//!                              development root disk target/root.img (its system is refreshed
//!                              from the build on every run, your files stay; rootimg.rs)
//!
//!   audio-test                 play tones on QEMU's HDA codec and check the recorded WAV file
//!   sntp-test                  sntp against a fake NTP server on the host: steps, refusals, forged answers
//!   tls-test                   boot and fetch https:// pages from test servers on the host
//!   cargo-fetch-test           boot with cargo and let it fetch a crate from a mock HTTPS registry
//!                              (throw-away CA; good chains and the failures that must fail)
//!   telnet-test                boot with the telnet service on and log in from the host
//!   ssh-test                   the same over SSH, with the host's OpenSSH client
//!   ssh-client-test            ssh, ssh-keygen and scp on the machine, against its own sshd
//!                              (tools/telnet/rtel.py): commands, pushing a program, poweroff
//!   test [--release]           boot with the `selftest` feature twice from a fresh root disk (to
//!                              check persistence); pass/fail via exit code
//!   fsck [image]               check a root disk (default target/root.img) with rfstool
//!
//! RUSTOS_HOSTFWD="2323:23 9000:9000" forwards those ports of 127.0.0.1 to the guest.
//!
//! RUSTOS_TOOLCHAIN=1 puts the toolchain (rustc, cargo: /usr/lib/rustos) on any image,
//! RUSTOS_TOOLCHAIN=0 leaves it out; by default only the installer images have it.
//!
//! Real hardware / USB stick:
//!   usb [--size MiB]           release build -> target/rustos-usb.img (GPT: FAT32 ESP with Limine +
//!                              kernel, and the `rustos-root` RFS partition with the system); `dd` it
//!   installer [--size MiB]     installer stick image target/rustos-installer.img (the same kind of
//!                              system disk, with the toolchain): boot it, run `install DISK` to wipe
//!                              an internal (SATA/NVMe) disk and install the system there
//!   installer-run [--headless] [--target-only] [--fresh]  QEMU: installer stick + blank SATA disk
//!   installer-test             install onto a blank SATA disk in QEMU, then boot that disk alone
//!   usb-run [--headless]       boot that image in QEMU (as the only disk, like a stick would be)
//!   usb-fsck                   check the root partition of the image with rfstool
//!   usb-test                   boot the image twice in QEMU, write a file, power off, check persistence
//!
//! Background/interactive debugging (used by AI sessions too):
//!   start [--release] [--gdb]  boot QEMU daemonized; serial -> target/qemu/serial.log,
//!                              HMP monitor socket, GDB stub on :1234 (--gdb adds -S)
//!   monitor <cmd...>           send an HMP command, e.g. `info registers`, `x/8i $pc`
//!   serial                     print the serial log
//!   screenshot                 dump the screen to target/qemu/screen.ppm
//!   stop                       quit the background VM

mod audiotest;
mod json;
mod licenses;
mod patches;
mod programs;
mod remote;
mod sources;
mod stdport;
mod sntptest;
mod cargofetchtest;
mod sshclienttest;
mod sshtest;
mod tlstest;
mod toolchain;

mod usb;
mod rootimg;
mod installer;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const TARGET: &str = "x86_64-unknown-none";
/// What the interactive shell prints before each command prompt (it sets the terminal title):
/// harnesses that type commands wait for it.
pub const PROMPT_MARK: &str = "\x1b]0;";

/// QEMU acceleration: KVM when `/dev/kvm` can be opened (much faster), else the TCG emulator.
/// `RUSTOS_KVM=0` forces TCG, `RUSTOS_KVM=1` insists on KVM.
pub fn accel_args() -> Vec<&'static str> {
    let kvm = match env::var("RUSTOS_KVM").as_deref() {
        Ok("0") | Ok("no") | Ok("off") => false,
        Ok(_) => true,
        Err(_) => fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok(),
    };
    // `-cpu host` hides the invariant-TSC flag (it would block migration); without it the kernel
    // falls back to its 10 ms tick clock, unlike on real hardware.
    if kvm { vec!["-accel", "kvm", "-cpu", "host,migratable=no,+invtsc"] } else { vec!["-cpu", "max"] }
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

pub fn die(msg: &str) -> ! {
    eprintln!("xtask: {msg}");
    exit(1)
}

pub fn run(cmd: &mut Command) {
    let status = cmd.status().unwrap_or_else(|e| die(&format!("failed to spawn {cmd:?}: {e}")));
    if !status.success() {
        die(&format!("command failed: {cmd:?}"));
    }
}

fn profile_dir(release: bool) -> &'static str {
    if release { "release" } else { "debug" }
}

fn build(release: bool, features: &str) -> PathBuf {
    // `RUSTOS_KERNEL_BIN=path`: boot a kernel built elsewhere (M18e: the one rustos built for itself).
    if let Some(p) = env::var_os("RUSTOS_KERNEL_BIN") {
        return PathBuf::from(p);
    }
    let mut cmd = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root())
        .args(["build", "--package", "kernel", "--target", TARGET]);
    if release {
        cmd.arg("--release");
    }
    if !features.is_empty() {
        cmd.args(["--features", features]);
    }
    if use_rld() {
        // The kernel's linker script (fixed higher-half addresses) is handled by rld's script mode.
        cmd.env("CARGO_TARGET_X86_64_UNKNOWN_NONE_LINKER", rld_path());
    }
    run(&mut cmd);
    root().join("target").join(TARGET).join(profile_dir(release)).join("kernel")
}

/// Build the `no_std` programs: those of `programs/nostd` and the test programs among the
/// packages under `user/`. Returns the two sets: (the OS's programs, test programs).
fn build_user() -> (Vec<programs::Artifact>, Vec<programs::Artifact>) {
    let user = root().join("user");
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // The packages of `user/` that have their own build recipes (below) are not plain programs.
    let special = |name: &str| name == "rlibc" || PIE_PROGRAMS.contains(&name) || DYN_PROGRAMS.contains(&name) || SHARED_LIBS.iter().any(|l| l.0 == name);
    let tests = programs::packages(".", |dir, name| dir.parent() == Some(user.as_path()) && !special(name));
    let nostd = root().join(programs::NOSTD_DIR);
    let pkgs = programs::packages(".", |dir, _| dir.starts_with(&nostd));
    if let Some(p) = pkgs.iter().chain(&tests).find(|p| p.shared_lib.is_some()) {
        die(&format!("package {}: a no_std cdylib cannot be built (see SHARED_LIBS in xtask)", p.name));
    }
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(root()).args(["build", "--release", "--target", TARGET, "--target-dir"]).arg(root().join("target/user"));
    for p in pkgs.iter().chain(&tests) {
        cmd.args(["--package", &p.name]);
    }
    cmd.env("RUSTFLAGS", format!("-C relocation-model=static -C link-arg=-T{}{}", user.join("link.ld").display(), rust_flags_linker()));
    run(&mut cmd);
    let out = root().join("target/user").join(TARGET).join("release");
    let built: Vec<_> = pkgs.iter().flat_map(|p| p.artifacts(&out)).collect();
    let mut tests: Vec<_> = tests.iter().flat_map(|p| p.artifacts(&out)).collect();
    // Position-independent programs (ET_DYN, relocated at start-up) need different codegen flags.
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(root()).args(["build", "--release", "--target", TARGET, "--target-dir"]).arg(root().join("target/user-pie"));
    for p in PIE_PROGRAMS {
        cmd.args(["--package", p]);
    }
    cmd.env("RUSTFLAGS", &format!("-C relocation-model=pie -C link-arg=-pie -C link-arg=--no-dynamic-linker -C link-arg=-znorelro{}", rust_flags_linker()));
    run(&mut cmd);
    for p in PIE_PROGRAMS {
        let src = root().join("target/user-pie").join(TARGET).join("release").join(p);
        tests.push(programs::Artifact::new(format!("bin/{p}"), src));
    }
    (built, tests)
}

/// Shared objects: (package, soname, rustc codegen flags, extra linker args). Each is a
/// `staticlib` crate linked with `rust-lld -shared`; `rustc` cannot make a `cdylib` for the
/// bare-metal target. `ld` is the interpreter, so it is entered at `_start` and compiled for
/// `pie` (no GOT before it has relocated itself).
const SHARED_LIBS: &[(&str, &str, &str, &[&str])] = &[
    ("ld", "ld-rustos.so", "-C relocation-model=pie -Z plt=yes", &["-e", "_start"]),
    ("plug", "libplug.so", "-C relocation-model=pic", &[]),
    ("plug2", "libplug2.so", "-C relocation-model=pic", &["-l:libplug.so"]),
];

/// `no_std` programs linked dynamically against the libraries above (`PT_INTERP=/lib/ld-rustos.so`).
const DYN_PROGRAMS: &[&str] = &["dyntest"];

/// `RUSTOS_LINKER=rld`: link with our own linker (`crates/rld`) wherever the build uses the
/// lld flavour of command line (shared libraries, libc.so, C programs, PIE and dynamic programs).
/// `rust_flags_linker()` is the matching `-C linker=` rustc flag ("" otherwise).
fn use_rld() -> bool {
    env::var("RUSTOS_LINKER").as_deref() == Ok("rld")
}

fn rust_flags_linker() -> String {
    if use_rld() {
        format!(" -C linker={}", rld_path().display())
    } else {
        String::new()
    }
}

fn rld_path() -> PathBuf {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    run(Command::new(cargo).current_dir(root()).args(["build", "-q", "-p", "rld"]));
    root().join("target/debug/rld")
}

fn rust_lld() -> PathBuf {
    if use_rld() {
        return rld_path();
    }
    let out = Command::new("rustc").args(["--print", "sysroot"]).output().expect("rustc");
    let sysroot = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    for e in fs::read_dir(sysroot.join("lib/rustlib")).unwrap().flatten() {
        let p = e.path().join("bin/rust-lld");
        if p.exists() {
            return p;
        }
    }
    panic!("rust-lld not found in the toolchain sysroot");
}

/// rlibc (the Rust-implemented C library, ADR 0007): `libc.a`, `libc.so`, `crt1.o`, plus the C
/// test programs linked statically (`ctest-static`) and dynamically (`ctest-dyn`). The library
/// itself needs only cargo and the linker (`libc.so` is rlibc's `cdylib` output, `crt1.o` is
/// `rustc --emit obj` of `crt/crt1.rs`), so it can be built on rust_os too; `clang` is needed
/// only for the C test programs.
fn build_rlibc(libdir: &Path, bindir: &Path) {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let lld = rust_lld();
    let tdir = root().join("target/user-so/rlibc");
    // Built for the SSE2 std target (hard-float, so C code can pass `double`s) with build-std
    // (core only); the user `no_std` target is soft-float.
    let src = stdport::setup();
    run(Command::new(&cargo)
        .current_dir(root())
        .args(["build", "--release", "-Zbuild-std=core", "-Zjson-target-spec", "--package", "rlibc", "--target"])
        .arg(root().join("std-port/x86_64-unknown-rustos.json"))
        .arg("--target-dir")
        .arg(&tdir)
        // `-Z plt=yes`: calls before a static program has relocated itself must not go through
        // the GOT (the start-up code touches no globals before that point). PIC (not PIE) gives
        // global-dynamic TLS, which works in libc.so via ld-rustos.so and relaxes in static links.
        // The rest applies to the `cdylib` link (libc.so).
        .env("RUSTFLAGS", format!("-Z plt=yes -C link-arg=-soname -C link-arg=libc.so -C link-arg=-Bsymbolic -C link-arg=--hash-style=gnu -C strip=symbols{}", rust_flags_linker()))
        .env("RUSTC_BOOTSTRAP", "1")
        .env("__CARGO_TESTS_ONLY_SRC_ROOT", &src)
        .env("CARGO_PROFILE_RELEASE_LTO", "false"));
    let out = tdir.join("x86_64-unknown-rustos/release");
    for f in ["libc.a", "libc.so"] {
        fs::copy(out.join(f), libdir.join(f)).unwrap_or_else(|e| die(&format!("{f}: {e}")));
    }
    // crt1.o: only assembly, so the target it is compiled for only decides the object format.
    let obj = root().join("target/user-so/c-obj");
    fs::create_dir_all(&obj).unwrap();
    run(Command::new("rustc")
        .args(["--edition", "2024", "--crate-type", "lib", "--emit", "obj", "-C", "panic=abort", "--target", "x86_64-unknown-none", "-o"])
        .arg(obj.join("crt1.o"))
        .arg(root().join("programs/runtime/rlibc/crt/crt1.rs")));
    fs::copy(obj.join("crt1.o"), libdir.join("crt1.o")).unwrap();
    let cc = |extra: &[&str], src: &Path, out: &Path| {
        let mut c = Command::new("clang");
        c.args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fPIE", "-fno-stack-protector", "-nostdlibinc", "-O1", "-Wall", "-Wno-unused-function"]);
        c.arg("-I").arg(root().join("programs/runtime/rlibc/include")).arg(format!("-ffile-prefix-map={}=/rust_os", root().display()));
        c.args(extra).arg("-c").arg(src).arg("-o").arg(out);
        run(&mut c);
    };
    for (dir, name) in [("ctest", "ctest"), ("cfork", "cfork")] {
        let src = root().join(format!("user/{dir}/{name}.c"));
        cc(&[], &src, &obj.join(format!("{name}-static.o")));
        cc(&["-DDYNAMIC"], &src, &obj.join(format!("{name}-dyn.o")));
        run(Command::new(&lld)
            .args(["-flavor", "gnu", "-pie", "--no-dynamic-linker", "-z", "norelro", "--gc-sections", "-e", "_start"])
            .arg(obj.join("crt1.o"))
            .arg(obj.join(format!("{name}-static.o")))
            .arg("-L")
            .arg(libdir)
            .arg("-l:libc.a")
            .arg("-o")
            .arg(bindir.join(format!("{name}-static"))));
        run(Command::new(&lld)
            .args(["-flavor", "gnu", "-pie", "--dynamic-linker=/lib/ld-rustos.so", "-z", "norelro", "-e", "_start"])
            .arg(obj.join("crt1.o"))
            .arg(obj.join(format!("{name}-dyn.o")))
            .arg("-L")
            .arg(libdir)
            .args(["-l:libc.so", "-l:ld-rustos.so", "-o"])
            .arg(bindir.join(format!("{name}-dyn"))));
    }
}

/// C++ runtime test (M18d): `RUSTOS_CXX_RT=DIR` points at a build of LLVM's runtimes for rustos
/// (`tools/cxxrt/build.sh`: `DIR/lib/libc++.a`, `DIR/include/c++/v1`). Compiles
/// `user/cxxtest/cxxtest.cpp` and links it statically. Returns the program, if built.
fn build_cxxtest(libdir: &Path, bindir: &Path) {
    let Some(rt) = env::var_os("RUSTOS_CXX_RT").map(PathBuf::from) else { return };
    let obj = root().join("target/user-so/c-obj");
    fs::create_dir_all(&obj).unwrap();
    let mut cc = Command::new("clang++");
    cc.arg(format!("-ffile-prefix-map={}=/rust_os", root().display()));
    cc.args(["--target=x86_64-unknown-none-elf", "-std=c++20", "-O1", "-fPIE", "-fexceptions", "-frtti", "-nostdinc++", "-nostdlibinc", "-isystem"])
        .arg(rt.join("include/c++/v1"))
        .arg("-isystem")
        .arg(root().join("programs/runtime/rlibc/include"))
        .arg("-c")
        .arg(root().join("user/cxxtest/cxxtest.cpp"))
        .arg("-o")
        .arg(obj.join("cxxtest.o"));
    run(&mut cc);
    // Linked with rld: it keeps the unwind tables the C++ runtime needs.
    run(Command::new(rld_path())
        .args(["-pie", "--no-dynamic-linker", "-z", "norelro", "--gc-sections", "-e", "_start"])
        .arg(libdir.join("crt1.o"))
        .arg(obj.join("cxxtest.o"))
        .arg("-L")
        .arg(rt.join("lib"))
        .arg("-L")
        .arg(libdir)
        .args(["-l:libc++.a", "-l:libunwind.a", "-l:libc.a", "-o"])
        .arg(bindir.join("cxxtest")));
}

/// Build the shared objects and dynamically linked programs; returns a directory with `lib/`
/// and `bin/` to merge into the initramfs.
fn build_dynamic() -> PathBuf {
    let out = root().join("target/user-dyn");
    let (libdir, bindir) = (out.join("lib"), out.join("bin"));
    fs::create_dir_all(&libdir).unwrap();
    fs::create_dir_all(&bindir).unwrap();
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let lld = rust_lld();
    for (pkg, soname, flags, extra) in SHARED_LIBS {
        let tdir = root().join("target/user-so").join(pkg);
        run(Command::new(&cargo)
            .current_dir(root())
            .args(["build", "--release", "--target", TARGET, "--package", pkg, "--target-dir"])
            .arg(&tdir)
            .env("RUSTFLAGS", flags)
            .env("RUSTC_BOOTSTRAP", "1") // #[thread_local] in the plug fixture
            .env("CARGO_PROFILE_RELEASE_LTO", "false"));
        let archive = tdir.join(TARGET).join("release").join(format!("lib{pkg}.a"));
        let mut l = Command::new(&lld);
        l.args(["-flavor", "gnu", "-shared", "-Bsymbolic", "--hash-style=gnu", "--strip-all", "-z", "norelro", "-soname", soname]);
        l.args(*extra).arg("-L").arg(&libdir);
        l.arg("--whole-archive").arg(&archive).arg("--no-whole-archive").arg("-o").arg(libdir.join(soname));
        run(&mut l);
    }
    build_rlibc(&libdir, &bindir);
    build_cxxtest(&libdir, &bindir);
    if !DYN_PROGRAMS.is_empty() {
        let tdir = root().join("target/user-dynprog");
        let mut cmd = Command::new(&cargo);
        cmd.current_dir(root()).args(["build", "--release", "--target", TARGET, "--target-dir"]).arg(&tdir);
        for p in DYN_PROGRAMS {
            cmd.args(["--package", p]);
        }
        cmd.env(
            "RUSTFLAGS",
            format!(
                "-C relocation-model=pie -C link-arg=-pie -C link-arg=--dynamic-linker=/lib/ld-rustos.so -C link-arg=-znorelro -C link-arg=-L{} -C link-arg=-l:libplug.so -C link-arg=-l:ld-rustos.so{}",
                libdir.display(),
                rust_flags_linker()
            ),
        );
        run(&mut cmd);
        for p in DYN_PROGRAMS {
            fs::copy(tdir.join(TARGET).join("release").join(p), bindir.join(p)).unwrap();
        }
    }
    out
}

/// `no_std` programs linked as position-independent executables (see `user/pie`).
const PIE_PROGRAMS: &[&str] = &["pie"];

/// Files of the test packages (`user/`, `userstd/`) that only exist in test builds (selftest /
/// hwtest / stress images), never in production.
const TEST_ONLY: &[&str] = &[
    "stdtest", "pie", "dyntest", "dltest", "libcmix", "ctest-static", "ctest-dyn", "libplug.so", "libplug2.so", "libstdplug.so", "cfork-static", "cfork-dyn", "cxxtest",
    "hello", "hello-std",
];

/// Assemble target/initramfs.tar from `rootfs/` plus everything the packages build: programs in
/// `/bin`, shared libraries in `/lib` (programs.rs).
///
/// `tests` adds the test programs (`stdtest`); production images leave them out.
/// Mozilla's root certificates, where C programs (libcurl with OpenSSL, the web browser) look
/// for them; the OS's own TLS library reads the directory too.
fn install_certificates(stage: &Path) {
    let certs = stage.join("etc/ssl/certs");
    fs::create_dir_all(&certs).unwrap();
    fs::copy(sources::fetch("cacert"), certs.join("ca-certificates.crt")).unwrap_or_else(|e| die(&format!("cacert: {e}")));
}

/// The GUI's fonts, unmodified from the pinned DejaVu release, with their license (ADR 0024).
fn install_fonts(stage: &Path) {
    let archive = sources::fetch("dejavu-fonts");
    let unpacked = root().join("target/fonts");
    let _ = fs::remove_dir_all(&unpacked);
    fs::create_dir_all(&unpacked).unwrap();
    run(Command::new("tar").arg("-xjf").arg(&archive).arg("--strip-components=1").arg("-C").arg(&unpacked));
    let fonts = stage.join("usr/share/fonts/dejavu");
    fs::create_dir_all(&fonts).unwrap();
    for name in ["DejaVuSans.ttf", "DejaVuSans-Bold.ttf", "DejaVuSansMono.ttf", "DejaVuSansMono-Bold.ttf"] {
        fs::copy(unpacked.join("ttf").join(name), fonts.join(name)).unwrap_or_else(|e| die(&format!("{name}: {e}")));
    }
    fs::copy(unpacked.join("LICENSE"), fonts.join("LICENSE")).unwrap();
}

fn initramfs(tests: bool) -> PathBuf {
    let dynout = build_dynamic();
    let dynlib = dynout.join("lib");
    // The OS's own programs and libraries (all of them in every image), and the test programs.
    let mut built = programs::build_std(programs::STD_WORKSPACE, "programs", &dynlib);
    let mut test_programs = programs::build_std("userstd", "userstd", &dynlib);
    let (nostd, user_tests) = build_user();
    built.extend(nostd);
    test_programs.extend(user_tests);
    test_programs.extend(programs::scan_dynamic(&dynout));
    // Before anything is left out, so that a clash with a test program fails every build.
    programs::check_names(built.iter().chain(&test_programs));
    if !tests {
        test_programs.retain(|a| !TEST_ONLY.contains(&a.name()));
    }
    built.extend(test_programs);
    let stage = root().join("target/initramfs");
    let _ = fs::remove_dir_all(&stage);
    for d in ["bin", "lib"] {
        fs::create_dir_all(stage.join(d)).unwrap();
    }
    copy_tree(&root().join("rootfs"), &stage);
    programs::install(&stage, &built);
    set_etc_modes(&stage);
    // The user guide, readable on the machine.
    let doc = stage.join("usr/share/doc/rustos");
    fs::create_dir_all(&doc).unwrap();
    fs::copy(root().join("docs/USERGUIDE.md"), doc.join("USERGUIDE.md")).unwrap();
    install_fonts(&stage);
    install_certificates(&stage);
    // The project's license and the third-party notices (the full texts are on the root
    // filesystem, /usr/share/doc/rustos/licenses: rootimg::stage, ADR 0015).
    fs::copy(root().join("LICENSE"), doc.join("LICENSE")).unwrap();
    fs::copy(root().join("NOTICE"), doc.join("NOTICE")).unwrap();
    if !tests {
        // The kernel selftest's shell script is test data.
        let _ = fs::remove_file(stage.join("etc/selftest.sh"));
    }
    // Link inputs for the on-target linker test (`rld`): the C test objects and libc.a.
    if tests {
        let d = stage.join("lib/rld-test");
        fs::create_dir_all(&d).unwrap();
        for (from, to) in [
            (dynout.join("lib/crt1.o"), "crt1.o"),
            (dynout.join("lib/libc.a"), "libc.a"),
            (root().join("target/user-so/c-obj/ctest-static.o"), "ctest.o"),
            (root().join("target/user-so/c-obj/cfork-static.o"), "cfork.o"),
            (root().join("target/user-so/c-obj/ctest-dyn.o"), "ctest-dyn.o"),
        ] {
            fs::copy(from, d.join(to)).unwrap();
        }
        // The `no_std` shared-library archives, stripped (11 MiB each otherwise; the initramfs
        // has to fit the kernel heap). `compiler_builtins` is identical in all of them, so it
        // is split off into one shared `libcb.a`.
        let mut cb: Vec<PathBuf> = Vec::new();
        for (pkg, name) in [("ld", "libld.a"), ("plug", "libplug.a"), ("plug2", "libplug2.a")] {
            let src = root().join(format!("target/user-so/{pkg}/{TARGET}/release/{name}"));
            let tmp = root().join(format!("target/user-so/reduced-{pkg}"));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).unwrap();
            run(Command::new("ar").arg("x").arg(&src).current_dir(&tmp));
            let mut all: Vec<PathBuf> = fs::read_dir(&tmp).unwrap().flatten().map(|e| e.path()).collect();
            all.sort();
            let (builtins, keep): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| p.file_name().unwrap().to_string_lossy().starts_with("compiler_builtins"));
            if cb.is_empty() {
                cb = builtins;
            }
            for k in &keep {
                run(Command::new("strip").arg("--strip-debug").arg(k));
            }
            let out = d.join(name);
            let _ = fs::remove_file(&out);
            run(Command::new("ar").arg("crs").arg(&out).args(&keep));
        }
        for k in &cb {
            run(Command::new("strip").arg("--strip-debug").arg(k));
        }
        let out = d.join("libcb.a");
        let _ = fs::remove_file(&out);
        run(Command::new("ar").arg("crs").arg(&out).args(&cb));
    }
    let tar = root().join("target/initramfs.tar");
    write_tar(&stage, &tar);
    tar
}

/// Modes in the staged `/etc` that git does not carry: `/etc/shadow` is readable by root only.
fn set_etc_modes(stage: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for (f, mode) in [("etc/shadow", 0o600), ("etc/skel", 0o755)] {
        if stage.join(f).exists() {
            fs::set_permissions(stage.join(f), fs::Permissions::from_mode(mode)).unwrap();
        }
    }
}

/// Pack the tree `dir` into the ustar archive `out` (directories first, names sorted, owned by
/// root, modes from the files). Written by `crates/ustar`, not a host `tar`, so the same code
/// can run on rust_os.
pub fn write_tar(dir: &Path, out: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fn walk(b: &mut ustar::Builder, base: &Path, rel: &str) {
        let mut entries: Vec<_> = fs::read_dir(base.join(rel)).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let meta = fs::symlink_metadata(e.path()).unwrap();
            let mode = meta.permissions().mode();
            let r = if meta.file_type().is_symlink() {
                b.symlink(&path, &fs::read_link(e.path()).unwrap().to_string_lossy())
            } else if meta.is_dir() {
                b.dir(&path, mode).map(|_| walk(b, base, &path))
            } else {
                b.file(&path, mode, &fs::read(e.path()).unwrap())
            };
            r.unwrap_or_else(|err| die(&format!("initramfs: cannot pack {path}: {err:?}")));
        }
    }
    let mut b = ustar::Builder::new();
    walk(&mut b, dir, "");
    fs::write(out, b.finish()).unwrap_or_else(|e| die(&format!("{}: {e}", out.display())));
}

fn copy_tree(from: &Path, to: &Path) {
    if !from.exists() {
        return;
    }
    for e in fs::read_dir(from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        let t = e.file_type().unwrap();
        if t.is_symlink() {
            // Kept as links (their targets are paths on rust_os, not on the host).
            let _ = fs::remove_file(&dest);
            std::os::unix::fs::symlink(fs::read_link(e.path()).unwrap(), &dest).unwrap();
        } else if t.is_dir() {
            fs::create_dir_all(&dest).unwrap();
            copy_tree(&e.path(), &dest);
        } else {
            fs::copy(e.path(), &dest).unwrap();
            // Linux clears set-user-id when the copy is written: restore the exact mode.
            fs::set_permissions(&dest, e.metadata().unwrap().permissions()).unwrap();
        }
    }
}

/// Limine's UEFI loader, built from source (tools/limine/build.sh, ADR 0015): the directory with
/// `BOOTX64.EFI`. `$RUSTOS_LIMINE_DIR` (the Docker image sets it), else `target/limine-uefi`,
/// built on first use. (`target/limine` of older trees is the prebuilt binary branch: unused.)
pub fn limine_dir() -> PathBuf {
    env::var_os("RUSTOS_LIMINE_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target/limine-uefi"))
}

fn fetch_limine() -> PathBuf {
    let dir = limine_dir();
    if env::var_os("RUSTOS_LIMINE_DIR").is_none() && !dir.join("BOOTX64.EFI").exists() {
        run(Command::new(root().join("tools/limine/build.sh")).arg(&dir));
    }
    dir
}

/// Run a build script of `tools/` with arguments.
fn tool(script: &str, args: &[&str]) {
    run(Command::new(root().join(script)).args(args).current_dir(root()));
}

fn image(release: bool, features: &str) -> PathBuf {
    let kernel = build(release, features);
    let limine = fetch_limine();
    let esp = root().join("target/esp");
    let _ = fs::remove_dir_all(&esp);
    fs::create_dir_all(esp.join("EFI/BOOT")).unwrap();
    fs::create_dir_all(esp.join("boot")).unwrap();
    fs::copy(limine.join("BOOTX64.EFI"), esp.join("EFI/BOOT/BOOTX64.EFI"))
        .unwrap_or_else(|e| die(&format!("missing BOOTX64.EFI in limine checkout: {e}")));
    // Kernel command line: RUSTOS_CMDLINE, or "forcetsc" for self-test builds (QEMU's TCG CPU
    // has no invariant TSC, but the precise clock path should still be exercised).
    let mut conf = fs::read_to_string(root().join("limine.conf")).unwrap();
    let cmdline = std::env::var("RUSTOS_CMDLINE").unwrap_or_else(|_| if features.contains("selftest") { "forcetsc".into() } else { String::new() });
    if !cmdline.is_empty() {
        conf.push_str(&format!("    cmdline: {cmdline}\n"));
    }
    fs::write(esp.join("limine.conf"), conf).unwrap();
    fs::copy(kernel, esp.join("boot/kernel")).unwrap();
    fs::copy(initramfs(!features.is_empty()), esp.join("boot/initramfs.tar")).unwrap();
    esp
}

/// The UEFI firmware for QEMU: `OVMF_CODE` + `OVMF_VARS` (your own firmware), else the OVMF built
/// from the pinned edk2 source by `cargo xtask ovmf` (tools/edk2/build.sh, ADR 0015) in
/// `$RUSTOS_OVMF_DIR` or `target/ovmf`. Host firmware packages are not searched: the build
/// should not depend on what the machine happens to have installed.
fn find_ovmf() -> (PathBuf, PathBuf) {
    let code_env = env::var("OVMF_CODE").ok().map(PathBuf::from);
    let vars_env = env::var("OVMF_VARS").ok().map(PathBuf::from);
    if let (Some(c), Some(v)) = (code_env, vars_env) {
        return (c, v);
    }
    let d = env::var_os("RUSTOS_OVMF_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target/ovmf"));
    let (c, v) = (d.join("OVMF_CODE.fd"), d.join("OVMF_VARS.fd"));
    if c.exists() && v.exists() {
        return (c, v);
    }
    die(&format!(
        "OVMF firmware not found in {}: build it from source with `cargo xtask ovmf` (needs gcc, nasm, iasl, uuid-dev; \
         or `tools/docker/run.sh ovmf`), or set OVMF_CODE and OVMF_VARS to your own firmware",
        d.display()
    ))
}

fn qemu_dir() -> PathBuf {
    let d = root().join("target/qemu");
    fs::create_dir_all(&d).unwrap();
    d
}

/// Run the host-side RFS tool (`tools/rfstool`), returning its success.
fn rfstool(args: &[&str]) -> bool {
    let mut cmd = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root()).args(["run", "--quiet", "--package", "rfstool", "--"]).args(args);
    cmd.status().unwrap_or_else(|e| die(&format!("failed to spawn {cmd:?}: {e}"))).success()
}

/// Common QEMU command line: firmware, the ESP tree `esp` (from `image()`) as a FAT drive, the
/// root disk `disk` on virtio, the debug-exit device.
fn qemu_base(esp: &Path, disk: &Path) -> Command {
    // RUSTOS_HOSTFWD="HOSTPORT:GUESTPORT ...": reach the guest's servers from this machine.
    let forwards: Vec<(u16, u16)> = env::var("RUSTOS_HOSTFWD")
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|f| !f.is_empty())
        .map(|f| {
            f.split_once(':')
                .and_then(|(h, g)| Some((h.parse().ok()?, g.parse().ok()?)))
                .unwrap_or_else(|| die(&format!("RUSTOS_HOSTFWD: '{f}' is not HOSTPORT:GUESTPORT")))
        })
        .collect();
    qemu_base_with(esp, disk, &forwards)
}

/// `qemu_base` with `(host port, guest port)` pairs forwarded from the host's loopback.
fn qemu_base_with(esp: &Path, disk: &Path, forwards: &[(u16, u16)]) -> Command {
    let (code, vars) = find_ovmf();
    let vars_copy = root().join("target/ovmf_vars.fd");
    fs::copy(vars, &vars_copy).unwrap();

    let mut cmd = Command::new("qemu-system-x86_64");
    // Number of virtual CPUs; override with RUSTOS_SMP=1 to debug without SMP.
    let smp = std::env::var("RUSTOS_SMP").unwrap_or_else(|_| "4".into());
    // Guest RAM; RUSTOS_MEM=6G exercises memory above 4 GiB.
    let mem = std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "256M".into());
    cmd.args(["-machine", "q35", "-m", &mem, "-smp", &smp]).args(accel_args())
        .args(if std::env::var_os("RUSTOS_REBOOT").is_some() { None } else { Some("-no-reboot") })
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,readonly=on,file={}", code.display()))
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars_copy.display()))
        .arg("-drive")
        .arg(format!("format=raw,file=fat:rw:{}", esp.display()))
        .args(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"])
        .arg("-drive")
        .arg(format!("if=none,id=disk0,format=raw,file={}", disk.display()))
        .args(["-device", "virtio-blk-pci,drive=disk0,disable-legacy=on"])
        .args(["-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0"])
        // The same driver family as the Intel NICs of real laptops, on QEMU's built-in NAT
        // network (DHCP, a gateway that answers ping).
        .arg("-nic")
        .arg(forwards.iter().fold(String::from("user,model=e1000e"), |nic, (host, guest)| format!("{nic},hostfwd=tcp:127.0.0.1:{host}-:{guest}")));
    // Extra QEMU arguments, e.g. RUSTOS_QEMU_EXTRA="-global i8042.... " (whitespace separated).
    if let Ok(extra) = std::env::var("RUSTOS_QEMU_EXTRA") {
        cmd.args(extra.split_whitespace());
    }
    cmd
}

/// Foreground run: serial on this terminal.
fn qemu(release: bool, gdb: bool, headless: bool) {
    let esp = image(release, "");
    let mut cmd = qemu_base(&esp, &rootimg::dev_disk(&esp));
    cmd.args(["-serial", "stdio"]);
    if headless {
        cmd.args(["-display", "none"]);
    }
    if gdb {
        cmd.args(["-s", "-S"]);
        eprintln!("xtask: waiting for GDB on :1234 (gdb -ex 'target remote :1234')");
    }
    // isa-debug-exit returns (code << 1) | 1, so a non-zero status is expected there.
    let _ = cmd.status().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
}

/// A VM someone uses by hand has to hold the web browser, which the tests' 256M does not.
fn interactive_memory() {
    if std::env::var_os("RUSTOS_MEM").is_none() && rootimg::webkit_dir().join("browser").exists() {
        // SAFETY: single-threaded at this point.
        unsafe { std::env::set_var("RUSTOS_MEM", "2G") };
    }
}

/// Background run: QEMU daemonizes, serial goes to target/qemu/serial.log,
/// the HMP monitor listens on target/qemu/monitor.sock, GDB stub on :1234.
fn start(release: bool, gdb_wait: bool) {
    interactive_memory();
    stop();
    let d = qemu_dir();
    let serial = d.join("serial.log");
    let _ = fs::remove_file(&serial);
    let esp = image(release, "");
    let mut cmd = qemu_base(&esp, &rootimg::dev_disk(&esp));
    cmd.args(["-display", "none", "-daemonize", "-s"])
        .arg("-pidfile").arg(d.join("qemu.pid"))
        .arg("-serial").arg(format!("file:{}", serial.display()))
        .arg("-monitor")
        .arg(format!("unix:{},server,nowait", d.join("monitor.sock").display()));
    if gdb_wait {
        cmd.arg("-S");
    }
    run(&mut cmd);
    println!("qemu started; serial: {}", serial.display());
}

/// Boot the kernel built with the `selftest` feature once and check the exit code.
fn boot_selftest(esp: &Path, disk: &Path) {
    use std::time::{Duration, Instant};
    let mut cmd = qemu_base(esp, disk);
    cmd.args(["-display", "none", "-serial", "stdio"]);
    let mut child = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            // isa-debug-exit: (code << 1) | 1 -> Success(0x10) = 33, Failed(0x11) = 35.
            match status.code() {
                Some(33) => return,
                Some(35) => die("selftest FAILED"),
                other => die(&format!("selftest ended unexpectedly: {other:?}")),
            }
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            die("selftest timed out");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Run `rfstool <args>` and capture stdout (for checking the disk from the host).
fn rfstool_output(args: &[&str]) -> String {
    let out = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root())
        .args(["run", "--quiet", "--package", "rfstool", "--"])
        .args(args)
        .output()
        .unwrap_or_else(|e| die(&format!("failed to run rfstool: {e}")));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Self-tests: boot twice from a fresh root disk (the whole system on it, ADR 0012). The in-kernel
/// tests increment a counter file (`/var/boots`) each boot; between boots the host checks the image
/// with `fsck` and reads the counter, proving that the root persists across reboots and that the
/// kernel leaves a consistent volume.
fn test(release: bool) {
    let esp = image(release, "selftest");
    let disk = rootimg::disk("test-disk.img", &esp, rootimg::toolchain_wanted(false), None);
    let img = disk.to_str().unwrap();
    for boot in 1..=2 {
        boot_selftest(&esp, &disk);
        if !rfstool(&["fsck", img]) {
            die(&format!("root disk is inconsistent after boot {boot}"));
        }
        let counter = rfstool_output(&["cat", img, "/var/boots"]);
        if counter.trim() != boot.to_string() {
            die(&format!("boot counter on disk (/var/boots) is {:?} after boot {boot}", counter.trim()));
        }
    }
    println!("xtask: selftest PASSED (2 boots from the root disk, persistent and consistent)");
}

/// Memory stress: boot the normal image headless, run `stdtest memstress SECS THREADS` from the
/// shell (threads map, touch, verify and unmap in a loop), and check that it ends cleanly and the
/// kernel is still alive afterwards. `cargo xtask stress --secs 300 --threads 8`.
/// Crash-consistency test: boot, run the `fsstress` workload on the root disk (`/var/tmp`), kill QEMU at a random
/// moment (no shutdown, no sync), then check the image. Each check runs on a copy (the host
/// replays the journal into the copy); the original is booted again, so the kernel's own replay
/// is exercised too, before the next kill.
fn crash_test(release: bool, rounds: u64) {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    let esp = image(release, "testbin");
    let disk = rootimg::disk("crash-disk.img", &esp, false, None);
    let copy = root().join("target/crash-check.img");
    let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
    println!("xtask: crash test, {rounds} rounds (seed {seed})");
    for round in 1..=rounds {
        let mut cmd = qemu_base(&esp, &disk);
        cmd.args(["-display", "none", "-serial", "stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
        let out = Arc::new(Mutex::new(String::new()));
        let (o2, mut so) = (out.clone(), child.stdout.take().unwrap());
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = so.read(&mut buf) {
                if n == 0 {
                    break;
                }
                o2.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        let mut stdin = child.stdin.take().unwrap();
        let end = Instant::now() + Duration::from_secs(90);
        let mut up = false;
        while Instant::now() < end {
            {
                let o = out.lock().unwrap();
                if o.contains("KERNEL PANIC") {
                    let tail: Vec<&str> = o.lines().rev().take(25).collect();
                    for l in tail.iter().rev() {
                        println!("  | {}", l.trim_end());
                    }
                    let _ = child.kill();
                    die(&format!("crash test: kernel panic in round {round} (probably while recovering)"));
                }
                if o.contains(PROMPT_MARK) {
                    up = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !up {
            let _ = child.kill();
            die(&format!("crash test: the shell never came up in round {round}"));
        }
        let _ = stdin.write_all(b"stdtest fsstress 3600\r");
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let delay = 300 + seed % 5000;
        std::thread::sleep(Duration::from_millis(delay));
        let _ = child.kill(); // power loss: SIGKILL, nothing is flushed
        let _ = child.wait();
        let _ = reader.join();
        fs::copy(&disk, &copy).unwrap();
        if !rfstool(&["fsck", copy.to_str().unwrap()]) {
            die(&format!("crash test: image inconsistent after kill #{round} (killed {delay} ms after the workload started); image kept at {}", disk.display()));
        }
        println!("xtask: round {round}/{rounds}: killed after {delay} ms, image consistent");
    }
    // Final: let the kernel mount the last dirty image and shut down cleanly.
    let mut cmd = qemu_base(&esp, &disk);
    cmd.args(["-display", "none", "-serial", "stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
    let mut so = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let out = Arc::new(Mutex::new(String::new()));
    let o2 = out.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = so.read(&mut buf) {
            if n == 0 {
                break;
            }
            o2.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let end = Instant::now() + Duration::from_secs(90);
    while Instant::now() < end && !out.lock().unwrap().contains(PROMPT_MARK) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = stdin.write_all(b"poweroff\r");
    std::thread::sleep(Duration::from_secs(3));
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    if !rfstool(&["fsck", disk.to_str().unwrap()]) {
        die("crash test: image inconsistent after the final clean boot");
    }
    println!("xtask: crash test PASSED ({rounds} random kills)");
}

fn stress(release: bool, secs: u64, threads: u64) {
    use std::io::{Read, Write};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    let esp = image(release, "testbin");
    let disk = rootimg::disk("stress-disk.img", &esp, false, None);
    let mut cmd = qemu_base(&esp, &disk);
    cmd.args(["-display", "none", "-serial", "stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));
    let out = Arc::new(Mutex::new(String::new()));
    let reader = {
        let (out, mut so) = (out.clone(), child.stdout.take().unwrap());
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = so.read(&mut buf) {
                if n == 0 {
                    break;
                }
                out.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        })
    };
    let mut stdin = child.stdin.take().unwrap();
    let wait_for = |what: &str, limit: Duration| {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            let o = out.lock().unwrap();
            if o.contains(what) {
                return true;
            }
            if o.contains("KERNEL PANIC") {
                return false;
            }
            drop(o);
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    };
    if !wait_for(PROMPT_MARK, Duration::from_secs(60)) && !wait_for("sh", Duration::from_secs(1)) {
        let _ = child.kill();
        die("stress: the shell never came up");
    }
    std::thread::sleep(Duration::from_secs(2));
    println!("xtask: running memstress for {secs}s on {threads} threads");
    let _ = stdin.write_all(format!("stdtest memstress {secs} {threads}\r").as_bytes());
    let ok = wait_for("memstress: ok", Duration::from_secs(secs * 4 + 120));
    let log = out.lock().unwrap().clone();
    let _ = stdin.write_all(b"poweroff\r");
    std::thread::sleep(Duration::from_secs(2));
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    for line in log.lines().filter(|l| l.contains("stress:") || l.contains("oom:") || l.contains("PANIC") || l.contains("panicked")) {
        println!("  {}", line.trim());
    }
    if !ok {
        let lines: Vec<&str> = log.lines().collect();
        for l in &lines[lines.len().saturating_sub(25)..] {
            println!("  | {}", l.trim_end());
        }
        die("stress FAILED (no \"memstress: ok\"); see the output above");
    }
    println!("xtask: stress PASSED");
}

fn monitor_sock() -> PathBuf {
    qemu_dir().join("monitor.sock")
}

/// Send one HMP command to the running VM and return its output.
fn monitor(command: &str) -> String {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    let mut s = UnixStream::connect(monitor_sock())
        .unwrap_or_else(|e| die(&format!("cannot reach monitor (is `cargo xtask start` running?): {e}")));
    s.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    // Drain banner, then send command and drain the reply until quiet.
    let drain = |s: &mut UnixStream, out: &mut Vec<u8>, buf: &mut [u8]| {
        while let Ok(n) = s.read(buf) {
            if n == 0 { break; }
            out.extend_from_slice(&buf[..n]);
        }
    };
    drain(&mut s, &mut out, &mut buf);
    out.clear();
    s.write_all(format!("{command}\n").as_bytes()).unwrap();
    drain(&mut s, &mut out, &mut buf);
    // Strip ANSI escapes and carriage returns from the readline-style echo.
    let text = String::from_utf8_lossy(&out).replace('\r', "");
    let mut clean = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            while let Some(n) = chars.next() {
                if n.is_ascii_alphabetic() { break; }
            }
        } else {
            clean.push(c);
        }
    }
    clean
}

fn stop() {
    if monitor_sock().exists() {
        use std::io::Write;
        if let Ok(mut s) = std::os::unix::net::UnixStream::connect(monitor_sock()) {
            let _ = s.write_all(b"quit\n");
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    let _ = fs::remove_file(monitor_sock());
    let _ = fs::remove_file(qemu_dir().join("qemu.pid"));
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    let release = flag("--release");
    match args.first().map(String::as_str) {
        Some("build") => {
            let k = build(release, "");
            println!("built {}", k.display());
        }
        Some("limine") | Some("fetch-limine") => {
            let d = fetch_limine();
            println!("limine at {}", d.display());
        }
        Some("ovmf") => tool("tools/edk2/build.sh", &[]),
        Some("unwind") => {
            let src = String::from_utf8(
                Command::new(root().join("tools/llvm/src.sh")).output().unwrap_or_else(|e| die(&format!("tools/llvm/src.sh: {e}"))).stdout,
            )
            .unwrap();
            let out = stdport::unwind_dir();
            tool("tools/cxxrt/build.sh", &[src.trim(), "target/unwind-build", out.to_str().unwrap(), "libunwind"]);
        }
        Some("image") => {
            let e = image(release, "");
            println!("esp at {}", e.display());
        }
        Some("fetch") => sources::main(&args[1..]),
        Some("notice") => licenses::notice(flag("--check")),
        Some("patch") => patches::main(&args[1..]),
        Some("patch-sums") => match &args[1..] {
            [c, a, b] => patches::write_sums(c, Path::new(a), Path::new(b)),
            _ => die("usage: cargo xtask patch-sums COMPONENT PRISTINE_TREE PATCHED_TREE"),
        },
        Some("toolchain") => {
            toolchain::stage();
        }
        Some("toolchain-test") => toolchain::test(),
        Some("llvm-test") => toolchain::llvm_test(),
        Some("jsc-test") => toolchain::jsc_test(),
        Some("webkit-deps-test") => toolchain::webkit_deps_test(),
        Some("webkit-render-test") => toolchain::webkit_render_test(),
        Some("webkit-browser-test") => toolchain::webkit_browser_test(),
        Some("vm-run") => toolchain::vm_run(&args[1..]),
        Some("rustc-test") => toolchain::rustc_test(),
        Some("cargo-test") => toolchain::cargo_test(),
        Some("ws-test") => toolchain::ws_test(),
        Some("selfimage-test") => toolchain::selfimage_test(),
        Some("std-setup") => println!("patched std at {}", stdport::setup().display()),
        Some("std-build") => {
            let lib = build_dynamic().join("lib");
            for (workspace, target) in [(programs::STD_WORKSPACE, "programs"), ("userstd", "userstd")] {
                for a in programs::build_std(workspace, target, &lib) {
                    println!("/{:<24} {}", a.dest, a.src.display());
                }
            }
        }
        Some("run") => {
            interactive_memory();
            qemu(release, flag("--gdb"), flag("--headless"))
        }
        Some("test") => test(release),
        Some("stress") => {
            let num = |name: &str, default: u64| {
                args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map_or(default, |s| {
                    s.parse().unwrap_or_else(|_| die(&format!("{name} takes a number")))
                })
            };
            stress(release, num("--secs", 60), num("--threads", 8));
        }
        Some("crash-test") => {
            let n = args.iter().position(|a| a == "--rounds").and_then(|i| args.get(i + 1)).map_or(10, |s| {
                s.parse().unwrap_or_else(|_| die("--rounds takes a number"))
            });
            crash_test(release, n);
        }
        Some("fsck") => {
            let img = args.get(1).map(PathBuf::from).unwrap_or_else(|| root().join("target/root.img"));
            if !rfstool(&["fsck", img.to_str().unwrap()]) {
                exit(1);
            }
        }
        Some("usb") => {
            usb::build_image(size_arg(&args), true);
        }
        Some("installer") => {
            installer::build_image(size_arg(&args), true);
        }
        Some("hwtest-installer") => {
            installer::build_hwtest_image(size_arg(&args), true);
        }
        Some("hwtest-installer-run") => installer::qemu_run_hwtest(flag("--headless")),
        Some("hwtest-installer-test") => installer::hwtest_test(),
        Some("hwtest-report") => installer::hwtest_report(args.get(1).map(String::as_str)),
        Some("installer-run") => installer::qemu_run(flag("--headless"), flag("--target-only"), flag("--fresh")),
        Some("installer-test") => installer::test(),
        Some("usb-run") => usb::run(flag("--headless")),
        Some("usb-fsck") => usb::fsck(),
        Some("usb-test") => usb::test(),
        Some("kupdate-test") => usb::kupdate_test(),
        Some("telnet-test") => remote::test(),
        Some("tls-test") => tlstest::test(),
        Some("cargo-fetch-test") => cargofetchtest::test(),
        Some("audio-test") => audiotest::test(),
        Some("sntp-test") => sntptest::test(),
        Some("ssh-test") => sshtest::test(),
        Some("ssh-client-test") => sshclienttest::test(),
        Some("start") => start(release, flag("--gdb")),
        Some("stop") => stop(),
        Some("monitor") => {
            let cmd = args[1..].iter().filter(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>().join(" ");
            if cmd.is_empty() { die("usage: cargo xtask monitor <hmp command>, e.g. 'info registers'"); }
            print!("{}", monitor(&cmd));
        }
        Some("serial") => {
            let p = qemu_dir().join("serial.log");
            print!("{}", fs::read_to_string(&p).unwrap_or_else(|e| die(&format!("{}: {e}", p.display()))));
        }
        Some("screenshot") => {
            let out = qemu_dir().join("screen.ppm");
            monitor(&format!("screendump {}", out.display()));
            println!("{}", out.display());
        }
        _ => {
            eprintln!("usage: cargo xtask <build|fetch|patch|limine|ovmf|unwind|image|run|test|stress|fsck|std-setup|std-build|start|stop|monitor|serial|screenshot|usb|usb-run|usb-fsck|usb-test|installer|hwtest-installer|hwtest-installer-run|hwtest-installer-test|hwtest-report|telnet-test|tls-test|audio-test|sntp-test|ssh-test|ssh-client-test|cargo-fetch-test> [--release] [--gdb] [--headless]");
            exit(2);
        }
    }
}

/// `--size MiB` of the image commands (`None`: big enough for what goes on the image).
fn size_arg(args: &[String]) -> Option<u64> {
    args.iter().position(|a| a == "--size").and_then(|i| args.get(i + 1)).map(|s| s.parse().unwrap_or_else(|_| die("--size takes a number of MiB")))
}

/// `copy_tree` without build output and VCS directories: `target` and `.git` at any depth, and the
/// top-level Docker output (`dist/`, `dist-*/`, as `.gitignore` lists them; a `dist` deeper down,
/// say in `vendor/`, is source).
fn copy_tree_filtered(src: &Path, dst: &Path) {
    copy_tree_filtered_at(src, dst, true);
}

fn copy_tree_filtered_at(src: &Path, dst: &Path, top: bool) {
    for e in fs::read_dir(src).unwrap().flatten() {
        let name = e.file_name();
        let is_dir = e.file_type().unwrap().is_dir();
        if name == "target" || name == ".git" {
            continue;
        }
        if top && is_dir && (name == "dist" || name.to_string_lossy().starts_with("dist-")) {
            continue;
        }
        let to = dst.join(&name);
        if is_dir {
            fs::create_dir_all(&to).unwrap();
            copy_tree_filtered_at(&e.path(), &to, false);
        } else {
            fs::copy(e.path(), &to).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_copy_skips_top_level_build_output_only() {
        let base = env::temp_dir().join(format!("xtask-copy-filtered-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        for d in ["dist", "dist-docker", "target", ".git", "vendor/dist", "vendor/foo/target", "kernel", "distro"] {
            fs::create_dir_all(src.join(d)).unwrap();
            fs::write(src.join(d).join("f"), b"x").unwrap();
        }
        fs::write(src.join("dist.txt"), b"x").unwrap();
        fs::create_dir_all(&dst).unwrap();
        copy_tree_filtered(&src, &dst);
        let has = |p: &str| dst.join(p).exists();
        assert!(!has("dist") && !has("dist-docker") && !has("target") && !has(".git"));
        assert!(!has("vendor/foo/target"));
        assert!(has("vendor/dist/f"), "a like-named directory deeper down is source");
        assert!(has("kernel/f") && has("distro/f") && has("dist.txt"));
        let _ = fs::remove_dir_all(&base);
    }
}
