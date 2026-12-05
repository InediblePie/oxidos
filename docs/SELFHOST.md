# Self-hosting tracker (M18)

The living checklist for getting `cargo build` to run on rust_os. Design/rationale is in
`docs/adr/0009-self-hosting-plan.md`; this file says **what is done, what is next, and what we
discovered is missing**. Update it in the same commit as the work. When a task turns up new
missing pieces, add them under the right heading (and to the "Discovered gaps" log with the date).

Legend: `[x]` done and tested, `[~]` partly done (note says what is left), `[ ]` not started.

Paths: entries before 2026-11-15 say `/data/...` (the old data disk). Since ADR 0012 the disk is the
root filesystem; files the test harness adds (`RUSTOS_DISK_BINS`, `RUSTOS_DISK_TREES`,
`RUSTOS_LLVMTEST`) are in root's home, so `/data/ws` is now `/root/ws`, `/data/llvmtest` is
`/root/llvmtest`, and so on.

## Stage overview
| Stage | Goal | State |
|---|---|---|
| 18a | On-target static linker (`rld`) | done |
| 18b | Toolchain tree on disk (`/usr/lib/rustos`) | done |
| 18d-1 | C++ runtime (libunwind, libc++abi, libc++) built for rustos | **mostly done** (on-target link + libc++ localization decision left) |
| 18d-2 | Rust `panic=unwind` in the std port | **done** (backtrace names, dl unwinding open) |
| 18d-3 | Signals: handlers, `sigaltstack` | **done** (timers, pthread_kill, job control open) |
| 18d-4 | LLVM cross-build | **mostly done** (all X86 libs build and run on-target; `llvm-config`/rustc_llvm flags and timing numbers open) |
| 18d-5 | rustc hosted on rustos | **done** (compiles/links/runs std, no_std and proc-macro programs on-target; timings, `-C prefer-dynamic`/dylib crates untested) |
| 18e | std/cargo on-target, kernel build on-target | **done** except the full userland rebuild (cargo, the `userstd` workspace and the kernel all build on-target; the kernel boots and passes the selftests; a boot image is written on-target; the `no_std`/C/dynamic parts of the userland still come from the host) |
| 18f | Toolchain bones: plain `rustc`/`cargo` on the machine, compile errors exit 1, one unwinder, no shims, a real sysroot, installable (ADR 0011) | **done** (see 18f below) |
| 18g | The disk is the root filesystem, the installer stick a live system carrying the toolchain (ADR 0012) | **done** |
| 18c | stepping-stone C compiler (optional, skipped for now) | skipped |

## 18a / 18b (done)
- [x] `crates/rld`: objects, archives, static-PIE, `-shared`, dynamic executables, TLS (LE/GD/IE), COMDAT, GC, `.eh_frame` + `PT_GNU_EH_FRAME`
- [x] `rld` options: `--version-script`, `-z defs`, `--whole-archive`, `@file`, `--reproduce`
- [x] Whole OS builds with `RUSTOS_LINKER=rld` (except `link.ld` fixed-address programs)
- [x] Toolchain tree + `toolchain-test`
- [ ] `rld` gaps: `.symtab`/section headers (no `readelf -s`, no backtraces with names), lazy PLT, string merging, GNU hash, copy relocations, linker scripts, `-r` partial links, `--icf`, IFUNC, `R_X86_64_TPOFF32` in shared libs, `DT_RUNPATH`

