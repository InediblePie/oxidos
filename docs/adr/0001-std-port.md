# ADR 0001: How the Rust `std` port is built

Status: accepted (M9)

## Context
Userland needs `std`. A `std` for a new OS normally means forking rust-lang/rust and adding a tier-3 target. We want to stay on the stable toolchain pinned in `rust-toolchain.toml` and not carry an 80 MB fork.

## Decision
- **Custom target** `std-port/x86_64-unknown-rustos.json` (`os = "rustos"`, SSE2 hard-float since M13, static, `has-thread-local`, `panic-strategy = abort`).
- **Patched copy of the toolchain's `rust-src`.** `cargo xtask std-setup` copies `library/` to `target/rustos-std/`, applies a small set of anchored text edits that add a `target_os = "rustos"` arm to the `cfg_select!` chains in `std/src/sys/**` (each edit asserts its anchor appears exactly once, so toolchain drift fails loudly), and copies our new files from `std-port/sys` and `std-port/os` over it. A fingerprint stamp re-prepares the copy when the toolchain or port files change.
- **`-Zbuild-std` on stable** via `RUSTC_BOOTSTRAP=1` and `__CARGO_TESTS_ONLY_SRC_ROOT` (points cargo at the patched library). Both are unsupported escape hatches; they are confined to `xtask`'s `std-build` and the `userstd/` workspace. The kernel and `no_std` userland still build with plain stable cargo.
- **The syscall ABI is shared verbatim**: `xtask` copies `crates/abi/src/lib.rs` (minus `#![no_std]`) into `std/src/sys/pal/rustos/abi.rs`, so the kernel, `libsys` and `std` cannot drift.
- `std` programs live in a separate cargo workspace, `userstd/`, built for the custom target; `cargo xtask` packs them into the initramfs next to the `no_std` ones (same name: `std` wins).

## What the port implements
`alloc` (size-class allocator over `map`), `args`, `env`, `fs` (open/read/write/seek/stat/readdir/mkdir/unlink/rename/canonicalize), `io::error`, `is_terminal`, `paths` (cwd), `pipe`, `process` (`Command` via `spawn`/`wait`/`kill`), `random` (`/dev/random`), `stdio`, `thread` (kernel threads, join, detach, sleep, yield), thread-locals (native `#[thread_local]` + destructor list), `time` (uptime-based), and the futex-based `Mutex`/`Condvar`/`RwLock`/`Once`/`Parker`. Everything else (net, symlinks, file locks, `set_len`, `try_wait`, `Command::current_dir`) falls back to `Unsupported`.

## Consequences
- Updating the toolchain may break an anchor; the error names the file and text. Fixing it means editing `xtask/src/stdport.rs`.
- First `std` build compiles `core`/`alloc`/`std` (about a minute); later builds are cached under `target/userstd`.
- `RUSTC_BOOTSTRAP` means `std` programs can use nightly features (`userstd/utils` uses the `rustos_ext` feature for `std::os::rustos`).
- Panics abort (exit status 134). There is no unwinding and no backtrace support.
