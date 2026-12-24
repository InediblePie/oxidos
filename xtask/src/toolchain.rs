//! The on-target toolchain tree (M18b, laid out as a rustc sysroot in M18f), installed as
//! `/usr/lib/rustos` on the root filesystem, plus `/usr/bin/{rustc,cargo}` links. `cargo xtask
//! toolchain` stages it in `target/toolchain`; which images carry it is decided by
//! `rootimg::toolchain_wanted` (installer images by default, `RUSTOS_TOOLCHAIN=0|1` overrides).
//!
//! ```text
//! bin/rustc, bin/cargo        the compilers built for rustos (tools/rustc/build*.sh), if built
//! lib/                        crt1.o libc.a libc.so
//! lib/rustlib/x86_64-unknown-rustos/lib/   std & co. (rlibs) for rustos programs
//! lib/rustlib/x86_64-unknown-rustos/bin/rust-lld -> /bin/rld   (the targets' linker)
//! lib/rustlib/x86_64-unknown-none/lib/     core/alloc for the kernel
//! lib/rustlib/src/rust/library/            patched std sources (for -Zbuild-std)
//! include/                    C headers of rlibc
//! targets/                    x86_64-unknown-rustos.json (the host-side spelling of the target)
//! examples/                   c-hello, std-hello (link with rld), rustc/ (sources for rustc-test)
//! ```
//!
//! rustc finds this sysroot from its own path (`/usr/lib/rustos/bin/rustc`), its host target is
//! `x86_64-unknown-rustos`, and both targets name `rust-lld` as linker, which rustc looks up in
//! the sysroot's tools directory: so `rustc main.rs` and `cargo build` need no options.
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{die, root, run, stdport};

/// In-OS location of the tree.
pub const PREFIX: &str = "/usr/lib/rustos";
const HOST: &str = "x86_64-unknown-rustos";

pub fn dir() -> PathBuf {
    root().join("target/toolchain")
}

fn copy_filtered(from: &Path, to: &Path, skip: &dyn Fn(&Path) -> bool) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if skip(&src) {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_filtered(&src, &dst, skip);
        } else if e.file_type().unwrap().is_file() {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

fn dir_size(p: &Path) -> u64 {
    fs::read_dir(p).map_or(0, |rd| {
        rd.flatten()
            .map(|e| {
                let t = e.file_type().unwrap();
                if t.is_dir() { dir_size(&e.path()) } else if t.is_file() { e.metadata().map_or(0, |m| m.len()) } else { 0 }
            })
            .sum()
    })
}

fn newest(found: Vec<PathBuf>) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = found.into_iter().filter(|p| p.is_file()).collect();
    found.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
    found.pop()
}

/// The rustc built for rustos by `tools/rustc/build.sh` (`RUSTC_MAIN` overrides), if any.
pub fn rustc_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RUSTC_MAIN") {
        return Some(PathBuf::from(p));
    }
    let dir = root().join("target/rustc-build/x86_64-unknown-rustos/release/build/rustc-main");
    newest(fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path().join("out/rustc_main")).collect())
}

/// The cargo built for rustos by `tools/rustc/build-cargo.sh` (`CARGO_MAIN` overrides), if any.
pub fn cargo_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CARGO_MAIN") {
        return Some(PathBuf::from(p));
    }
    newest(vec![root().join("target/cargo-build-rel/x86_64-unknown-rustos/release/cargo")])
}

/// Fail unless the compiler `bin` was built against the current std (`tools/rustc/build*.sh`
/// record it in `<bin>.std-stamp`). rustc and cargo link std statically: one built before a
/// change of std or of the syscall ABI (`crates/abi`) passes the kernel stale structures and
/// crashes on the machine, so it must never be installed.
pub fn check_built_against_current_std(name: &str, bin: &Path) {
    let stamp = PathBuf::from(format!("{}.std-stamp", bin.display()));
    let built = fs::read_to_string(&stamp).unwrap_or_default();
    if built.trim() != stdport::fingerprint() {
        let script = if name == "cargo" { "tools/rustc/build-cargo.sh" } else { "tools/rustc/build.sh" };
        die(&format!(
            "{name} for rust_os ({}) was built against {} std than the current one (std-port or the syscall ABI in crates/abi changed since).\n\
             Rebuild it: {script}  (or leave the toolchain out with RUSTOS_TOOLCHAIN=0)",
            bin.display(),
            if built.is_empty() { "an unrecorded (older)" } else { "an older" },
        ));
    }
}

