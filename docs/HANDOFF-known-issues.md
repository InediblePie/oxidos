# Handoff: fix the issues found while adding `programs/`

Found on 2026-11-29 during the work for ADR 0016. None is fixed. Everything below the line is
the prompt; delete this file when all items are done.

---

Fix the four issues below in this repository. Read `CLAUDE.md` first. Treat each as its own
commit, on a new branch off the branch that contains this file (or off `main` if it has been
merged). Do not push unless I ask. For each one: reproduce it, fix it, add a test that fails
without the fix, and say plainly if you could not reproduce or verify it.

Background: the OS's programs moved to `programs/` (one cargo package each, `programs/README.md`,
ADR 0016). That change touched no code under `kernel/`, `std-port/` or `crates/abi`.

## 1. Kernel panic: "dropping the active address space" (do this first)

    panicked at kernel/src/vmm.rs:490:9:
    assertion `left != right` failed: dropping the active address space

Seen once in 6 runs of `cargo xtask ws-test` (KVM, 4 CPUs, 3 GiB), while cargo on rust_os was
compiling the packages of `programs/std` in parallel, about a minute after boot. The other 5 runs
passed. The panic printed no backtrace or task list. It has not been tried on the code from before
the move (the kernel is the same, so it is probably older).

**Lead from reading the code, not confirmed** (`kernel/src/proc.rs`):

1. Thread A is in `exit_current_thread`. It removes itself from `p.threads`, then calls
   `unmap_region` for its stack.
2. Thread B, now the only listed thread, runs `exit_current_process`. Its `others` snapshot does
   not include A, so it does not join A. It tears the address space down, publishes the exit
   status, and the parent reaps the process.
3. A reaches `end_current_thread`. `*me.process.lock() = None` drops what is now the last
   `Arc<Process>` while A's CPU still has that page-table root loaded, so
   `AddressSpace::drop` asserts.

If that is right, B can also run `clear_user` while A is still unmapping in the same address
space, and the `Arc<Process>` is dropped under a spin lock (see ADR 0013). Check these too.
A fix has to keep a departing thread joinable until it can no longer touch the address space, or
make it leave the address space before it can hold the last reference. Look for the same pattern
in `exec_replace` and in the "another thread is already tearing the process down" branch.

**Reproducing.** A targeted test should be much faster than `ws-test`: a program that spawns many
detached threads which exit just as the main thread exits the process, run in a loop with several
CPUs (`userstd/stdtest`, or the C tests in `user/ctest`; both run under `cargo xtask test`).

## 2. `yes | head -n 2` runs the machine out of memory

The kernel's OOM killer ends `head` after about 145 MiB. It happened the same way before the move.
Cause: `programs/std/bin/head/src/main.rs` calls `utils::read_inputs`
(`programs/std/lib/utils/src/lib.rs`), which reads to end of input before printing anything.

Make `head` read incrementally and stop once it has its `-n` lines or `-c` bytes, so the writer
gets a closed pipe. Keep the output and error messages the same (the shell selftest compares
output). Check the other users of `read_inputs`: `grep`, `cut`, `uniq` and `wc` can work on a
stream too; `sort` needs all of its input; `tail` needs only a bounded amount of it. Tell me which
you changed. Add a case to the self-tests (`rootfs/etc/selftest.sh` and its expected output in
`kernel/src/selftest.rs`) that would run out of memory without the fix.

## 3. `ws-test` fails when `dist/` exists

`rfstool mkfs of .../ws-disk.img (1200 MiB) failed`. `copy_tree_filtered` in `xtask/src/main.rs`
skips only `target` and `.git`, so the whole repository, including `dist/` (2.3 GB of images), is
copied to the test disk. `selfimage-test` passes the repository root the same way
(`xtask/src/toolchain.rs`). Skip the top-level build output that `.gitignore` lists (`dist/`,
`dist-*/`) without skipping like-named directories deeper down, for example in `vendor/`.

## 4. Flaky host test in `rld`

`cargo test -p rld`: `linker_script_places_sections_at_fixed_addresses_and_runs` sometimes panics
at `crates/rld/tests/link.rs:303` with `ExecutableFileBusy` ("Text file busy"). It passed 10 of 10
runs with `--test-threads=1`. The likely cause is another test thread forking while this one still
has the new executable open for writing, so retry the spawn on that error. Other tests in the file
write and then run executables the same way; give them one shared helper. Confirm by running the
test file in parallel many times.

## Verification still owed from the `programs/` change

Not run then: the Docker build (`tools/docker/build.sh`), `cargo xtask rustc-test`, `cargo-test`
and `selfimage-test`. `xtask/src/stdport.rs` changed, so rustc and cargo for rust_os must be
rebuilt (`tools/rustc/build.sh`, `build-cargo.sh`; the Docker build does both).

Run after the fixes: `cargo xtask test`, `usb-test`, `installer-test`
(`RUSTOS_TOOLCHAIN=0` if the compilers are not built), `hwtest-installer-test`, `ws-test`, and the
host tests listed in `docs/BUILD.md`.

## Notes for running things on this machine

- QEMU tests work without rebuilding firmware if `target/` is seeded from `dist/`:
  `dist/toolchain/libunwind.a` -> `target/unwind/lib/` (and write `23.1.5` to
  `target/unwind/llvm-version`), `dist/boot/BOOTX64.EFI` -> `target/limine-uefi/`,
  `dist/firmware/OVMF_{CODE,VARS}.fd` -> `target/ovmf/`. Valid only while those pins are unchanged.
- `ws-test` can use the prebuilt compilers in `dist/toolchain/`: copy `rustc` and `cargo` to a
  temporary directory, copy `target/rustos-std/stamp` next to each as `<name>.std-stamp`, and set
  `RUSTC_MAIN` and `CARGO_MAIN`. This bypasses the staleness check, so say that you did it.
- A passing `ws-test` takes about 70 s with KVM, but after a panic xtask waits out its 50 minute
  timeout. Watch `target/qemu/console.log` for `KERNEL PANIC` and stop the run.
- Killing `cargo xtask` can leave QEMU running. Find it and kill it by PID (never `pkill -f`).
