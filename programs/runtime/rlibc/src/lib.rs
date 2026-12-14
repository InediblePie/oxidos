//! rlibc: the C library for rust_os, written in Rust and exporting the C ABI (ADR 0007).
//!
//! Rust implements the semantics on top of the kernel's own syscalls (`abi`), thin
//! `#[no_mangle] extern "C"` functions expose the standard names, and `include/` holds the
//! matching headers. Built as a `staticlib`, then linked into `libc.so` (dynamic programs) and
//! shipped as `libc.a` (static-PIE programs). Built for the SSE2 target so floating point
//! works in `printf`/`strtod`/`scanf`/`math.h`.
//!
//! What is provided: stdio, string/memory, `malloc`, POSIX file, process and signal calls
//! (`sigaction`, `signal`, `raise`; handlers run through `__restore_rt`), `fork`, the `exec`
//! family, `posix_spawn`, pthreads over the kernel's threads and futexes (`thread.rs`), `dlopen`
//! & co. (forwarded to the dynamic linker; they fail in static programs), `<math.h>` (`libm`),
//! and `scanf`. Wide characters and multibyte strings assume UTF-8; the only locale is the C
//! locale (`C.UTF-8` for those functions).
//! Sockets (IPv4 TCP and UDP) and `getaddrinfo` are in `net.rs`; socket pairs, descriptor
//! passing, `memfd_create` and `eventfd` are in `ipc.rs` (ADR 0027).
//!
//! What is stubbed or missing: IPv6 (the types only), named Unix-domain sockets and raw
//! sockets, reverse name lookup, `tcgetattr` fails with `ENOTTY` (no
//! termios in the C library yet), pthread cancellation,
//! thread-specific signal masks, priorities and affinity are absent, `stdio` streams have no
//! per-stream lock, and there are no real locales. See `docs/adr/0007-dynamic-linking-and-libc.md`
//! and `thread.rs` for the details.
#![no_std]
#![feature(thread_local)]
#![allow(non_camel_case_types, static_mut_refs, clippy::missing_safety_doc)]

mod alloc;
mod exec;
mod ctype;
mod dl;
mod math;
mod misc;
mod ipc;
mod mem;
mod net;
mod posix;
mod scanf;
mod setjmp;
mod spawn;
mod start;
mod stdio;
mod stdlib;
mod string;
mod sys;
mod thread;
mod time;
mod unistd;
mod wchar;
mod util;

// The panic handler lives in `rlibc-panic` (see there for why it is a separate crate).
extern crate rlibc_panic;
