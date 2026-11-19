# ADR 0009: Self-hosting plan (M18)

Status: proposed; stages 18a and 18b implemented. Written at the start of M18. Paths under `/data` below are historical: since ADR 0012 the toolchain is in `/usr/lib/rustos` on the root disk.

## Context
M18's goal is `cargo build` of this workspace running on rust_os. The roadmap lists the pieces
(linker, rustc, std, cargo, kernel build) but not the order, nor what each needs from the OS.
This ADR records the dependency analysis and a staged plan so each stage ends in something
that can be checked in QEMU. Items marked (verify) are from general knowledge of the upstream
projects and must be confirmed when the stage starts; they are not measured here.

## What the toolchain needs from the OS
| Need | Today | Gap |
|---|---|---|
| C++ runtime (libc++, libc++abi, libunwind) for LLVM, lld, `librustc_llvm` | none; rlibc is C only | **largest gap**: C++ exceptions, static init/fini order, `dl_iterate_phdr`, `__cxa_*`, RTTI. Unwinding across objects is a BACKLOG item |
| Unwinding | std panics abort (134) | rustc uses panics internally (catch_unwind for ICE reporting, fatal errors); (verify) it can run with abort for a first stage, but LLVM built with exceptions disabled is needed to match |
| Threads | `thread_create`, futex, pthreads in rlibc, std threads | rustc spawns a thread with a large stack (hundreds of MiB, lazily committed: demand paging OK); thread-ids/`thread_join` gaps in BACKLOG |
| Memory | lazy `map`, COW, OOM killer, 4 GiB+ RAM | rustc/LLVM peak RSS for a stage-1 compile is large (verify; plan for >= 2 GiB just for `core`+`std`). `mremap` missing (allocators use it; fall back to map+copy) |
| Signals | SIG_DFL/SIG_IGN only | LLVM installs handlers for crash reporting (can be disabled/stubbed); rustc ignores SIGPIPE; `sigaction` must at least succeed |
| Process spawn, pipes, env | `spawn2`, `fork/exec`, `pipe2`, `poll` | cargo and rustc use `Command` heavily: fine. Need `waitpid` on groups only if jobserver is used (cargo's jobserver uses a pipe: OK) |
| Files | symlinks, hardlinks, flock, mmap (file), ftruncate, fsync, utimes | cargo needs `flock` (have), `rename` atomicity (have), mtime resolution (ns: have). rustc reads rlibs with `mmap` (have). `fcntl` locks, `O_EXCL`/`O_TMPFILE` semantics to be checked |
| Time | monotonic + realtime clocks | fine |
| TLS | general-dynamic only in libraries; no `TPOFF64` | LLVM/libc++ built as static executables use local-exec/initial-exec: static link avoids this entirely |
| Disk | RFS up to ~4 TiB files; 4 GiB default data partition | a rust-src + vendored crates + target dir needs several GiB; installer `--data-mib` must be raised, document minimum |
| Terminal | pty, no termios | cargo/rustc only query isatty and (optionally) width: `isatty` must work, `COLUMNS` fallback |

## Options considered
1. **Port upstream rustc (LLVM backend) via cross-compilation.** Requires cross-building LLVM
   and a C++ runtime for rustos (~everything in the first row). Highest fidelity, highest cost.
2. **Port rustc with the Cranelift backend** (`rustc_codegen_cranelift`, pure Rust). Removes
   LLVM from *code generation*, but (verify) rustc_driver still links LLVM unless built
   specially, and a linker is still needed. Possible later optimisation, not a shortcut for
   stage 1.
3. **Self-written pieces first**: a static linker in Rust (our own ELF writer; `crates/elf`
   already parses) and a small C compiler / `tcc` port, run on-target, to prove the OS can
   host a build before attempting rustc. This is the roadmap's "stepping stone".

## Decision (proposed)
Go in stages; do not start the C++ runtime until the stepping stones are green.

- **18a: on-target linker.** A Rust `std` program `rld` (`userstd/`) that links static-PIE rustos
  ELF objects/rlibs/`libc.a` into an executable, reusing `crates/elf` and `crates/dynlink`
  knowledge. Test: link the existing `hello` objects on-target and diff behaviour against the
  host-linked binary. Decides whether rust-lld is needed at all (it needs the C++ runtime;
  a Rust linker does not).
- **18b: installable toolchain layout.** Ship `libc.a`, headers, `crt1.o`, the patched `std`
  sources and `x86_64-unknown-rustos.json` into the image (BACKLOG "Toolchain"). Pure
  packaging, host-checkable with `cargo xtask installer`.
- **18c: stepping-stone compiler** (tcc port or tiny C compiler) building `user/ctest`
  on-target. Exercises exec/pipe/mmap/fs under a real compile load and flushes out kernel
  bugs cheaply.
- **18d: C++ runtime** (libc++abi/libunwind on rlibc, exceptions, `dl_iterate_phdr`, signal
  `sigaction`, `mremap`) and a static LLVM/rustc cross-build. This is where the effort is;
  re-estimate after 18a-c.
- **18e: `std` and `cargo` on-target, then the kernel build** and boot of the produced image
  (needs a native image builder: reuse `xtask` logic as a rustos program, `crates/gpt` and
  `xtask/src/fat32.rs` are already host-tested pure Rust).
- Resource targets and the build-time table come from running 18c onwards under QEMU and on the E2-9000e.

## Consequences
- Early stages need no new kernel features and give a regression workload for the VMM/RFS.
- The C++ runtime is isolated into one stage with a go/no-go checkpoint: if too costly,
  the fallback is a Cranelift-only or self-written Rust compiler rather than upstream rustc.
- Gaps found above feed `docs/BACKLOG.md`; nothing here changes the ABI yet.

## 18a result: `rld`
`crates/rld` (library + host binary + `/bin/rld`): ELF64 x86-64 `ET_REL` objects and GNU `ar`
archives in, static-PIE out (R/RX/RW `PT_LOAD`s, `PT_DYNAMIC` with only `R_X86_64_RELATIVE`,
`PT_TLS`, no section headers, file offset == vaddr). Archive members are pulled until no needed
symbol is left (like `--start-group`), COMDAT groups deduplicated by signature, sections
garbage-collected from the entry point (and init/fini arrays). Relocations: `64 PC32 PLT32
PC64 GOTPCREL[X] 32/32S(abs only) GOTOFF64 GOTPC32 SIZE32/64`, TLS `TPOFF32/64 DTPOFF32/64
GOTTPOFF TLSLD TLSGD` (LD/GD relaxed to local-exec, which is what a static executable wants),
and `GOTPCRELX` mov/call relaxation. Not done: `.eh_frame` (dropped, so no unwinding until 18d),
shared objects/dynamic symbols, common symbols, string merging, `.symtab`, section headers.
Verified by `cargo test -p rld` (clang-built objects, run natively on Linux) and the `rld`
kernel selftest, which links `user/ctest` and `user/cfork` against `libc.a` inside rust_os and
runs the results. `xtask` packs the inputs under `/lib/rld-test` in test builds only.

### 18a addendum: shared objects, dynamic executables
`rld -shared` writes `.dynsym` (exports: all default-visibility globals, or the `global:` names
of a `--version-script`), `.hash` (SysV only), `.dynstr`, `DT_SONAME`; `.so` inputs become
`DT_NEEDED` (only if a symbol from them is used) and calls into them go through 16-byte PLT stubs
`jmp *slot(%rip)` bound eagerly via `GLOB_DAT` (what `ld-rustos.so` implements). TLS in libraries
stays general-dynamic (`DTPMOD64` GOT pairs, `__tls_get_addr` imported); in executables it is
relaxed to local-exec. Undefined symbols in a shared object are imports unless `-z defs`.
Within an object, references bind locally (as with `-Bsymbolic`). Cross-checked by glibc's
`ld.so` loading an `rld` shared object and executable (`cargo test -p rld`), by building the
whole OS with `RUSTOS_LINKER=rld`, and by relinking the interpreter and plugin libraries inside
the OS in the selftest.

### 18b: toolchain tree
`cargo xtask toolchain` stages `target/toolchain`, installed on the data disk at
`/usr/lib/rustos` (via the persistent root: `/data/root/usr/...`; `RUSTOS_TOOLCHAIN=1` with
`run`/`start`/`usb`). It holds `lib/` (`crt1.o libc.a libc.so`), `include/` (rlibc headers),
`targets/x86_64-unknown-rustos.json`, `src/library/` (patched std sources, ~80 MiB, input for
build-std on-target), `sysroot/lib/rustlib/x86_64-unknown-rustos/lib/` (prebuilt std rlibs; the
rmeta makes `libcore` 68 MiB) and `examples/` whose `build.sh` links with `/bin/rld`; the `std`
example's object files and response file come from `rld --reproduce` during the xtask build.
`cargo xtask toolchain-test` boots a disk with the tree and links + runs both examples.

### 18d progress and estimate
Done: unwind tables in `rld` (`.eh_frame` kept per live function, personality/LSDA kept alive
through the FDE, `.eh_frame_hdr` binary-search table, `PT_GNU_EH_FRAME`; `cargo test -p rld`
walks a stack with libgcc's `_Unwind_Backtrace`), `dl_iterate_phdr`/`dladdr`, `link.h`,
`elf.h`; LLVM 23.1.5 (the version rustc 1.100 links) `libunwind.a` compiles for rustos.
Known gaps found by the first libc++ attempt: `ldiv_t/lldiv_t`, `wchar.h`/`mbstate_t`,
`FP_NORMAL`... and `fpclassify`, `sched.h`, `strerror_r`, `aligned_alloc`, steady clock.
Remaining, in dependency order: finish libc++abi/libc++ and a C++ exceptions test program;
`panic=unwind` for the `std` port (`panic_unwind` + `_Unwind_*`), needed because rustc and
cargo use `catch_unwind`; signal handlers + `sigaltstack` (rustc's stack-overflow handler;
LLVM's crash handlers); cross-build LLVM (about two hours of CPU on 12 cores, libc++ needs
`LOCALIZATION` for a few LLVM files, to be verified); a rustc whose host target is
`x86_64-unknown-rustos` (the target spec and `target_os = "rustos"` have to be added to
rustc's own source tree and to every crate in its dependency graph that matches on
`target_os`); then rustc running on the OS exposes the kernel gaps (RLIMIT/stack size,
`mremap`, big mmap, threads with 100+ MiB stacks, process spawning for the linker). Each is
days, not hours; the whole is realistically weeks.
