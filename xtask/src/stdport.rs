//! Build support for the Rust `std` port (M9).
//!
//! The port is a set of new files under `std-port/sys/` and `std-port/os/` that are copied into a
//! private copy of the toolchain's `rust-src` (`target/rustos-std/library`), plus the edits that
//! wire `target_os = "rustos"` into std's `cfg_select!` chains, kept as patch files in
//! `patches/rust-std/` (ADR 0015). `-Zbuild-std` then compiles that patched tree for the custom
//! target `std-port/x86_64-unknown-rustos.json`.
//!
//! Every upstream file is checked against its pinned pristine hash before patching and its
//! expected hash after (`patches/rust-std/SHA256SUMS`), so a toolchain whose std drifted fails
//! loudly instead of silently building the wrong thing. To change an edit: set up the tree, edit
//! it, and regenerate the patch with `tools/patches/mkpatch.sh` + `cargo xtask patch-sums`.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{die, root, run};

pub const TARGET_JSON: &str = "std-port/x86_64-unknown-rustos.json";

fn stage() -> PathBuf {
    root().join("target/rustos-std")
}

fn library() -> PathBuf {
    stage().join("library")
}

fn sysroot() -> PathBuf {
    let out = Command::new("rustc").args(["--print", "sysroot"]).output().unwrap_or_else(|e| die(&format!("rustc: {e}")));
    PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
}

fn rustc_version() -> String {
    let out = Command::new("rustc").arg("-vV").output().unwrap_or_else(|e| die(&format!("rustc: {e}")));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

pub fn hash_tree(dir: &Path, h: &mut DefaultHasher) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            hash_tree(&p, h);
        } else {
            p.strip_prefix(root()).unwrap().hash(h);
            fs::read(&p).unwrap().hash(h);
        }
    }
}

/// Hash of everything that determines the patched library: toolchain + port sources + this file.
pub fn fingerprint() -> String {
    let mut h = DefaultHasher::new();
    rustc_version().hash(&mut h);
    hash_tree(&root().join("std-port/sys"), &mut h);
    hash_tree(&root().join("std-port/os"), &mut h);
    crate::patches::fingerprint("rust-std", &mut h);
    fs::read(unwind_lib().join("libunwind.a")).unwrap().hash(&mut h);
    fs::read(root().join("xtask/src/stdport.rs")).unwrap().hash(&mut h);
    fs::read(root().join("crates/abi/src/lib.rs")).unwrap().hash(&mut h);
    fs::read(root().join("crates/dynlink/src/lib.rs")).unwrap().hash(&mut h);
    fs::read(root().join("crates/dns/src/lib.rs")).unwrap().hash(&mut h);
    format!("{:016x}", h.finish())
}

/// The unwinder (`libunwind.a`, LLVM's libunwind for rust_os) is built from source by
/// `tools/cxxrt/build.sh SRC BUILD OUT libunwind` (std-port/lib/README.md); this is its install
/// directory: `$RUSTOS_UNWIND_DIR`, default `target/unwind` (`lib/libunwind.a`, `llvm-version`).
pub fn unwind_dir() -> PathBuf {
    std::env::var_os("RUSTOS_UNWIND_DIR").map(PathBuf::from).unwrap_or_else(|| root().join("target/unwind"))
}

/// The directory with `libunwind.a` (the `-L native=` of every std build).
pub fn unwind_lib() -> PathBuf {
    let d = unwind_dir().join("lib");
    if !d.join("libunwind.a").exists() {
        die(&format!(
            "{} is missing: build it from LLVM source with `cargo xtask unwind` (or tools/cxxrt/build.sh LLVM_SRC BUILD {} libunwind; see std-port/lib/README.md)",
            d.join("libunwind.a").display(),
            unwind_dir().display()
        ));
    }
    d
}

/// The unwinder's LLVM version (`llvm-version`, written by tools/cxxrt/build.sh from the LLVM
/// source it built) must be the one the toolchain's rustc is built with.
fn check_unwinder_version() {
    let want = rustc_version().lines().find_map(|l| l.strip_prefix("LLVM version: ").map(str::to_string)).unwrap_or_default();
    let lib = unwind_lib();
    let have = fs::read_to_string(unwind_dir().join("llvm-version")).unwrap_or_else(|_| "unknown".into());
    if have.trim() != want.trim() {
        die(&format!("{}/libunwind.a is from LLVM {}, the toolchain uses LLVM {want}: rebuild it (std-port/lib/README.md)", lib.display(), have.trim()));
    }
}

