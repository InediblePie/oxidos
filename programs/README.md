# Programs and libraries of the OS

Every program that ships with rust_os, and every library that exists for programs, lives here as
its **own cargo package**. The OS build finds the packages by itself, builds each one and puts
what it produces into the image. Adding one takes a directory with a `Cargo.toml` and a source
file; there is no list to edit in xtask or in a workspace manifest.

Design and rationale: [ADR 0016](../docs/adr/0016-programs-directory.md).

```text
programs/
  std/                 programs and libraries written against Rust std   <- the normal case
    Cargo.toml         their workspace: shared version, dependencies and build profile
    Cargo.lock
    bin/<name>/        one program
    lib/<name>/        one library
  nostd/               without std, on the raw runtime `libsys` (init, sh)
    bin/<name>/
    lib/<name>/
```

## What ends up in the image

| The package builds | In the image |
|---|---|
| a binary (`src/main.rs`) | `/bin/<binary name>` |
| a shared library (`crate-type = ["cdylib"]`, std only) | `/lib/lib<name>.so` (`-` becomes `_`) |
| an ordinary Rust library (`src/lib.rs`) | nothing of its own: it is compiled into whatever depends on it |

This holds for every image: the initramfs, `cargo xtask run`, the test disks, the USB image and
the installer (and so for systems `install` sets up). Other crate types (`staticlib`, `dylib`)
are rejected with an error.

The build also stops, naming both files, if two packages produce the same name (for example a new
`/bin/ls`, or a link called `sh`). The test programs under `user/` and `userstd/` count too, even
in images that leave them out: `plug`, `pie`, `stdtest` and the like are taken.

## Add a std program

`programs/std/bin/greet/Cargo.toml`:

```toml
[package]
name = "greet"
version.workspace = true
edition.workspace = true

[dependencies]
utils.workspace = true
```

`programs/std/bin/greet/src/main.rs`:

```rust
//! `greet [NAME]`: say hello.
fn main() {
    let name = std::env::args().nth(1).unwrap_or_else(|| "world".into());
    utils::outln(&format!("hello, {name}"));
}
```

Then build and try it:

```bash
cargo xtask std-build        # builds the std packages and lists what each installs
cargo xtask run --headless   # boots the OS; type `greet`
```

`cargo xtask run` replaces `/bin`, `/lib` and `/boot` on the development disk, so a program you
rename or delete disappears from it too.

The directory name, the package name and the command name should be the same. If the package name
is already taken by a dependency (the linker's command `rld` uses the library `rld`), give the
package another name and name the binary explicitly:

```toml
[package]
name = "rld-cli"

[[bin]]
name = "rld"
path = "src/main.rs"
```

## Add a library

A library that several programs share goes in `programs/std/lib/<name>/`, with `src/lib.rs` and
the same `[package]` table as above. Make it available by name in `programs/std/Cargo.toml`:

```toml
[workspace.dependencies]
mylib = { path = "lib/mylib" }
```

and depend on it with `mylib.workspace = true`. (This one line is the only edit outside the new
directory, and only for libraries other packages use.)

`ruit` is the terminal UI library (ADR 0017; `rano` is built on it). `utils` is the other one: error messages, output that survives a closed pipe, option parsing,
the account files and raw-terminal handling.

**Where a library belongs.** Code that only programs use goes here. Pure logic that the kernel or
the host tools also use, or that you want to unit-test on the host with `cargo test -p`, goes in
[`crates/`](../crates) (and gets a `[workspace.dependencies]` line here if programs use it).

### Shared libraries

A `cdylib` is installed in `/lib` and loaded at run time.

`programs/std/lib/answer/Cargo.toml` adds to the `[package]` table:

```toml
[lib]
crate-type = ["cdylib"]
```

`programs/std/lib/answer/src/lib.rs`:

```rust
#[unsafe(no_mangle)]
pub extern "C" fn answer_value() -> u32 {
    42
}
```

A program that loads it must itself be dynamically linked. It needs `build = "build.rs"` in its
`[package]` table and this `build.rs`:

```rust
// Link dynamically: the interpreter provides dlopen. xtask sets RUSTOS_LIBDIR on the host.
fn main() {
    println!("cargo:rerun-if-env-changed=RUSTOS_LIBDIR");
    let dir = std::env::var("RUSTOS_LIBDIR").unwrap_or_else(|_| "/lib".into());
    println!("cargo:rustc-link-arg-bins=-L{dir}");
    println!("cargo:rustc-link-arg-bins=-l:ld-rustos.so");
    println!("cargo:rustc-link-arg-bins=--dynamic-linker=/lib/ld-rustos.so");
}
```

and in `main.rs`:

```rust
use std::os::rustos::dl::Library;

fn main() {
    let lib = Library::open("libanswer.so").expect("open libanswer.so");
    // SAFETY: the symbol has this signature in the library.
    let answer_value: extern "C" fn() -> u32 = unsafe { std::mem::transmute(lib.symbol("answer_value").expect("answer_value")) };
    println!("{}", answer_value());
}
```

## File mode and extra names

A package that installs one file can ask for more in its `Cargo.toml`:

```toml
[package.metadata.rustos]
mode = "4755"                  # octal file mode; 4755 = set-user-id root
links = ["sudo", "passwd"]     # symlinks to this program, in the same directory
```

`su` uses both; `less` and `edit` use `links` for `more` and `nano`. A misspelled key is an
error. A program with several names can tell which one it was started as from
`std::env::args().next()`.

## Dependencies

Programs name dependencies as `x.workspace = true`; the paths are written once, in the
workspace's `Cargo.toml` (`programs/std/Cargo.toml`, or the repository's root `Cargo.toml` for
`nostd`).