/// Everything the staged tree is made from. A tree whose recorded fingerprint differs is stale
/// and is rebuilt (`ensure`), so a disk never carries an old std or C library.
fn fingerprint() -> String {
    let mut h = DefaultHasher::new();
    stdport::fingerprint().hash(&mut h);
    for d in ["programs/runtime/rlibc", "crates/abi/src", "crates/dynlink/src", "crates/cfloat/src", "tools/rustc/examples", "userstd/hello"] {
        stdport::hash_tree(&root().join(d), &mut h);
    }
    fs::read(root().join("xtask/src/toolchain.rs")).unwrap().hash(&mut h);
    fs::read(root().join(stdport::TARGET_JSON)).unwrap().hash(&mut h);
    for b in [rustc_bin(), cargo_bin()].into_iter().flatten() {
        let m = fs::metadata(&b).unwrap_or_else(|e| die(&format!("{}: {e}", b.display())));
        (b.display().to_string(), m.len(), m.modified().ok()).hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

/// The staged tree, rebuilt first if anything it is made from changed.
pub fn ensure() -> PathBuf {
    let fp = fingerprint();
    if fs::read_to_string(dir().join(".stamp")).ok().as_deref() == Some(fp.as_str()) {
        return dir();
    }
    stage()
}

/// Build (or rebuild) `target/toolchain`.
pub fn stage() -> PathBuf {
    let out = dir();
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(out.join("lib")).unwrap();
    let dynout = crate::build_dynamic();
    for f in ["crt1.o", "libc.a", "libc.so"] {
        fs::copy(dynout.join("lib").join(f), out.join("lib").join(f)).unwrap_or_else(|e| die(&format!("{f}: {e}")));
    }
    fs::create_dir_all(out.join("include")).unwrap();
    crate::copy_tree(&root().join("programs/runtime/rlibc/include"), &out.join("include"));
    fs::create_dir_all(out.join("targets")).unwrap();
    fs::copy(root().join(stdport::TARGET_JSON), out.join("targets/x86_64-unknown-rustos.json")).unwrap();

    // The patched std sources (without tests and benchmarks), where rustc looks for rust-src.
    let lib = stdport::setup();
    copy_filtered(&lib, &out.join("lib/rustlib/src/rust/library"), &|p| {
        let n = p.file_name().unwrap().to_string_lossy();
        p.is_dir() && matches!(n.as_ref(), "tests" | "benches" | "target" | ".git")
    });

    // The linker of both targets: rustc runs `rust-lld` from the host's tools directory.
    let tools = out.join(format!("lib/rustlib/{HOST}/bin"));
    fs::create_dir_all(&tools).unwrap();
    std::os::unix::fs::symlink("/bin/rld", tools.join("rust-lld")).unwrap();

    // Examples, and the std rlibs as the host target's libraries.
    let ex = out.join("examples");
    c_hello(&ex.join("c-hello"));
    std_hello(&ex, &out);
    none_sysroot(&out);
    crate::copy_tree(&root().join("tools/rustc/examples"), &{
        let d = ex.join("rustc");
        fs::create_dir_all(&d).unwrap();
        d
    });

    // The compilers, when they have been built (they take a while; see docs/SELFHOST.md).
    fs::create_dir_all(out.join("bin")).unwrap();
    let mut have = Vec::new();
    for (name, bin) in [("rustc", rustc_bin()), ("cargo", cargo_bin())] {
        match bin {
            Some(b) => {
                check_built_against_current_std(name, &b);
                fs::copy(&b, out.join("bin").join(name)).unwrap();
                have.push(name);
            }
            None => println!("xtask: toolchain: no {name} built for rustos yet (tools/rustc/build{}.sh); the tree has none", if name == "cargo" { "-cargo" } else { "" }),
        }
    }
    fs::write(
        out.join("README.txt"),
        format!(
            "rust_os toolchain ({PREFIX}, a rustc sysroot).\n\n\
             rustc main.rs            compiles and links a std program (rustc: {})\n\
             cargo build              builds a cargo project offline (cargo: {})\n\
             sh {PREFIX}/examples/c-hello/build.sh    links a C object with rld\n\
             sh {PREFIX}/examples/std-hello/build.sh  links std objects with rld\n\n\
             The linker is /bin/rld (also lib/rustlib/{HOST}/bin/rust-lld).\n",
            if have.contains(&"rustc") { "yes" } else { "not built" },
            if have.contains(&"cargo") { "yes" } else { "not built" },
        ),
    )
    .unwrap();
    fs::write(out.join(".stamp"), fingerprint()).unwrap();
    println!("xtask: toolchain tree {} ({} MiB)", out.display(), dir_size(&out) >> 20);
    out
}

/// Install the tree into a staged root (`rootimg::stage`): `usr/lib/rustos` and the `usr/bin`
/// links (the default `PATH` is `/bin:/usr/bin`).
pub fn install_into(stage: &Path) {
    let tc = ensure();
    let dest = stage.join(PREFIX.trim_start_matches('/'));
    fs::create_dir_all(&dest).unwrap();
    crate::copy_tree(&tc, &dest);
    // The freshness stamp is for the host's staged tree only (it hashes mtimes and paths, so in an
    // image it would make every build differ; ADR 0015). Nothing on the target reads it.
    let _ = fs::remove_file(dest.join(".stamp"));
    let bin = stage.join("usr/bin");
    fs::create_dir_all(&bin).unwrap();
    for name in ["rustc", "cargo"] {
        if tc.join("bin").join(name).exists() {
            let _ = fs::remove_file(bin.join(name));
            std::os::unix::fs::symlink(format!("{PREFIX}/bin/{name}"), bin.join(name)).unwrap();
        }
    }
}

/// `core`/`alloc`/`compiler_builtins` for `x86_64-unknown-none` (what the kernel is built for), taken
/// from the host's rustup toolchain (same compiler version as the on-target rustc). The `.rmeta` files must come along: the rlibs only hold a metadata stub.
fn none_sysroot(sysroot: &Path) {
    let out = Command::new("rustc").args(["--print", "sysroot"]).output().expect("rustc");
    let src = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()).join("lib/rustlib/x86_64-unknown-none/lib");
    let dst = sysroot.join("lib/rustlib/x86_64-unknown-none/lib");
    fs::create_dir_all(&dst).unwrap();
    let mut n = 0;
    for e in fs::read_dir(&src).unwrap_or_else(|e| die(&format!("{}: {e} (rustup target add x86_64-unknown-none)", src.display()))).flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "rlib" || x == "rmeta") {
            let to = dst.join(p.file_name().unwrap());
            fs::copy(&p, &to).unwrap();
            if p.extension().is_some_and(|x| x == "rlib") {
                n += 1;
            }
        }
    }
    if n == 0 {
        die(&format!("no rlibs in {}", src.display()));
    }
}