## 18d-1: C++ runtime
Recipe: `tools/cxxrt/build.sh LLVM_SRC BUILD_DIR [libunwind|all]` (LLVM 23.1.5 = rustc 1.100's LLVM).

- [x] `libunwind.a` compiles and archives
- [x] `.eh_frame`/`.eh_frame_hdr` from `rld`, checked against libgcc's unwinder
- [x] `dl_iterate_phdr` (main program only), `dladdr` (stub), `link.h`, `elf.h`
- [x] libc headers/functions for libc++abi + libc++ (see "libc gaps" below)
- [x] `libc++abi.a` builds
- [x] `libc++.a` builds (localization off, wide chars off, filesystem off)
- [x] C++ test program: `new`/`delete`, `std::string`/`vector`/`map`, `throw`/`catch` across frames, RTTI/`dynamic_cast`, static constructors/destructors, `thread_local`
- [x] test runs on-target (selftest `C++ runtime...`; only when built with `RUSTOS_CXX_RT=DIR`, the libs are not in the repo)
- [ ] the C++ test is linked with `rld` on-target (today it is linked on the host with rld)
- [ ] decide whether LLVM needs libc++ localization (`<sstream>`, `<iostream>`, `<locale>`): check once LLVM is configured
- [x] `dl_iterate_phdr` including shared libraries (18f: `ld-rustos.so` exports it; rlibc and std forward to it)

### libc gaps found by libc++ / libc++abi (check off as implemented)
- [x] `stdlib.h`: `div_t`/`ldiv_t`/`lldiv_t`, `div/ldiv/lldiv`, `llabs`, `aligned_alloc`, `atoll`, `mbstowcs`-family stubs
- [x] `wchar.h`: `wchar_t`, `wint_t`, `mbstate_t`, `WEOF`, declarations (+ implementations of the narrow-only helpers: `wcslen`, `wmemcpy`...) ; `wctype.h`
- [x] `math.h`: `FP_NAN/INFINITE/ZERO/SUBNORMAL/NORMAL`, `fpclassify`, `isnormal`, `isgreater`..., `lgamma`, `nearbyint`, `lround/llround/lrint/llrint`, `fma`, `remainder`, `scalbn`, `erf`..., long double variants
- [x] `sched.h`: `sched_yield`, `struct sched_param`, `SCHED_*`
- [x] `string.h`: `strerror_r` (XSI and GNU variants)
- [x] `time.h`/clocks: libc++ monotonic-clock detection, `CLOCK_*` set, `clock_getres`
- [ ] `pthread.h`: `pthread_condattr_setclock`, `pthread_mutexattr_*` completeness, `pthread_attr_setguardsize`, `pthread_setname_np`, `pthread_sigmask`, `PTHREAD_COND_INITIALIZER` layout
- [ ] `locale.h`, `langinfo.h`, `xlocale`-style functions (only if localization is enabled)
- [ ] `stdio.h`: `vasprintf`, `asprintf`, `fprintf` to `stderr` unbuffered, `fputs`, `setvbuf`
- [ ] `errno.h`: full errno list (libc++ `<system_error>`)
- Still open: pthread extras (`pthread_condattr_setclock`, `pthread_setname_np`, `pthread_sigmask`), `locale.h`/`langinfo.h`, `vasprintf`, full errno list, `clock_getres`
- (add more here as the build reveals them)

## 18d-2: Rust `panic=unwind` in the std port
Backend: LLVM `libunwind.a` (built from source by `cargo xtask unwind` into `target/unwind`; the script strips `.deplibs` and debug info; since ADR 0015 no longer committed). `patches/rust-std` patches `unwind`, `panic_unwind` and `sys/personality` for `target_os = "rustos"`; `std-port/sys/pal/rustos/cshim.rs` supplies the libc symbols libunwind references (malloc/free, abort, getenv, no-op stdio, `dl_iterate_phdr`, `dladdr`). Target spec says `panic-strategy: unwind`; build-std uses `std,panic_unwind` + feature `panic-unwind`.
- [x] link `libunwind.a` as the `unwind` crate backend for `x86_64-unknown-rustos`
- [x] `panic_unwind` instead of `panic_abort` in the target spec and build-std
- [x] `catch_unwind`, drop-on-unwind, `resume_unwind`, poisoning, thread panic -> `join` error, 2000 panics in a row (`userstd/stdtest/src/unwind.rs`)
- [x] uncaught panic exits 101 (was 134); `process::abort` still 134
- [ ] `std::backtrace` (needs symbols: `.symtab` in `rld`; today only addresses)
- [x] unwind through `dlopen`ed std cdylibs / dynamically linked programs (18f; `dltest` panics through `libstdplug.so` frames)
- [ ] unwinding out of a signal handler / fault (18d-3)
- [x] `libunwind.a` is built from source by `tools/cxxrt/build.sh` (thread-safe now; `cargo xtask unwind`, no longer committed since ADR 0015); its LLVM version is in `target/unwind/llvm-version` and xtask refuses a mismatch with the toolchain (18f)
- [ ] `panic=abort` profile still builds? (build-std always builds `panic_unwind` now; untested)

## 18d-3: Signals (ADR 0010, ABI v7)
- [x] kernel: handlers (frame push, `sigreturn`), `sigaction`, `sigprocmask`, `sigaltstack`, `sigsuspend`, `sigpending`, `tkill`, `gettid`
- [x] synchronous faults delivered as `SIGSEGV`/`SIGFPE`/`SIGILL` to a handler (with `si_addr`, editable context)
- [x] blocking calls return `Intr` when a handled signal arrives; masks inherited by threads/fork; exec resets handlers
- [x] rlibc `signal`/`sigaction`/`sigprocmask`/`pthread_sigmask`/`sigaltstack`/`sigsuspend`/`raise`/`pause` + `signal.h` (ctest: ~30 checks, static and dynamic, incl. register/SSE preservation, fault on an alt stack, stack-overflow recovery)
- [x] std: `std::os::rustos::signal`; SIGSEGV/SIGBUS stack-overflow reporter on per-thread alternate stacks (main and spawned threads) -> abort 134
- [x] `SA_RESTART`: interrupted calls re-run after the handler (not sleeps, `poll`, `futex_wait`, `sigsuspend`)
- [x] `SIGCHLD` to the parent on child exit (sent after the status is published; default-ignored)
- [ ] `alarm`/`setitimer`/`SIGALRM`, `timer_create`
- [ ] `pthread_kill`; `sigwait`/`sigtimedwait`; queued/real-time signals (`sigqueue`)
- [ ] `SIGPIPE` on write to a closed pipe (today only `EPIPE`)
- [ ] `SIGBUS` for failed file mappings (today a plain kill, status 135)
- [ ] job control (`SIGSTOP/SIGTSTP/SIGCONT`, `SIGTTIN/SIGTTOU`), stretch
- [ ] IPI kick: a thread spinning in user mode on another CPU gets the signal only at its next tick (<= 10 ms)
- [ ] `libc` crate / `rustc` need `ucontext_t`/`siginfo_t` in their libc layouts (rustos has its own; revisit in 18d-5)

## 18d-4: LLVM cross-build
LLVM 23.1.5 (the version rustc's LLVM reports), built with `tools/llvm/build.sh LLVM_SRC BUILD HOST_TBLGEN CXXRT_DIR` (cross cmake config, `tools/llvm/rustos.cmake` toolchain file, `tools/llvm/iter.sh` for build iterations). Needs a host-built `llvm-tblgen`, cmake (pip venv), ninja, clang, and the libc++ from `tools/cxxrt/build.sh`. Artifacts live under `target/llvm/{src,host,cross,cxxrt}` (gitignored, ~600 MB of libs).
- [x] cmake toolchain file (`UNIX=1`, target `x86_64-unknown-none-elf`, rlibc + libc++ headers, pthread/rt/dl cache overrides)
- [x] all 106 `libLLVM*.a` for the X86 target build (2176 ninja steps)
- [x] libc++ localization: **yes, LLVM needs it** (`<sstream>`, `std::wstring`, `random_device`); built in libc++'s `llvm-libc` locale mode (C locale only)
- [x] smoke test `user/llvmtest`: builds IR, runs the `-O2` pipeline (folds `6*7` to 42), emits x86-64 assembly and an ELF object, all on rustos. Build `tools/llvm/build-llvmtest.sh` (-> `target/llvmtest`, 40 MiB static-PIE linked by `rld`), run `cargo xtask llvm-test` (puts it on the data disk with `RUSTOS_LLVMTEST`, boots, runs `/data/llvmtest`)
- [x] zlib/zstd off; threads use rlibc pthreads
- [ ] `llvm-config` for the cross build, consumed by rustc's `rustc_llvm` (system-libs flags unverified)
- [ ] build time/RAM numbers recorded (not measured yet)
- [x] rebuild libc++ and the 3 LLVM objects that referenced `time`/`nanosleep` mangled (18f; `stubs.cpp` deleted)
- [x] `dlopen` & co. come from rlibc: forwarded to the interpreter, failing with a message in static programs such as `llvmtest` (18f). LLVM plugin loading is still unsupported

## 18d-5: rustc hosted on rustos
Approach (decided 2026-11-14): no bootstrap/`x.py`. The rustc 1.100.0 source tarball (vendored deps included) is unpacked in `target/rustc-src` and `rustc-main` is built with the host stage0 rustc (same version) through plain cargo, `-Zbuild-std` over our patched std, `--target std-port/x86_64-unknown-rustos.json`, and bootstrap's environment variables set by hand. Every source change is a patch in `patches/rustc` (ADR 0015; it replaced `tools/rustc/patch-vendor.py`), applied to a fresh unpack by `tools/rustc/prepare.sh`: cargo never re-checks directory-source crates, so after editing a vendored crate delete its dir under `target/rustc-build/**/build/<crate>`.
- [x] source fetched and the whole front end (`rustc_driver`) type-checks for `target_os = "rustos"`
- [x] vendored crates patched: `memmap2 0.2.3` (real mapping over `std::os::rustos::mem`), `getrandom 0.3.3` (reads `/dev/random`), `ctrlc` (no-op), `libloading 0.9` (rustos accepted by its `cfg(unix)` gates; uses our `dlopen`), `libc` (new `rustos.rs` from `tools/rustc/libc-rustos.rs`, only what rustc uses)
- [x] compiler patches: `rustc_session::filesearch::dll_path` (Err), `rustc_fs_util` (`path_to_c_string`), `rustc_driver` becomes an rlib
- [x] std gained a thin `std::os::unix` for rustos (`ffi::{OsStrExt, OsStringExt}`, `std-port/os/rustos_unix`); more of it will be needed (fs/process/io ext traits) as the build proceeds
- [x] `cargo check -p rustc-main --features llvm` passes; `tools/rustc/llvm-config` (a shell stand-in describing `target/llvm/cross`) and `tools/rustc/rustos-{cc,cxx}` (compiler wrappers for the `cc` crate) feed `rustc_llvm`
- [x] release build + link of `rustc-main` (`tools/rustc/build.sh`; ~3 min compile on 12 cores, 129 MB static-PIE). Link needed: rld `--allow-multiple-definition` (new), `libc.a` + `tools/llvm`'s `user/llvmtest/stubs.cpp` shims (dl*, mangled time), `__dso_handle` in rlibc
- [x] **`rustc --version` runs on rustos** (data disk + 2 GiB RAM: `RUSTOS_MEM=2G RUSTOS_LLVMTEST=<rustc_main> cargo xtask run`, then `/data/llvmtest --version`; the hook name is historical)
- [x] **`std` hello compiled, linked (rld) and run on rustos by the on-target rustc**: `tools/rustc/run-target.sh 'export RUSTC_BOOTSTRAP=1' '/data/llvmtest -Zunstable-options --target /usr/lib/rustos/targets/x86_64-unknown-rustos.json -C linker=rld -C link-arg=--no-dynamic-linker -C link-arg=-znorelro -o /tmp/hello /usr/lib/rustos/examples/std-hello/main.rs' /tmp/hello`. Needed on the way: rustos as a built-in rustc target (host spec; programs still use the JSON target because JSON targets are hashed into the sysroot), std `split_paths/join_paths/current_exe(argv0)/home_dir`, std `_start` running `.init_array`, std's `cshim` symbols weak (libc.a's allocator must be the only one), `CFG_DEFAULT_CODEGEN_BACKEND=llvm`
- [x] `cargo xtask rustc-test` (needs `tools/rustc/build.sh` first; the whole boot takes ~40 s): `--version`, a `std` program, a `no_std` program (exit code 42 through a raw `syscall`), and a procedural macro
- [x] **proc-macro loading**: rustc is now a *dynamic* executable (`/lib/ld-rustos.so` interpreter, `dl*` from it) so `dlopen` of a proc-macro `.so` works. Needed: `proc_macro` + `rustc_literal_escaper` rlibs in the sysroot, `rld` keeping the non-loaded `.rustc` metadata section and writing a minimal section header table for it (rustc reads crate metadata by section name; other `rld` output still has no section headers), `rld` not exporting symbols in unloaded sections, the crate locator accepting the built-in `x86_64-unknown-rustos` host tuple for JSON-target rlibs, and std `_start` running `.init_array` also under an interpreter
- [ ] timing/RAM numbers for the on-target compile
- [x] the sysroot (`/usr/lib/rustos/lib/rustlib/x86_64-unknown-rustos/lib`), found by rustc from its own path; no `--target` needed (18f)
- [x] linker invocation: rustc runs `rust-lld` from the sysroot's tools directory, a link to `/bin/rld` (18f)
- [ ] OS gaps expected: big stacks for the main thread (`RUST_MIN_STACK`, 8 MiB+), `mremap`, `madvise` stubs, `getrusage`, `RLIMIT_*`, `/proc/self/exe` (`current_exe`), `fcntl` locks, `posix_spawn` file actions, `readdir` ordering, large file mmap (rmeta), `pipe` + `poll` jobserver, `utimensat`, `O_CLOEXEC` atomic creation, `fsync` directory

## 18e: cargo, kernel build
Survey (2026-11-14, `tools/rustc/cargo-check.sh`: `cargo check` of `target/rustc-src/src/tools/cargo`, which is its own workspace using the root `vendor/`, for the rustos target). Nothing is fixed yet; the first run fails in:
- std `os::unix` shim too thin: needs `fs::{MetadataExt (uid, mtime, mtime_nsec, atime, atime_nsec, ...), PermissionsExt, symlink, FileTypeExt, OpenOptionsExt}`, `io::{AsRawFd, RawFd, ...}`, `process::{CommandExt, ExitStatusExt}`, `net`/`SO_*` (hit by `filetime`, `socket2`, `is_executable`, `home`, `gix-sec`, `gix-config-value`, `cargo-util-schemas`, `cargo-credential`)
- `libc` crate module (`tools/rustc/libc-rustos.rs`) lacks `getpwnam`, `geteuid` & co. (`home`, `gix-sec`)
- `getrandom 0.4.x` needs the same rustos backend as 0.3.3 (`patches/rustc`)
- C build scripts that must be cross-compiled with `tools/rustc/rustos-cc` or switched off: `libz-sys` (use `static` build via cc), `libsqlite3-sys` (bundled), `libnghttp2-sys`; still to come: `curl-sys`, `libgit2-sys`, `openssl-sys`, `ssh2`. Plan: build cargo with `--no-default-features`-style trimming where possible (git and HTTP are not needed offline; the offline, path/vendored-source workflow is the target)
Tasks:
- [x] extend the std `os::unix` shim and the libc module until `cargo check` of cargo passes (**passes since 2026-11-14**, with the network stack stubbed; see below). Done (2026-11-14): std `os::unix::{fs (MetadataExt, PermissionsExt, FileTypeExt, OpenOptionsExt, DirEntryExt, FileExt, symlink), io (RawFd, AsRawFd), process (CommandExt, ExitStatusExt)}` + `os::fd`; `patch-vendor.py` `unixy()` makes `filetime home is_executable gix-sec gix-config-value url tar` and cargo's own tree treat rustos as `unix` in their cfgs; `getrandom 0.4` backend; libc module grew (`timeval passwd pollfd winsize`, `S_IF*`, `F_GETFL/SETFL`, `O_NONBLOCK`, `POLL*`, `uid/gid/getpw*`, `utimes` family, `poll`, `ioctl`, `dup`); rlibc gained `utimes/lutimes/futimes/futimens/utimensat`, an `ioctl` stub (ENOTTY), `sys/ioctl.h`, more errno values. `tools/rustc/cargo-check.sh` runs the check (clear `target/cargo-build/x86_64-unknown-rustos/debug/build/<crate>` after editing a vendored crate). **Network stack stubbed for now (decided 2026-11-14; restore in M19)**: `socket2` is replaced by a stub whose `Socket::new` fails with Unsupported (`patch-vendor.py`, marker `RUSTOS-STUB`; swap back to the real crate + libc socket support in M19), and the build scripts of `libssh2-sys libnghttp2-sys libgit2-sys curl-sys openssl-sys` return early for rustos (so the C libraries are not built; linking cargo needs stub C symbols or the real libs). Run the check with `LIBZ_SYS_STATIC=1 tools/rustc/cargo-check.sh`. `openssl-sys` is a stub (`pub fn init() {}`, marker `RUSTOS-STUB`; the real bindings need OpenSSL) and `git2` skips `openssl-probe`. **To restore in M19** (all marked `RUSTOS-STUB`/`RUSTOS-GIT2` in `patch-vendor.py`): `socket2`, `openssl-sys`, the early-return build scripts of the five network `-sys` crates, the git2 tweak. Old note: `socket2` (no sockets: `cargo` pulls it via `curl`; options: stub `sys` that fails at runtime, or build cargo without `curl`/`git2` by patching them to stubs), and the C build scripts of `libz-sys`/`libsqlite3-sys`/`libnghttp2-sys` (zlib needs `LIBZ_SYS_STATIC=1` + the errno fix just made; nghttp2 needs `<arpa/inet.h>`, i.e. a sockets header stub; sqlite needs the new errnos)
- [x] **cargo built for rustos and run on-target** (2026-11-14): `tools/rustc/build-cargo.sh` (~1.5 min; links with `tools/rustc/netstubs.c`, which stands in for libcurl/libgit2/libssh2/nghttp2: init functions succeed, everything else fails), `cargo xtask cargo-test` boots with the on-target rustc as `/data/llvmtest` and cargo as `/data/cargo` (`RUSTOS_DISK_BINS="name=path ..."` puts extra files on the data disk) and runs `tools/rustc/cargo-hello.sh`: `cargo new`, `cargo build --offline -j1` with `rld` as linker (`tools/rustc/cargo-config.toml`), runs the result, no-op rebuild. A debug build of a hello crate takes ~38 s under QEMU/TCG. Needed on the way: std `Path::is_absolute` for rustos (was false for `/x`), `jobserver` patched to run without a cross-process jobserver (rustc *and* cargo), `rld` `RLD_LIST_UNDEFINED=FILE` debug aid (lists undefined symbols instead of failing at the first; never ship a binary linked that way: they resolve to 0). Original note: (`cargo build`, not just check: needs stub C symbols for curl/libgit2/libssh2/nghttp2 or a link with `--unresolved-symbols`/weak stubs; zlib and sqlite C code do build) and run on-target (`cargo --version`, then `cargo build --offline` of a hello crate with the on-target rustc; needs a `RUSTC` pointing at `/data/llvmtest` and a jobserver-free `-j1` first)
- [x] **workspace userland builds on-target** (2026-11-14): `cargo xtask ws-test` (~15 min under QEMU TCG, not part of `cargo xtask test`) copies the repo (without `target/` and `.git`) to `/data/ws` (`RUSTOS_DISK_TREES="dest=srcdir"`), boots, and runs `tools/rustc/ws-build-all.sh`: `cargo build --release --offline -j1 --workspace` in `userstd/` with the prebuilt sysroot (no `-Zbuild-std`; `userstd` has no registry dependencies, only path crates), then runs `hello-std` and `wc` from the result. All of `utils` (31 binaries incl. `rld`, `install`), `stdtest`, `hello-std`, `dltest` and the `stdplug` cdylib build (13 min 10 s, `-j1`, 3 GiB RAM). Notes: the whole repo must be on the disk because the `crates/*` manifests inherit from the root workspace; `RUSTOS_LIBDIR=/lib` for `dltest`'s `build.rs`.
  - Fixed on the way: `url`'s rustos `cfg!` handling (a `file:` prefix meant for redox made every path dependency fail with "invalid path url"); **cargo never exited after "Finished"** whenever more than one unit was queued with `-j1`: the wasm jobserver `Helper::join` waits for a helper thread blocked in `acquire()` (patch: release a token first, marker `RUSTOS-HELPER`).
  - Gaps seen: the bin target of the `rld` package failed to compile with the shipped sysroot (it was stale: fixed in 18f, the staged tree is fingerprinted); a rustc fatal error aborted with "failed to initiate panic, error 5" (fixed in 18f: compile errors exit 1); `stdtest` needs `/bin/stdtest` and so cannot run from the build directory. The on-target shell truncates input lines and has no `2>&1`; write scripts to the disk instead of typing long commands.
- [x] **kernel builds on-target and boots in QEMU from the image it produced** (2026-11-14). `tools/rustc/kernel-build.sh`: `cargo build --release --offline -j1 --package kernel --target x86_64-unknown-none` in the repo copy at `/data/ws`, with `/data/vendor` (output of `cargo vendor`, 14 crates, 4 MB) and `/home/.cargo/config.toml` (= `tools/rustc/cargo-home.toml`: source replacement, `linker = "rld"` for `x86_64-unknown-none` and for the host triple, which build scripts and proc-macros use). 9 min 30 s, 739 KB kernel.
  - **`rld` linker-script mode** (`crates/rld/src/script.rs`, `link_script` in `link.rs`; `-T file`/`--script=`): the subset `kernel/linker.ld` and `user/link.ld` use (`ENTRY`, `PHDRS`, `SECTIONS` with `. = expr;`, `sym = expr;`, `ALIGN`, `CONSTANT(MAXPAGESIZE)`, `KEEP(*(...))`, `:phdr`, `/DISCARD/`). Output is `ET_EXEC` at the script's addresses, `PT_LOAD` per phdr (or per permission change without `PHDRS`), `PT_TLS`, no dynamic section; a GOT (absolute addresses, no relocations) goes at the end of `.data` when the code needs one; 32-bit absolute relocations are allowed. Sections the script does not place are an error. `RUSTOS_LINKER=rld cargo xtask test` now links the kernel and the fixed-address `no_std` programs with it too (all of `cargo xtask test` passes that way). Host tests: `cargo test -p rld` (parser, and a script-linked program that runs natively).
  - Toolchain: `cargo xtask toolchain` adds `core`/`alloc`/`compiler_builtins` for `x86_64-unknown-none` to the sysroot (copied from the host's rustup; same rustc version; the `.rmeta` files must come along, the rlibs only hold a metadata stub). `RUSTOS_KERNEL_BIN=path` makes xtask boot a kernel built elsewhere.
  - Verified: the kernel built on-target with `--features selftest` (`tools/rustc/kernel-build-selftest.sh`, 10 min 22 s) passes the whole `cargo xtask test` (2 boots, disk consistent) when booted with `RUSTOS_KERNEL_BIN`.
  - **Native image builder**: `install --image FILE [--size-mib N] [--root-mib N] [--kernel FILE] [--toolchain]` (the installer, pointed at a file; the options changed with ADR 0012, it used to take `--esp DIR --data DIR`) writes a GPT image with the FAT32 ESP (from `/boot`, with `--kernel` replacing the kernel) and the RFS root partition holding the machine's own system. `cargo xtask selfimage-test` (about 12 min, not part of `cargo xtask test`): the machine builds the kernel, copies it into an ESP tree (Limine files, `limine.conf` and `initramfs.tar` come from the host's `target/esp`), writes `/data/boot.img` (130 MiB), the host copies it out (`rfstool cat`) and boots it as the only disk.
  - Fixed on the way: `dlopen` rejected library paths of 64+ bytes ("bad library name"; now 255), which made rustc fail with "can't find crate" for every proc-macro that cargo builds in its deep `target/` directories.
  - Gaps: the initramfs is still packed on the host (since 18f `ustar` has the tar writer xtask uses, but the C test programs and the C++/LLVM builds need clang, which is not on the target); `strip` damages rlibs but is not needed.
  - 18f: `install --image` copies the toolchain only with `--toolchain` (a disk install copies it by default), and the installer measures what it will copy (`rfs::mkfs_capacity`) and stops before writing anything if it does not fit.
- [x] resource table (measured under QEMU TCG on the development PC, 4 vCPUs; the 18e column with `-j1`, the 18f column with cargo's default jobs (4) and no configuration; no real hardware run yet):

  | what | 18e (`-j1`) | 18f (default `-j`) | notes |
  |---|---|---|---|
  | boot to shell | 10-15 s | 10-15 s | |
  | `cargo new` + debug `cargo build` of a hello crate | 38 s (no-op rebuild 0.3 s) | | |
  | `userstd` workspace, release (12 crates incl. 31 utilities, `stdtest`, `libcmix`) | 13 min 10 s | 8 min 07 s | |
  | kernel, release + LTO | 9 min 30 s (with `selftest` 10 min 22 s) | 6 min 44-47 s | 739 KB / 878 KB |
  | kernel build + boot image (`selfimage-test`) | about 12 min | build 6 min 44 s, then a few seconds for the image | 130 MiB image (passes, 2026-11-15) |
  | programs on the disk | rustc 129 MB, cargo 27 MB | | toolchain tree 256 MB |

  RAM: every run used 3 GiB (`RUSTOS_MEM=3G`); the lower bound has not been probed yet (the kernel build was not memory-starved at 3 GiB). Disk: 1000 MiB was enough with 506 MiB used for toolchain tree (256 MB incl. the sysroots for both targets), the repo, vendored crates, three target directories and the 130 MiB image; 700 MiB suffices for the `userstd` build alone. Real-hardware build times are not measured (that needs the hardware stage, see HARDWARE.md); everything above is emulated.

## 18f: toolchain bones (2026-11-15, ADR 0011)
Goal: the toolchain on the machine is used like any other (`rustc main.rs`, `cargo build`), with
nothing propped up by link flags, shims or duplicate-definition overrides.
- [x] rustc reports compile errors and exits 1 (was: abort 134). Cause: two runtimes in one process; rlibc's `dl_iterate_phdr` relied on `__libc_start`, which never runs in a std program. ABI v8 `start_info`/`exe_path`; rlibc and std get start-up data from the kernel when their start code did not run (also fixes rlibc's `environ` and the `pthread_create` TLS template inside rustc). Test: selftest "a std program linked with libc.a" (`userstd/libcmix`) and `rustc-test` ("compile-error-exit 1")
- [x] `dl_iterate_phdr`/`dladdr` over all loaded objects in `ld-rustos.so`; rlibc/std forward to it; rlibc `dlopen` & co. (selftests `dltest`, `ctest-*`)
- [x] one unwinder: libc++ without its own libunwind; `std-port/lib/libunwind.a` rebuilt from LLVM 23.1.5, thread-safe; rustc and cargo link without `--allow-multiple-definition`; `llvmstubs.o`/`dlstubs.c` deleted
- [x] rld archive semantics as lld (first member defining a needed symbol wins; `crates/rld/tests/link.rs::first_archive_defining_a_symbol_wins`); rlibc's panic handler is its own archive member (`programs/runtime/rlibc/panic`)
- [x] sysroot layout `/usr/lib/rustos` (+ `/usr/bin/{rustc,cargo}`), rustc's sysroot from `exe_path`, `rust-lld` link to `/bin/rld`; no `--target`, `-C linker`, link args, `RUSTC_BOOTSTRAP` or cargo config on the machine (`cargo-test` uses none, `cargo-config.toml` deleted)
- [x] built-in target and the host JSON are checked to be identical (`rustc-test` compares `--print target-spec-json`); `relro-level: off` in the spec replaces `-znorelro` everywhere
- [x] `std::os::rustos` is stable (no `#![feature(rustos_ext)]`); std `Command` searches `PATH`; `home_dir` falls back to `/etc/passwd`; root's home is the persistent `/root`
- [x] the staged toolchain is fingerprinted (`toolchain::ensure`) and includes rustc and cargo
- [x] the image build needs no `tar`, `ar`, `nm`, `objcopy`: `ustar::Builder`, `libc.so` = rlibc's `cdylib`, `crt1.o` from `crt/crt1.rs`; clang only for the C test programs (and the C++/LLVM cross builds)
- [x] `install` copies the toolchain to the installed disk (installer built with `RUSTOS_TOOLCHAIN=1`, default stick size 1 GiB)
- [x] toolchain pinned: `rust-toolchain.toml` says `1.100.0` (std-port anchors, the rustc source and the LLVM libraries must all match it)
- [ ] the userland that `cargo xtask` builds is not yet built *by* the machine as a whole: xtask itself would have to run on rust_os (it is a std program; the remaining host-only steps are clang for the C test programs and `ar`/`strip` for the rld test fixtures)
- [ ] `std::backtrace` symbol names (rld writes no `.symtab`; std's symbolizer is not ported)
- [ ] RELRO (`PT_GNU_RELRO` applied by `relocate_self`/`ld-rustos.so`, then `relro-level: full`)

## Discovered gaps log (newest first)
- 2026-11-15 (18g): after ABI v9 grew `Stat`, the rustc and cargo built before it crashed on the machine (`stat` wrote past their buffers: page fault at 0, status 139), and nothing noticed: xtask installed whatever binaries existed. Now `tools/rustc/build*.sh` record the std they were built against (`<binary>.std-stamp`, = `target/rustos-std/stamp`), and xtask refuses to stage a compiler whose std is not the current one (`toolchain::check_built_against_current_std`). Any change to `std-port` or `crates/abi` therefore means rerunning both scripts.
- 2026-11-15 (18g, on the E2-9000e): the hardware-test installer panicked at boot ("memory allocation of 24679424 bytes failed"): its initramfs carried a second, complete system (`/install/esp/boot/initramfs.tar` with the test fixtures) and tmpfs kept file data on the 32 MiB kernel heap. The normal installer installed fine but carried no toolchain, and the installed layout showed every directory twice (`/usr` and `/data/root/usr`). Fixed by ADR 0012: the disk is the root, the stick is a live system with the toolchain, tmpfs uses page frames.
- 2026-11-15/16 (18g): **parallel builds hung** (first seen once in `selfimage-test`, then in every `ws-test` once looked for): a deadlock in the kernel's frame allocator. A task was preempted while holding the `pmm::PMM` spin lock, and a task on the same CPU spun on it with interrupts off (inside the per-CPU frame cache `IrqLock`). Fixed by ADR 0013: holding a spin lock disables preemption (`sync::SpinLock`), `PMM` is an `IrqLock`, debug builds catch a spin-lock holder that blocks. Found with the new Ctrl-T status report and a gdb stub attached to the hung VM.
- 2026-11-15 (18f): `install --image` copied the toolchain into the 64 MiB image whenever the running system had one and failed half-way with `NoSpc`. Now an image gets it only with `--toolchain`, and every install measures its contents against the new volume first (`rfs::mkfs_capacity`).
- 2026-11-15 (18f): a std program linked with `libc.a` had no working `dl_iterate_phdr`, `environ` or `pthread_create` TLS (rlibc's start code never ran): rustc aborted on compile errors. Fixed with ABI v8 (see 18f).
- 2026-11-15 (18f): rld loaded every archive member that defined a needed symbol in the same pass, so two archives defining a symbol (std's and rlibc's panic handler) collided; lld takes the first. Fixed.
- 2026-11-15 (18f): `target/toolchain` was reused whenever it existed, so data disks carried a stale std; now fingerprinted.
- 2026-11-15 (18f): std's `Command` only looked in `/bin` (ignored `PATH`): cargo could not find a rustc elsewhere and rustc could not find its linker in the sysroot.
- 2026-11-13 (18d-4): `exec`/`spawn` read the whole program into the kernel heap, so a 40 MiB binary panicked ("memory allocation of 41665560 bytes failed"). Fixed: `proc::ImageSource` (`FileImage` reads segments in 64 KiB chunks; `elf::Elf::parse_prefix` takes only the first 1 MiB; program headers and `PT_INTERP` must lie in it). The interpreter is still read whole.
- 2026-11-13 (18d-4): `<time.h>` declared `time`/`clock_gettime`/`nanosleep` outside `extern "C"`, so C++ code referenced mangled names (fixed in the header; already-built libc++/LLVM objects still need a rebuild). Added `logb`, `logbf`, `scalbln` to rlibc.
- 2026-11-13 (18d-4): the test data disk must be bigger than 32 MiB for large fixtures (`make_disk` uses 160 MiB when `RUSTOS_LLVMTEST` is set). QEMU's 256 MiB RAM leaves ~174 MiB free; the 40 MiB program is copied into fresh frames at exec (no demand paging from the file yet).
- 2026-11-13 (18d-4): static programs have no `dlopen`/`dlsym`; LLVM's `DynamicLibrary` references them. `__tls_get_addr` was not needed.
- 2026-11-13: the selftest `kernel heap supports Box, Vec and BTreeMap` compares the global heap counter and failed once by 32 bytes (another CPU allocating meanwhile); passed on rerun. Make it per-CPU/tolerant.
- 2026-11-13: `Command::output()` children of a stack overflow now exit 134 (std reporter) instead of 139.
- 2026-11-13: libc++ now has LOCALIZATION/WIDE_CHARS on (FILESYSTEM off); `libc++.a` embeds libc++abi + libunwind (link only it).
- 2026-11-13: no real `long double` (strtold is an approximation); wchar functions are minimal (UTF-8 only); `dl_iterate_phdr` sees the main program only.
- 2026-11-13: `tools/cxxrt/build.sh` needs `libc` in the sparse LLVM checkout too. Libs under the scratchpad are ephemeral: rebuild with the script before `RUSTOS_CXX_RT=...`.
- 2026-11-13: C++ shared libraries lack crt/`__dso_handle` support; linking C++ into `-shared` is untested.
- 2026-11-13: compilers elide unused `new` of huge sizes; the bad_alloc test must keep the pointer `volatile`.
- 2026-11-13: libunwind needs `PRIdPTR` & co, `link.h`, `ElfW`, `Dl_info` (fixed). libc++ needs the items under "libc gaps". `rld` output has no section headers so `readelf --debug-dump` cannot be used on it (verification goes through libgcc instead).
- 2026-11-13: `dl_iterate_phdr` only sees the main program; dynamically linked programs cannot unwind through shared libraries yet.
- 2026-11-13: initramfs is copied into the 32 MiB kernel heap, so big test fixtures must be stripped or live on the data disk.