A crate from crates.io has to be vendored, because the build runs offline (ADR 0015): add it to
`[workspace.dependencies]`, update `programs/std/Cargo.lock` and `vendor/` with the commands in
[`.cargo/config.toml`](../.cargo/config.toml), run `cargo xtask notice`, and commit all of it.
The crate also has to compile for `x86_64-unknown-rustos`.

Commit the changed `Cargo.lock` when you add or remove a package (building updates it).

## The build profile

All std packages share the profile in `programs/std/Cargo.toml`. Each program carries its own
copy of std, so it is set for size (`opt-level = "s"`, LTO, no symbols): a small command is about
70-150 KB. Panics unwind, and an uncaught one exits with status 101.

## `no_std` programs

Use `std` unless there is a reason not to. A `no_std` program goes in `programs/nostd/bin/<name>/`
(a member of the root workspace, which picks it up automatically):

```toml
[package]
name = "tiny"
version.workspace = true
edition.workspace = true

[dependencies]
libsys.workspace = true
```

```rust
#![no_std]
#![no_main]

use libsys::{Args, println};

fn main(_args: Args) -> i32 {
    println!("tiny");
    0
}

libsys::entry!(main);
```

These are linked statically at a fixed address (`user/link.ld`). Shared libraries cannot be built
this way.

## What is not here

The tree is split by what a package is for, and each part has its own build recipe in xtask:

| Where | What | Built by |
|---|---|---|
| `programs/std`, `programs/nostd` | the OS's programs and libraries (this directory's subject) | the generic package scan; everything ships |
| `programs/runtime/{ld,rlibc}` | system runtime that ships but is not a plain program: `ld` (the dynamic loader, `/lib/ld-rustos.so`) and `rlibc` (the C library: `libc.a`, `libc.so`, `crt1.o`, headers in `include/`). They are `staticlib`/`cdylib` crates linked by hand | `SHARED_LIBS` and `build_rlibc` in `xtask/src/main.rs`; the generic scan ignores this directory |
| `user/` | `no_std` test programs and fixtures: `hello`, `pie`, `dyntest`, `plug`, `plug2` (fixed-address, PIE and dynamic recipes), and the C/C++ tests `ctest`, `cfork`, `cxxtest`, `llvmtest` (+ `link.ld`) | `build_user`, `build_dynamic` |
| `userstd/` | `std` test programs (`stdtest`, `dltest`, `stdplug`, `libcmix`) and `hello`, the on-target toolchain's example. Its own workspace and lock file | `cargo xtask std-build` |
| `crates/` | pure-logic libraries shared by the kernel, host tools and programs | cargo, as dependencies |

Rule of thumb: something users run or link against belongs in `programs/`. Code that exists to
test the system belongs in `user/` or `userstd/`. Libraries that need a hand-written link recipe
go in `programs/runtime/`, not in `programs/{std,nostd}`.

Test programs stay out of production images (`TEST_ONLY` in `xtask/src/main.rs`); everything in
`programs/` ships in all of them. `install` additionally leaves `/bin/install` itself off the
systems it sets up.

## How it works

`xtask/src/programs.rs` asks `cargo metadata` which packages exist under `programs/` and what
each builds, builds them (`std`: `-Zbuild-std` for `x86_64-unknown-rustos` into
`target/programs`; `nostd`: `x86_64-unknown-none` into `target/user`), and copies exactly the
files those packages declare into the staged `/bin` and `/lib`. Leftovers in `target/` from
removed packages are never picked up.

Every directory under `bin/` and `lib/` must be a package: cargo rejects the workspace if one has
no `Cargo.toml`.