fn c_hello(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let c = dir.join("hello.c");
    fs::write(&c, "#include <stdio.h>\n\nint main(int argc, char **argv) {\n    printf(\"hello from C, linked on rust_os (argc=%d)\\n\", argc);\n    return 7;\n}\n").unwrap();
    let mut cc = Command::new("clang");
    cc.args(["--target=x86_64-unknown-none-elf", "-ffreestanding", "-fPIE", "-fno-stack-protector", "-nostdlibinc", "-O1", "-I"])
        .arg(root().join("programs/runtime/rlibc/include"))
        .arg("-c")
        .arg(&c)
        .arg("-o")
        .arg(dir.join("hello.o"));
    run(&mut cc);
    fs::write(
        dir.join("build.sh"),
        format!(
            "R={PREFIX}\nrld -pie -e _start $R/lib/crt1.o $R/examples/c-hello/hello.o -L $R/lib -l:libc.a -o /tmp/hello-c\n/tmp/hello-c\necho c-hello exit $?\n"
        ),
    )
    .unwrap();
}

/// Build `userstd/hello` with `rld --reproduce`, keep its object files and the response file,
/// and collect the std rlibs it linked as a sysroot.
fn std_hello(ex: &Path, sysroot: &Path) {
    let dir = ex.join("std-hello");
    fs::create_dir_all(&dir).unwrap();
    let repro = root().join("target/toolchain-repro");
    let _ = fs::remove_dir_all(&repro);
    let lib = stdport::setup();
    let rld = crate::rld_path();
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root().join("userstd"))
        .args(["build", "--release", "-p", "hello-std", "-Zbuild-std=std,panic_unwind,proc_macro", "-Zbuild-std-features=compiler-builtins-mem,panic-unwind", "-Zjson-target-spec"])
        .arg("--target")
        .arg(root().join(stdport::TARGET_JSON))
        .arg("--target-dir")
        .arg(root().join("target/toolchain-build"))
        .env("RUSTC_BOOTSTRAP", "1")
        .env("__CARGO_TESTS_ONLY_SRC_ROOT", &lib)
        .env("RUSTFLAGS", format!("-C linker={} -C link-arg=--reproduce={} -L native={}", rld.display(), repro.display(), stdport::unwind_lib().display()));
    // A cached build would not link again, so the repro directory would stay empty.
    let _ = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root().join("userstd"))
        .args(["clean", "-q", "-p", "hello-std", "--release", "-Zjson-target-spec", "--target-dir"])
        .arg(root().join("target/toolchain-build"))
        .arg("--target")
        .arg(root().join(stdport::TARGET_JSON))
        .env("RUSTC_BOOTSTRAP", "1")
        .status();
    run(&mut cmd);
    let rsp = fs::read_to_string(repro.join("link.rsp")).unwrap_or_else(|e| die(&format!("rld --reproduce wrote nothing: {e}")));
    let sys_lib = sysroot.join(format!("lib/rustlib/{HOST}/lib"));
    fs::create_dir_all(&sys_lib).unwrap();
    let mut out_lines: Vec<String> = Vec::new();
    let mut lines = rsp.lines();
    while let Some(l) = lines.next() {
        if l == "-flavor" || l == "-o" || l == "-L" {
            let v = lines.next().unwrap_or("");
            match l {
                "-flavor" => {
                    out_lines.push(l.into());
                    out_lines.push(v.into());
                }
                "-o" => {
                    out_lines.push("-o".into());
                    out_lines.push("/tmp/hello-std".into());
                }
                _ => {} // raw-dylibs directory: not needed
            }
        } else if l.ends_with(".rlib") {
            let name = Path::new(l).file_name().unwrap().to_string_lossy().into_owned();
            fs::copy(l, sys_lib.join(&name)).unwrap_or_else(|e| die(&format!("{l}: {e}")));
            out_lines.push(format!("{PREFIX}/lib/rustlib/{HOST}/lib/{name}"));
        } else if l.ends_with(".o") {
            fs::copy(repro.join(l), dir.join(l)).unwrap();
            out_lines.push(format!("{PREFIX}/examples/std-hello/{l}"));
        } else if l.starts_with("-L") {
        } else {
            out_lines.push(l.into());
        }
    }
    // `proc_macro` is not linked by hello-std but rustc needs it to compile procedural macros.
    // Newest build of each (they come from this one cargo run).
    for krate in ["proc_macro", "rustc_literal_escaper"] {
        let cdir = root().join("target/toolchain-build/x86_64-unknown-rustos/release/build").join(krate.replace('_', "-").replace("proc-macro", "proc_macro"));
        let mut found: Vec<PathBuf> = Vec::new();
        for e in fs::read_dir(&cdir).into_iter().flatten().flatten() {
            for f in fs::read_dir(e.path().join("out")).into_iter().flatten().flatten() {
                if f.file_name().to_string_lossy().ends_with(".rlib") {
                    found.push(f.path());
                }
            }
        }
        found.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
        let newest = found.pop().unwrap_or_else(|| die(&format!("{krate} rlib not built")));
        fs::copy(&newest, sys_lib.join(newest.file_name().unwrap())).unwrap();
    }
    fs::write(dir.join("link.rsp"), out_lines.join("\n") + "\n").unwrap();
    fs::copy(root().join("userstd/hello/src/main.rs"), dir.join("main.rs")).unwrap();
    fs::write(dir.join("build.sh"), format!("rld @{PREFIX}/examples/std-hello/link.rsp\n/tmp/hello-std\necho std-hello exit $?\n")).unwrap();
}