/// Prepare `target/rustos-std/library` (idempotent; rebuilt when inputs change). Returns its path.
pub fn setup() -> PathBuf {
    check_unwinder_version();
    let lib = library();
    let stamp = stage().join("stamp");
    let fp = fingerprint();
    if fs::read_to_string(&stamp).ok().as_deref() == Some(fp.as_str()) {
        return lib;
    }
    let src = sysroot().join("lib/rustlib/src/rust/library");
    if !src.exists() {
        die("rust-src component missing: run `rustup component add rust-src`");
    }
    println!("xtask: preparing patched std in {}", lib.display());
    let _ = fs::remove_dir_all(stage());
    copy_dir(&src, &lib);
    // The edits to upstream files (patches/rust-std/*.patch) and the port's own files
    // (std-port/sys, std-port/os: the overlays), checked against patches/rust-std/SHA256SUMS.
    crate::patches::apply("rust-std", &lib);
    // The syscall ABI is shared verbatim with the kernel (minus the crate-level `no_std`).
    let abi = fs::read_to_string(root().join("crates/abi/src/lib.rs")).unwrap().replacen("#![no_std]\n", "", 1);
    fs::write(lib.join("std/src/sys/pal/rustos/abi.rs"), abi).unwrap();
    // And the DNS wire format of the resolver.
    let dns = fs::read_to_string(root().join("crates/dns/src/lib.rs")).unwrap();
    let dns = dns.split("#[cfg(test)]\nmod tests").next().unwrap();
    let dns = dns.replacen("#![cfg_attr(not(test), no_std)]\n", "", 1).replacen("#[cfg(test)]\nextern crate std;\n", "", 1);
    fs::write(lib.join("std/src/sys/pal/rustos/dns.rs"), dns).unwrap();
    // Likewise the self-relocation code (static-PIE start-up), without its host tests.
    let dl = fs::read_to_string(root().join("crates/dynlink/src/lib.rs")).unwrap();
    let dl = dl.split("#[cfg(test)]\nmod tests").next().unwrap().replacen("#![cfg_attr(not(test), no_std)]\n#[cfg(test)]\nextern crate std;\n", "", 1);
    fs::write(lib.join("std/src/sys/pal/rustos/dynlink.rs"), dl).unwrap();
    fs::write(&stamp, fp).unwrap();
    lib
}

/// Build every package of the `std` workspace in `workspace` (`programs/std`, `userstd`) into
/// `out`; returns the directory with the binaries and shared libraries. `libdir` holds
/// `ld-rustos.so` for the programs that link dynamically (env `RUSTOS_LIBDIR`).
pub fn build_workspace(workspace: &Path, out: &Path, libdir: &Path) -> PathBuf {
    let lib = setup();
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(workspace)
        .args(["build", "--release", "--workspace", "-Zbuild-std=std,panic_unwind", "-Zbuild-std-features=compiler-builtins-mem,panic-unwind", "-Zjson-target-spec"])
        .arg("--target")
        .arg(root().join(TARGET_JSON))
        .arg("--target-dir")
        .arg(out)
        // build-std is unstable; this is the documented hobby-OS escape hatch (see docs/adr/0001).
        .env("RUSTC_BOOTSTRAP", "1")
        .env("__CARGO_TESTS_ONLY_SRC_ROOT", &lib)
        .env("RUSTOS_LIBDIR", libdir)
        .env("RUSTFLAGS", rust_flags());
    run(&mut cmd);
    out.join("x86_64-unknown-rustos/release")
}

/// `RUSTOS_LINKER=rld` links the `std` programs with our own linker (`crates/rld`) instead of
/// `rust-lld`; that is how the linker gets exercised on real Rust programs. Programs are
/// static-PIE (the kernel picks the load base, `_start` relocates; ADR 0007); the target spec
/// says so (`relro-level: off`, no interpreter unless `--dynamic-linker` is given), so no link
/// arguments are needed. `-L` finds `libunwind.a` when build-std compiles the `unwind` crate.
pub fn rust_flags() -> String {
    format!("-L native={}{}", unwind_lib().display(), crate::rust_flags_linker())
}
