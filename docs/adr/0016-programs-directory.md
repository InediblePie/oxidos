# ADR 0016: One package per program, under `programs/`

Status: DECIDED (2026-11-29)

## Context

The OS's programs were spread over `user/` (`init`, `sh`, mixed with test programs and the C
library) and `userstd/utils` (one crate holding about 60 commands, mixed with `userstd`'s test
programs). Adding a command meant putting a file into that crate, whose dependencies all commands
shared, and xtask knew special things about it (the list of commands, which links to make, which
file is set-user-id).

## Decision

- **`programs/` holds what the OS ships**: `std/{bin,lib}/<name>` (its own workspace, because
  `std` needs `-Zbuild-std`, the custom target and `panic=unwind`) and `nostd/{bin,lib}/<name>`
  (`init`, `sh`, `libsys`; members of the root workspace, whose `panic=abort` profile they need).
  Workspace members are globs, so a new directory is a new package.
- **One package per program.** The multi-call binary `box` (ADR 0014) is gone; each command is a
  binary of its own and declares only its own dependencies. The shared helpers are a library
  package, `utils`.
- **The build asks cargo** (`cargo metadata`) what exists: binaries go to `/bin`, `cdylib`s to
  `/lib`, Rust libraries nowhere by themselves. xtask installs exactly the declared files, so a
  removed package leaves nothing behind in the image, whatever is still in `target/`.
- **Per-package install wishes are in the package**: `[package.metadata.rustos]` with `mode` and
  `links`. xtask has no list of program names.
- **Name clashes are errors**, including with test programs in images that leave those out.
  (Before, a later copy silently replaced an earlier one.)
- Test programs stay where they were (`user/`, `userstd/`): they follow different rules
  (`TEST_ONLY`). The system runtime, `ld` and `rlibc`, moved afterwards to `programs/runtime/`:
  they ship, but need their own link recipes, so the generic package scan skips that directory.
  Pure logic shared with the kernel or the host stays in `crates/`.

## Alternatives

- Keeping `box` as one package inside `programs/`: small, but the commands stay tied together.
- A separate workspace per program: the most isolated, but every program would get its own lock
  file and target directory, and std would be compiled once for each.
- `std` as a shared library, to avoid a copy per program: a large change to the std port.

## Consequences

- Size: `box` was 890 KB for 64 names. The same commands as 62 separate programs are 6.3 MB,
  and the production initramfs grew from 3.8 MB to 8.5 MB (also on the ESP, in `/boot` and in
  RAM when the system runs from it). To keep it there, `programs/std` builds with LTO,
  `opt-level = "s"`, one codegen unit and without symbols (about 70-150 KB per command).
- A clean build links about 60 programs with LTO instead of a handful.
- `box CMD` no longer exists.
- The rustc and cargo for rust_os must be rebuilt (`xtask/src/stdport.rs` changed, which is part
  of the std stamp).