/// Boot a root disk holding the toolchain tree, link the examples on-target and run them.
pub fn test() {
    stage();
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("toolchain-disk.img", &esp, true, None);
    let esp_cmd = crate::qemu_base(&esp, &img);
    println!("xtask: boot (link the examples on-target)");
    let log = crate::usb::boot_script_with(
        esp_cmd,
        &[
            &format!("sh {PREFIX}/examples/c-hello/build.sh"),
            &format!("sh {PREFIX}/examples/std-hello/build.sh"),
            "poweroff",
        ],
    );
    let clean: String = log.replace('\r', "");
    for needle in ["hello from C, linked on rust_os", "c-hello exit 7", "hello from std!", "std-hello exit 0"] {
        if !clean.contains(needle) {
            die(&format!("toolchain-test: missing {needle:?} in console output:\n{clean}"));
        }
    }
    println!("xtask: toolchain-test PASSED (C and std programs linked and run on-target)");
}

/// `cargo xtask llvm-test`: boot with the 40 MiB LLVM smoke test (`tools/llvm/build-llvmtest.sh`)
/// in root's home, run it, and check that it optimised and compiled a function for x86-64.
pub fn llvm_test() {
    let bin = crate::root().join("target/llvmtest");
    if !bin.exists() {
        die("llvm-test: target/llvmtest missing; run tools/llvm/build-llvmtest.sh (see docs/SELFHOST.md 18d-4)");
    }
    // SAFETY: single-threaded at this point.
    unsafe { std::env::set_var("RUSTOS_LLVMTEST", &bin) };
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("llvm-disk.img", &esp, false, None);
    let cmd = crate::qemu_base(&esp, &img);
    let log = crate::usb::boot_script_with(cmd, &["/root/llvmtest", "echo status $?", "poweroff"]);
    let clean: String = log.replace('\r', "");
    for needle in ["leal\t(%rdi,%rsi), %eax", "addl\t$42, %eax", "object file:", "llvmtest ok", "status 0"] {
        if !clean.contains(needle) {
            die(&format!("llvm-test: missing {needle:?} in console output:\n{clean}"));
        }
    }
    println!("xtask: llvm-test PASSED (LLVM built a function and emitted x86-64 code on-target)");
}

/// Set up a root disk of `mib` MiB with the toolchain tree, the compilers and the extra `files`
/// and `trees` (in `/root`), boot it and run `script` at the shell.
pub(crate) fn boot_with_toolchain(disk: &str, mib: u64, timeout_s: u64, files: &[(&str, PathBuf)], trees: &[(&str, PathBuf)], script: &[&str]) -> String {
    if rustc_bin().is_none() {
        die("no rustc for rustos: run tools/rustc/build.sh (docs/SELFHOST.md)");
    }
    let bins: Vec<String> = files.iter().map(|(n, p)| format!("{n}={}", p.display())).collect();
    let tree: Vec<String> = trees.iter().map(|(n, p)| format!("{n}={}", p.display())).collect();
    // SAFETY: single-threaded at this point (no other thread reads the environment).
    unsafe {
        std::env::set_var("RUSTOS_MEM", std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "3G".into()));
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", timeout_s.to_string());
        std::env::set_var("RUSTOS_DISK_BINS", bins.join(" "));
        std::env::set_var("RUSTOS_DISK_TREES", tree.join(" "));
    }
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk(disk, &esp, true, Some(mib));
    let cmd = crate::qemu_base(&esp, &img);
    crate::usb::boot_script_with(cmd, script).replace('\r', "")
}

/// `cargo xtask vm-run 'CMD'...`: boot a fresh disk (files from `RUSTOS_DISK_BINS` in `/root`), run
/// the commands at the shell, power off and print the console. The development disk is not touched.
pub fn vm_run(commands: &[String]) {
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("vm-run.img", &esp, false, None);
    let cmd = crate::qemu_base(&esp, &img);
    let mut script: Vec<&str> = commands.iter().map(String::as_str).collect();
    script.push("poweroff");
    let clean = crate::usb::boot_script_with(cmd, &script).replace('\r', "");
    println!("{}", clean.split_once("Welcome").map_or(clean.as_str(), |(_, rest)| rest));
}

/// `cargo xtask jsc-test`: run JavaScriptCore's shell (`tools/webkit/build.sh`) on rustos with
/// `tools/webkit/tests/jsc-test.js`.
pub fn jsc_test() {
    let jsc = root().join("target/webkit/jsc");
    if !jsc.exists() {
        die("jsc-test: target/webkit/jsc missing; run tools/webkit/build.sh (docs/BROWSER.md)");
    }
    let script = root().join("tools/webkit/tests/jsc-test.js");
    // SAFETY: single-threaded at this point.
    unsafe {
        std::env::set_var("RUSTOS_MEM", std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "2G".into()));
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
        std::env::set_var("RUSTOS_DISK_BINS", format!("jsc={} jsc-test.js={}", jsc.display(), script.display()));
    }
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("jsc-disk.img", &esp, false, None);
    let cmd = crate::qemu_base(&esp, &img);
    let clean = crate::usb::boot_script_with(cmd, &["/root/jsc /root/jsc-test.js", "echo jsc status $?", "poweroff"]).replace('\r', "");
    let checks = ["closures", "classes", "bigint", "regexp", "intl", "date", "float", "json", "gc", "fib", "jit", "wasm", "stack overflow", "promise", "async"];
    let ok: Vec<String> = checks.iter().map(|c| format!("ok {c}\n")).collect();
    let mut needles: Vec<&str> = ok.iter().map(String::as_str).collect();
    needles.extend(["jsc-test done", "jsc status 0"]);
    need(&clean, "jsc-test", &needles);
    let took = clean.lines().find(|l| l.starts_with("fib(30) took")).unwrap_or("");
    println!("xtask: jsc-test PASSED (JavaScript runs on rustos; {took})");
}

