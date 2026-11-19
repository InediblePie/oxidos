# std-port/lib

Nothing is committed here any more (ADR 0015: no binaries in the repository).

`libunwind.a`, LLVM's libunwind for rust_os, is the unwinder of every Rust program
(`panic=unwind`) and of every C++ program (libc++abi is built against it and does not carry its
own copy). It is built from the pinned LLVM source (rustc's own, `src/llvm-project` of the rustc
source tarball) by

    cargo xtask unwind      # = tools/llvm/src.sh, then tools/cxxrt/build.sh SRC BUILD target/unwind libunwind

into `target/unwind/lib/libunwind.a` (`RUSTOS_UNWIND_DIR` points elsewhere; the Docker build
does). The script strips debug info and `.deplibs`, and writes `target/unwind/llvm-version` from
the source's `LLVMVersion.cmake`. It is built thread-safe: it takes `pthread_rwlock_*` from rlibc,
or from `std-port/sys/pal/rustos/cshim.rs` in pure Rust programs.

The LLVM version must be the one rustc uses (`rustc -vV`); `cargo xtask` compares
`llvm-version` against the pinned toolchain and refuses to build std if they differ.
