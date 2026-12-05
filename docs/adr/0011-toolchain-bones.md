# ADR 0011: toolchain bones (one runtime state, one unwinder, a real sysroot)

Status: accepted (M18f). M18e had cargo, rustc and the kernel building on rust_os, but on props:
the on-target rustc crashed ("failed to initiate panic, error 5", status 134) on every compile
error, rustc's link needed `--allow-multiple-definition` and C++ shims, every invocation needed
`RUSTC_BOOTSTRAP=1 -Zunstable-options --target <json> -C linker=rld -C link-arg=...`, the sysroot
path was hard-coded in rustc, and the staged toolchain tree went stale silently. This ADR records
the structural fixes.

## Decisions
- **Start-up data belongs to the process, not to whichever start code ran.** A Rust `std` program
  linked with the C library (rustc, cargo: LLVM and other C code need it) runs std's `_start`, so
  rlibc's `__libc_start` never runs. rlibc's `dl_iterate_phdr` (the strong symbol, so the one in
  use) then reported no objects: the unwinder found no FDEs and gave up (error 5 =
  `_URC_END_OF_STACK`), and rlibc's `pthread_create` (LLVM's threads) had no TLS template and its
  `getenv` no environment. ABI v8 adds `start_info` (the process's `StartInfo`, which now also
  carries `argc/argv/envp` and the interpreter's program headers) and `exe_path` (the canonical
  program path). rlibc (`thread::start_info`) and std (`call::start_info`) fall back to them, so
  either runtime works no matter who started the program.
- **The interpreter is the authority on loaded objects.** `ld-rustos.so` records every object's
  program headers and exports real `dl_iterate_phdr` (program, interpreter, libraries; called on
  a snapshot, outside the loader lock) and `dladdr` (nearest dynamic symbol). The copies in rlibc
  and std forward to the interpreter's own export (looked up in its dynamic symbol table via
  `StartInfo.interp_*`, `dynlink::iterate_phdr`/`interp_symbol`) and report just the program when
  there is none. Unwinding through shared libraries and `dladdr` work. rlibc also provides
  `dlopen/dlsym/dlclose/dlerror` the same way; in a static program they fail with a message.
- **One unwinder per program.** libc++ is built with `LIBCXXABI_ENABLE_STATIC_UNWINDER=OFF`;
  `std-port/lib/libunwind.a` (LLVM's libunwind, built by `tools/cxxrt/build.sh`, thread-safe
  over `pthread_rwlock`, which std's shim provides in pure Rust programs) is the unwinder of Rust
  and C++ code alike. C++ programs link `-lc++ -lunwind`. Its LLVM version is recorded in
  `std-port/lib/README.md` and checked by xtask against the pinned toolchain.
- **No duplicate definitions to paper over.** rlibc's panic handler is its own crate
  (`programs/runtime/rlibc/panic`), so in `libc.a` it is an archive member that only a C program loads (std
  defines the symbol first otherwise). rld now resolves archive members like lld: the first member
  in command-line order that defines a needed symbol is loaded, and nothing else on its account.
  rustc and cargo link without `--allow-multiple-definition`; `user/llvmtest/stubs.cpp` (time and
  dl shims) is gone after rebuilding libc++ and LLVM against the fixed headers.
- **The toolchain is a rustc sysroot** at `/usr/lib/rustos` (`bin/{rustc,cargo}`,
  `lib/rustlib/x86_64-unknown-rustos/{lib,bin}`, `lib/rustlib/x86_64-unknown-none/lib`,
  `lib/rustlib/src/rust/library`, `lib/{crt1.o,libc.a,libc.so}`, `include/`), with
  `/usr/bin/{rustc,cargo}` links. rustc's sysroot comes from its own path (`dll_path` =
  `current_exe` = `exe_path`), not a constant. Both target specs name `rust-lld` as linker, and
  `lib/rustlib/x86_64-unknown-rustos/bin/rust-lld` is a link to `/bin/rld`, so rustc finds our
  linker for the rustos and the kernel target without configuration.
- **Built-in target = JSON target.** The on-target rustc has `x86_64-unknown-rustos` built in;
  the sysroot is built on the host from `std-port/x86_64-unknown-rustos.json`. The crate locator
  treats the two spellings as one target (patch), and `cargo xtask rustc-test` proves they are
  the same by comparing `--print target-spec-json` of both. Link conventions live in the spec
  (`relro-level: off`), not in `-C link-arg`s; lld's `--no-dynamic-linker` was a no-op.
- **Stable platform API.** `std::os::rustos` is marked stable in our std (it is the platform's
  API, like `std::os::unix`), so programs using it build with a stable rustc; on rust_os nothing
  needs `RUSTC_BOOTSTRAP`.
- **Runtime conventions the tools rely on:** std's `Command` searches `PATH` (the child's if
  changed, else the parent's, else `/bin:/usr/bin`, as rlibc's `execvp` does); `home_dir` falls back
  to `/etc/passwd`; root's home is `/root`, which is persistent (on the root disk since ADR 0012).
- **Freshness:** the staged tree carries a fingerprint of everything it is made from
  (`toolchain::ensure`); a disk never gets an old std or C library.
- **Host tools out of the image build:** `libc.so` is rlibc's `cdylib` output (no `ar x`, `nm`,
  `objcopy`; `compiler_builtins` is built one codegen unit per intrinsic, as std's workspace does,
  so its hidden copies of libm/mem functions are not loaded next to ours), `crt1.o` is
  `rustc --emit obj` of `crt/crt1.rs`, the initramfs is written by `ustar::Builder`. clang is only
  needed for the C test programs and the C++/LLVM cross builds; `ar`/`strip` only for the rld
  test fixtures.
- **Installing:** `install` copies the toolchain to the new disk when the running system has it
  (an installer stick built with `RUSTOS_TOOLCHAIN=1`; `--no-toolchain` skips it); `install --image`
  only with `--toolchain`. The installer measures everything it will copy against the volume it
  will make (`rfs::mkfs_capacity`, the same layout code as `mkfs`) and refuses before erasing
  anything if it does not fit.

## Not done
RELRO is not applied by anyone (hence `relro-level: off`); `std::backtrace` has addresses only (rld
writes no `.symtab`, and std's symbolizer is not ported); the shell has no `PATH` search (scripts
call `/usr/bin/rustc`); no C compiler on the target. See docs/BACKLOG.md.