/// `cargo xtask webkit-deps-test`: the libraries WebCore needs do real work on rustos
/// (`tools/webkit/tests/deps-test.cpp`, built by `tools/webkit/build-deps.sh`).
pub fn webkit_deps_test() {
    let bin = root().join("target/webkit/deps-test");
    let font = root().join("target/fonts/ttf/DejaVuSans.ttf");
    if !bin.exists() || !font.exists() {
        die("webkit-deps-test: run tools/webkit/build-deps.sh (docs/BROWSER.md); the fonts come with any xtask image build");
    }
    // SAFETY: single-threaded at this point.
    unsafe {
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
        std::env::set_var("RUSTOS_DISK_BINS", format!("deps-test={} font.ttf={}", bin.display(), font.display()));
    }
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("webkit-deps-disk.img", &esp, false, None);
    let cmd = crate::qemu_base(&esp, &img);
    let clean = crate::usb::boot_script_with(cmd, &["/root/deps-test /root/font.ttf", "echo deps status $?", "poweroff"]).replace('\r', "");
    let checks = ["zlib", "png", "jpeg", "webp", "font", "shaping", "html", "xml", "sqlite", "fontconfig", "cairo", "digest", "random", "certificates", "curl", "psl"];
    let ok: Vec<String> = checks.iter().map(|c| format!("ok {c}\n")).collect();
    let mut needles: Vec<&str> = ok.iter().map(String::as_str).collect();
    needles.extend(["deps-test done", "deps status 0"]);
    need(&clean, "webkit-deps-test", &needles);
    println!("xtask: webkit-deps-test PASSED (images, fonts, drawing, HTML/XML, SQLite, TLS and libcurl work on rustos)");
}

/// `cargo xtask webkit-render-test`: WebCore lays out and paints a page on rustos, its scripts
/// run (`renderpage`, built by `tools/webkit/build-webkit.sh renderpage`). The picture is left in
/// `target/webkit/render-test.png`.
pub fn webkit_render_test() {
    let built = root().join("target/webkit/webkit-build/bin/renderpage");
    let page = root().join("tools/webkit/tests/render-test.html");
    if !built.exists() {
        die("webkit-render-test: run tools/webkit/build.sh (docs/BROWSER.md)");
    }
    // Without its symbols the program is a sixth smaller and loads that much faster.
    let renderpage = root().join("target/webkit/renderpage");
    crate::run(Command::new(root().join("tools/webkit/run.sh"))
        .args(["llvm-strip", "-o", "target/webkit/renderpage", "target/webkit/webkit-build/bin/renderpage"]));
    // SAFETY: single-threaded at this point.
    unsafe {
        std::env::set_var("RUSTOS_MEM", std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "2G".into()));
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
        std::env::set_var("RUSTOS_DISK_BINS", format!("renderpage={} page.html={}", renderpage.display(), page.display()));
    }
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk("webkit-render-disk.img", &esp, false, None);
    let cmd = crate::qemu_base(&esp, &img);
    let commands = ["/root/renderpage /root/page.html /root/page.png 900 520", "echo render status $?", "sync", "poweroff"];
    let clean = crate::usb::boot_script_with(cmd, &commands).replace('\r', "");
    need(&clean, "webkit-render-test", &["title \"scripts ran\"", "render status 0"]);
    let out = root().join("target/webkit/render-test.png");
    save_picture(&img, "/root/page.png", &out, "webkit-render-test");
    println!("xtask: webkit-render-test PASSED (WebCore renders a page with scripts on rustos; {})", out.display());
}

