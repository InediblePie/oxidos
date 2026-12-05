# ADR 0007: Dynamic linking and a Rust-native libc (M17)

Status: accepted and implemented (stages 1-5).

## Context
M18 wants `rustc`/`cargo`/LLVM on the OS. Stock toolchain builds expect `ET_DYN` executables, `librustc_driver.so`, and a C library for LLVM and any C dependency. Rust `std` on rust_os talks to the kernel directly (`std-port`), so it does not need a libc; C code does.

## Decisions
1. **Build dynamic support, staged; do not defer M17.** Static-only `rustc` stays possible as a fallback, but PIE/ASLR and shared objects are wanted anyway.
2. **The libc is written in Rust, with a C ABI on top** (`programs/runtime/rlibc`). Rust code implements the semantics (stdio buffers, string/memory routines, malloc on `map`, `qsort`, locale-free formatting, `errno`, pthread-ish wrappers over `thread_create`/`futex_*`) on top of `abi` syscalls; thin `#[unsafe(no_mangle)] extern "C"` functions export the C names; headers live in `libc/include`. It is built as a `staticlib` first and a shared `libc.so` once `rustos-ld` exists. Rust `std` does *not* link it, so the two never depend on each other. The syscall ABI stays our own (not POSIX); the libc maps POSIX calls onto it, and missing pieces (`fork`, signal handlers) return `ENOSYS` until the kernel grows them. Alternatives rejected: porting musl (C in the base system, against the goal), writing the libc in C.
3. **Stages (all done).**
   - Stage 1: `elf` parses `ET_DYN`, `PT_INTERP`, `PT_DYNAMIC`, `PT_PHDR`; the kernel loads `ET_DYN` at a random base (4 GiB .. `MMAP_BASE`, `proc::pick_base`); `StartInfo` (ABI v5) reports `load_base/phdr/phent/phnum/entry/dynamic/interp_base`; `crates/dynlink` parses `.dynamic`, applies relocations and looks up symbols; `libsys::_start` self-relocates (static-PIE).
   - Stage 2: std programs are static-PIE too (target spec `relocation-model: pic`, no linker script, `dynlink.rs` generated into std next to `abi.rs`, `_start` calls `relocate_self`).
   - Stage 3: `PT_INTERP`: the kernel reads the interpreter through the VFS, maps it at its own random base and starts it with `StartInfo.entry` = the program's entry and `interp_base` set. `programs/runtime/ld` is the interpreter (below).
   - Stage 4: `dlopen/dlsym/dlclose/dlerror` and `__tls_get_addr` are exported by the interpreter; `std::os::rustos::dl`; the std target allows `cdylib`.
   - Stage 5: `programs/runtime/rlibc` (static `libc.a`, `libc.so`, `crt1.o`), tested with a C program built by clang.

## The interpreter (`ld-rustos.so`)
- A shared object with entry `_start` (like musl's libc.so), built from a `staticlib` crate with `rust-lld -shared` because rustc cannot make a `cdylib` for the bare-metal target. Compiled `relocation-model=pie -Z plt=yes` so that nothing before its self-relocation goes through the (not yet relocated) GOT. No allocator, no libc; state is static tables behind a spin lock (32 objects).
- Global symbol scope = program, interpreter, then libraries in load order; `dlopen`ed objects join it (always `RTLD_GLOBAL`). Libraries are searched in `/lib` only (a name containing `/` is used as is), matched by the requested name. Binding is eager. Weak undefined symbols resolve to 0, anything else undefined is fatal at start-up (`dlopen` returns NULL and sets `dlerror`).
- Libraries are read into a buffer, copied into one anonymous mapping (so there is no file-backed mapping), relocated while writable, then each `PT_LOAD` gets its final protection with `mprotect`. Start-up libraries are pinned; `dlclose` runs finalisers and unmaps the rest once the reference count drops to zero.
- TLS: the interpreter builds the first TCB (`tp` self pointer, static block of the program just below it as `std` lays it out) so TLS works in library initialisers and in C programs; `std` replaces it with its own (anything written to library TLS before `main` is lost then). Module 1 is the program (static block), libraries get module ids 2.. and per-thread blocks are mapped on first use; the per-thread vector is a page at `tp+8` and is leaked when a thread exits. `TPOFF64` (static TLS in a library) is rejected.
- Also not supported: `IRELATIVE`, `COPY`, symbol versions, `DT_RUNPATH`, `DT_SONAME`-based matching.

## The C library (`programs/runtime/rlibc`)
- Rust modules `string ctype stdlib alloc stdio unistd setjmp start mem sys`; `memcpy`/`memmove`/`memset`/`memcmp`/`strlen` are assembly (LLVM turns Rust loops back into calls to themselves, and `compiler_builtins`' copies are hidden). Errno values are the kernel's (POSIX numbers); `errno` is a general-dynamic `#[thread_local]`, which lld relaxes in static links. `malloc` is size classes over `map` with 16-byte headers. `printf` has no floating point because the user target is soft-float.
- `crt1.S` -> `__libc_start`: relocates (static case), builds the TCB (static case), runs the program's constructors, calls `main`, `exit`.
- libc.a is compiled PIC with `-Z plt=yes`; libc.so is linked from the crate's own objects (not `--whole-archive`, which would merge hidden `compiler_builtins` symbols over ours).
- Build needs `clang` (C parts) and `ar` on the host; everything else is the Rust toolchain's `rust-lld`.

4. **Relocations are done in userland**, never by the kernel; the kernel only maps and describes.

## Consequences
ABI v5 only appends `StartInfo` fields. All no_std programs now go through the relocation hook (a no-op when `dynamic == 0`). PIE programs need their own cargo target dir because the codegen flags differ.