/// `cargo xtask webkit-browser-test`: the browser (`tools/webkit/build.sh`) with its web and
/// network processes loads pages from a server on this host, without a window
/// (`--screenshot`). The pictures are left in `target/webkit/`.
pub fn webkit_browser_test() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let browser = root().join("target/webkit/browser");
    if !browser.exists() {
        die("webkit-browser-test: run tools/webkit/build.sh (docs/BROWSER.md)");
    }
    let port = crate::remote::free_port();
    let mut server = Command::new("python3")
        .arg("-I")
        .arg(root().join("tools/webkit/tests/server.py"))
        .arg(port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| die(&format!("python3: {e}")));
    let mut ready = String::new();
    BufReader::new(server.stdout.as_mut().unwrap()).read_line(&mut ready).unwrap();
    if ready.trim() != "ready" {
        die("webkit-browser-test: the test server did not start");
    }
    // SAFETY: single-threaded at this point.
    unsafe {
        std::env::set_var("RUSTOS_MEM", std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "3G".into()));
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
    }
    let esp = crate::image(false, "");
    let img = crate::rootimg::disk_with("webkit-browser-disk.img", &esp, false, None, |stage| {
        crate::rootimg::install_browser(stage);
        // Four names for this host, so that the pages there are four different sites.
        let hosts = stage.join("etc/hosts");
        let mut text = fs::read_to_string(&hosts).unwrap_or_default();
        text.push_str("10.0.2.2 h0.test h1.test h2.test h3.test\n");
        fs::write(&hosts, text).unwrap();
        // Run by the desktop, so with what it gives to programs. Without the file that only
        // root reads, `guictl` has nothing but that to show.
        let probe = "mv /run/gui.display /run/gui.hidden\nguictl type x\necho probe status $?\nmv /run/gui.hidden /run/gui.display\n";
        fs::write(stage.join("root/probe.sh"), probe).unwrap();
        // Ends the browser's newest process, the page's, as running out of memory would.
        let end = "grep ' browser$' /sys/memprocs > /tmp/browsers\nwhile read pid rest; do last=$pid; done < /tmp/browsers\nkill -9 $last\necho ended page status $?\n";
        fs::write(stage.join("root/endpage.sh"), end).unwrap();
    });
    let cmd = crate::qemu_base(&esp, &img);
    let site = format!("http://10.0.2.2:{port}");
    let network = format!("browser --screenshot {site}/moved /root/net.png");
    let drawing = format!("browser --screenshot {site}/render-test.html /root/page.png 900 520");
    // The window: opened on the desktop, then the page's field (where the desktop puts its first
    // window) is clicked and typed into, which the page reports to the server.
    let window = format!("startgui \"browser {site}/network-test.html\" \"sh /root/probe.sh\" &");
    let hopping = format!("startgui \"browser {site}/hop.html\" &");
    // A page whose link opens a tab; the strip's tabs, new-tab button and crosses are clicked.
    let tabs = format!("startgui \"browser {site}/tabs.html\" &");
    // A page that asks for the whole screen when clicked, and Escape to take it back.
    let full = format!("startgui \"browser {site}/fullscreen.html\" &");
    // Told that memory is always short, the browser unloads every tab that is not shown.
    let kept = format!("startgui \"browser {site}/keep.html\" &");
    let commands = [
        "sleep 3",
        &network,
        "echo network status $?",
        &drawing,
        "echo drawing status $?",
        &window,
        "sleep 20",
        "guictl move 221 387 click sleep 500 type hello",
        "sleep 3",
        "guictl screenshot /root/window.png",
        "sleep 2",
        "ps",
        "guictl quit",
        "sleep 2",
        "cat /tmp/gui.log",
        "rm /tmp/gui.log",
        &full,
        "sleep 20",
        "guictl move 400 400 click",
        "sleep 6",
        "guictl screenshot /root/full.png",
        "guictl type '\\e'",
        "sleep 6",
        "guictl quit",
        "sleep 2",
        "cat /tmp/gui.log",
        "rm /tmp/gui.log",
        &tabs,
        "sleep 20",
        "guictl screenshot /root/tabs-start.png",
        "guictl move 400 300 click",
        "sleep 8",
        "guictl screenshot /root/tabs-two.png",
        // The window is at (60, 40) on the 1280x800 screen: tabs at y 92, the first at x 170, the
        // second at 390, the new-tab button at 526 (with two), the third tab's cross at 711.
        "guictl move 170 92 click",
        "sleep 3",
        "guictl screenshot /root/tabs-one.png",
        "guictl move 390 92 click",
        "sleep 3",
        "guictl move 526 92 click",
        "sleep 4",
        "guictl screenshot /root/tabs-new.png",
        "guictl move 711 92 click",
        "sleep 3",
        "guictl move 491 92 click",
        "sleep 3",
        "guictl screenshot /root/tabs-closed.png",
        "guictl quit",
        "sleep 2",
        "cat /tmp/gui.log",
        "rm /tmp/gui.log",
        &hopping,
        "sleep 30",
        "guictl quit",
        "sleep 2",
        "cat /tmp/gui.log",
        "rm /tmp/gui.log",
        "export BROWSER_LOW_MEMORY_MIB=1000000",
        &kept,
        "sleep 20",
        // The page is one big link to a second one; then the new-tab button hides it.
        "guictl move 400 400 click",
        "sleep 8",
        "guictl move 306 92 click",
        "sleep 8",
        "echo unloaded-begin",
        "ps",
        "echo unloaded-end",
        "guictl screenshot /root/unloaded.png",
        // Back to the first tab, which is loaded again; its back button still works.
        "guictl move 170 92 click",
        "sleep 12",
        "guictl move 84 129 click",
        "sleep 8",
        "sh /root/endpage.sh",
        "sleep 5",
        "guictl screenshot /root/ended.png",
        "guictl move 156 129 click",
        "sleep 12",
        "guictl quit",
        "sleep 2",
        "cat /tmp/gui.log",
        "unset BROWSER_LOW_MEMORY_MIB",
        "sync",
        "poweroff",
    ];
    let clean = crate::usb::boot_script_with(cmd, &commands).replace('\r', "");
    drop(server.stdin.take());
    let reported = server.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    // First, so that a failure below can be looked at.
    for (file, name) in [("/root/net.png", "browser-network.png"), ("/root/page.png", "browser-page.png"), ("/root/window.png", "browser-window.png"), ("/root/full.png", "browser-full-screen.png"), ("/root/tabs-start.png", "browser-tabs-start.png"), ("/root/tabs-two.png", "browser-tabs-two.png"), ("/root/tabs-one.png", "browser-tabs-one.png"), ("/root/tabs-new.png", "browser-tabs-new.png"), ("/root/tabs-closed.png", "browser-tabs-closed.png"), ("/root/unloaded.png", "browser-tab-unloaded.png"), ("/root/ended.png", "browser-tab-ended.png")] {
        save_picture(&img, file, &root().join("target/webkit").join(name), "webkit-browser-test");
    }
    need(
        &clean,
        "webkit-browser-test",
        &["title \"fetched 42 cookie true storage value module 42\"", "network status 0", "title \"scripts ran\"", "drawing status 0", "only guictl, run as root, may do that"],
    );
    // `ps` lines of the browser: PID PPID USER STATE NAME. It gives up root (uid 900).
    let users: Vec<&str> = clean.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).filter(|w| w.len() == 5 && w[4] == "browser").map(|w| w[2]).collect();
    if users.len() < 3 || users.iter().any(|u| *u != "900") {
        die(&format!("webkit-browser-test: the browser's three processes should run as user 900, found {users:?}"));
    }
    if clean.contains("crash: signal") {
        die("webkit-browser-test: a browser process crashed (console: target/webkit-browser-test.console.log)");
    }
    if !reported.lines().any(|l| l == "typed hello") {
        die(&format!("webkit-browser-test: what was typed in the window did not reach the page (console: target/webkit-browser-test.console.log); the server heard: {reported:?}"));
    }
    // "full-WxH-of-WxH": the page had the whole screen, and gave it back.
    let whole = reported.lines().any(|l| l.strip_prefix("typed full-").and_then(|r| r.split_once("-of-")).is_some_and(|(page, screen)| page == screen));
    if !whole || !reported.lines().any(|l| l == "typed left-true") {
        die(&format!("webkit-browser-test: a page did not get the whole screen and give it back; the server heard: {reported:?}"));
    }
    // The link made a tab (shown at once), the one behind it was hidden; the keys went back and forth.
    let mut heard: Vec<&str> = reported.lines().filter_map(|l| l.strip_prefix("typed ")).filter(|l| l.starts_with("one-") || l.starts_with("two-")).collect();
    // Opening a tab, and each switch, hide one page and show the other, in either order.
    for pair in 0..3 {
        if heard.len() >= pair * 2 + 2 {
            heard[pair * 2..pair * 2 + 2].sort_unstable();
        }
    }
    // Then: the link; each tab selected by a click; the new-tab button hides the second; closing the new tab shows
    // the second again, closing that shows the first.
    if heard != ["one-hidden", "two-loaded-visible", "one-visible", "two-hidden", "one-hidden", "two-visible", "two-hidden", "two-visible", "one-visible"] {
        die(&format!("webkit-browser-test: the tabs did not open, hide and show as expected; the server heard: {heard:?}"));
    }
    if !reported.lines().any(|l| l == "typed hopped") {
        die(&format!("webkit-browser-test: moving from site to site stopped short; the server heard: {reported:?}"));
    }
    // With the tab behind unloaded there is one page process: the window, the network and it.
    let unloaded = clean.split("\nunloaded-begin\n").nth(1).and_then(|s| s.split("\nunloaded-end\n").next()).unwrap_or("");
    let processes = unloaded.lines().filter(|l| l.split_whitespace().nth(4) == Some("browser")).count();
    if processes != 3 {
        die(&format!("webkit-browser-test: the hidden tab's process should be gone under memory pressure, found {processes} browser processes"));
    }
    // Loaded, followed the link, loaded again after being unloaded, back, and reloaded after its
    // process was ended.
    let kept: Vec<&str> = reported.lines().filter_map(|l| l.strip_prefix("typed ")).filter(|l| l.starts_with("keep-")).collect();
    if kept != ["keep-a", "keep-b", "keep-b", "keep-a", "keep-a"] {
        die(&format!("webkit-browser-test: an unloaded or ended tab did not come back with its history; the server heard: {kept:?}"));
    }
    println!("xtask: webkit-browser-test PASSED (pages load over HTTP and run on rustos without root, the window takes clicks and keys, gives a page the whole screen and moves between sites; pictures in target/webkit/)");
}

/// Copy a PNG out of a test disk, failing if there is none worth the name.
fn save_picture(img: &Path, file: &str, out: &Path, what: &str) {
    let cat = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root())
        .args(["run", "--quiet", "--package", "rfstool", "--", "cat"])
        .arg(img)
        .arg(file)
        .output()
        .unwrap_or_else(|e| die(&format!("rfstool: {e}")));
    if !cat.status.success() || !cat.stdout.starts_with(b"\x89PNG") || cat.stdout.len() < 10_000 {
        die(&format!("{what}: no picture was written to {file} ({} bytes)", cat.stdout.len()));
    }
    fs::write(out, &cat.stdout).unwrap();
}

pub(crate) fn need(clean: &str, what: &str, needles: &[&str]) {
    let log = root().join(format!("target/{what}.console.log"));
    let _ = fs::write(&log, clean);
    for needle in needles {
        if !clean.contains(needle) {
            let tail: Vec<&str> = clean.lines().filter(|l| !l.trim().is_empty()).collect();
            die(&format!("{what}: missing {needle:?} in console output (full log: {}); last lines:\n{}", log.display(), tail[tail.len().saturating_sub(30)..].join("\n")));
        }
    }
}

/// `cargo xtask rustc-test`: boot with the toolchain (rustc from `tools/rustc/build.sh`), compile a
/// `std`, a `no_std` and a proc-macro program on the machine with plain `rustc` invocations, check
/// that a compile error exits 1, and that the built-in target is the one the sysroot was built for.
pub fn rustc_test() {
    println!("xtask: boot (compile on the machine; takes a few minutes)");
    let clean = boot_with_toolchain("rustc-disk.img", 800, 1500, &[], &[], &["sh /usr/lib/rustos/examples/rustc/run.sh", "poweroff"]);
    need(&clean, "rustc-test", &["rustc 1.100.0", "rustc-test std ok: sum=15 args=1", "nostd-exit 42", "proc-macro ok: 42", "error[E0308]: mismatched types", "compile-error-exit 1"]);
    // The on-target rustc's built-in x86_64-unknown-rustos must be the target the host built the
    // sysroot for (std-port/x86_64-unknown-rustos.json); the crate locator treats them as one.
    let spec = |s: &str| -> Vec<String> { s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("\"is-builtin\"")).map(String::from).collect() };
    let target = clean.split("spec-begin\n").nth(1).and_then(|s| s.split("spec-end").next()).unwrap_or_else(|| die("rustc-test: no target spec printed"));
    let host = Command::new("rustc")
        .args(["-Zunstable-options", "--print", "target-spec-json", "--target"])
        .arg(root().join(stdport::TARGET_JSON))
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .unwrap_or_else(|e| die(&format!("rustc: {e}")));
    let (want, got) = (spec(&String::from_utf8_lossy(&host.stdout)), spec(target));
    if want != got {
        let only_host: Vec<_> = want.iter().filter(|l| !got.contains(l)).collect();
        let only_target: Vec<_> = got.iter().filter(|l| !want.contains(l)).collect();
        die(&format!("rustc-test: the built-in target differs from {}:\n  host JSON only: {only_host:?}\n  built-in only: {only_target:?}", stdport::TARGET_JSON));
    }
    println!("xtask: rustc-test PASSED (rustc compiled std, no_std and proc-macro programs on rustos; errors exit 1; target specs agree)");
}

/// `cargo xtask cargo-test` (M18e): `cargo new` + `cargo build` of a hello crate on the machine,
/// with no configuration at all; run it; rebuild (no-op).
pub fn cargo_test() {
    if cargo_bin().is_none() {
        die("cargo-test: no cargo binary; run tools/rustc/build-cargo.sh");
    }
    println!("xtask: boot (cargo builds a crate on the machine; about a minute)");
    let clean = boot_with_toolchain("cargo-disk.img", 800, 1500, &[("cargo-hello.sh", root().join("tools/rustc/cargo-hello.sh"))], &[], &["sh /root/cargo-hello.sh", "poweroff"]);
    need(&clean, "cargo-test", &["build-status 0", "Hello, world!", "hello-status 0", "rebuild-status 0"]);
    println!("xtask: cargo-test PASSED (cargo built and ran a crate on rustos)");
}

/// M18e: build the whole `userstd` and `programs/std` workspaces on the machine with plain
/// `cargo build`, then run three of the programs they produced. About 15 minutes under QEMU TCG; not part of `cargo xtask test`.
pub fn ws_test() {
    if cargo_bin().is_none() {
        die("ws-test: no cargo binary; run tools/rustc/build-cargo.sh");
    }
    println!("xtask: boot (cargo builds the std workspaces on the machine; several minutes)");
    let clean = boot_with_toolchain("ws-disk.img", 1200, 3000, &[("ws-build-all.sh", root().join("tools/rustc/ws-build-all.sh"))], &[("ws", root())], &["sh /root/ws-build-all.sh", "poweroff"]);
    need(&clean, "ws-test", &["ws-all-status 0", "hello from std!", "ws-hello-status 0", "ws-programs-status 0", "ws-wc-status 0", "libcmix ok", "ws-libcmix-status 0"]);
    println!("xtask: ws-test PASSED (the std workspaces were built and run on rustos)");
}

/// M18e: build the kernel on the machine, assemble a bootable disk image from it with
/// `install --image --kernel` (GPT, FAT32 ESP with Limine, the machine's own system on the RFS root
/// partition), copy the image out and boot it in QEMU. About 10 minutes; not part of
/// `cargo xtask test`. Limine and the initramfs come from the machine's `/boot` (the userland is
/// not rebuilt here yet).
pub fn selfimage_test() {
    let root = crate::root();
    if cargo_bin().is_none() {
        die("selfimage-test: no cargo binary; run tools/rustc/build-cargo.sh");
    }
    // The vendored crates for the kernel's dependencies (offline `cargo vendor` from the local registry cache).
    let vendor = root.join("target/ws-vendor");
    if !vendor.join("x86_64-0.15.5").exists() {
        let mut v = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        v.current_dir(&root).args(["vendor", "--offline", "--versioned-dirs"]).arg(&vendor);
        run(&mut v);
    }
    let tools = root.join("tools/rustc");
    println!("xtask: boot (the machine builds the kernel and a boot image; about 12 minutes)");
    let clean = boot_with_toolchain(
        "selfimage-disk.img",
        1400,
        3600,
        &[("cargo-home.toml", tools.join("cargo-home.toml")), ("kernel-image.sh", tools.join("kernel-image.sh"))],
        &[("ws", root.clone()), ("vendor", vendor)],
        &["sh /root/kernel-image.sh", "poweroff"],
    );
    need(&clean, "selfimage-test", &["kernel-status 0", "image-status 0", "done-marker"]);
    let img = root.join("target/selfimage-disk.img");
    // Copy the produced image out of the root disk and boot it.
    let out = root.join("target/selfhost-boot.img");
    let cat = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(&root)
        .args(["run", "--quiet", "--package", "rfstool", "--", "cat"])
        .arg(&img)
        .arg("/root/boot.img")
        .output()
        .unwrap_or_else(|e| die(&format!("rfstool: {e}")));
    if !cat.status.success() || cat.stdout.len() < (64 << 20) {
        die(&format!("selfimage-test: could not read /root/boot.img from the disk ({} bytes)", cat.stdout.len()));
    }
    fs::write(&out, &cat.stdout).unwrap();
    println!("xtask: boot image {} ({} MiB); booting it", out.display(), cat.stdout.len() >> 20);
    let cmd = crate::usb::qemu_cmd_disks(&[(out.as_path(), "virtio".to_string())], "ovmf_vars_selfimage.fd");
    let log = crate::usb::boot_script_with(cmd, &["echo selfhost-boot-ok", "poweroff"]);
    for needle in ["Welcome to rust_os", "selfhost-boot-ok"] {
        if !log.contains(needle) {
            die(&format!("selfimage-test: the produced image did not boot (missing {needle:?}):\n{}", &log[log.len().saturating_sub(3000)..]));
        }
    }
    println!("xtask: selfimage-test PASSED (kernel built on rustos, boot image written on rustos, image boots)");
}
