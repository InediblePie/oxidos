//! Platform layer for rustos: raw syscalls, process entry, TLS setup.
//! `abi.rs`, `dns.rs` and `dynlink.rs` are generated from the crates of the same name by
//! `cargo xtask std-setup`.
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(dead_code)]

pub mod abi;
pub mod dns;
pub mod dynlink;
pub mod call;
pub mod handle;
pub mod cshim;
pub mod signal;
pub(crate) mod start;
pub(crate) mod tls;

use crate::io as std_io;

// SAFETY: must be called only once during runtime initialization.
pub unsafe fn init(argc: isize, argv: *const *const u8, _sigpipe: u8) {
    // SAFETY: argv/argc come from `_start` and stay valid for the whole run.
    unsafe { crate::sys::args::init(argc, argv) };
    signal::init();
}

// SAFETY: must be called only once during runtime cleanup.
pub unsafe fn cleanup() {}

pub fn unsupported<T>() -> std_io::Result<T> {
    Err(unsupported_err())
}

pub fn unsupported_err() -> std_io::Error {
    std_io::Error::UNSUPPORTED_PLATFORM
}

pub fn abort_internal() -> ! {
    // No signals: terminate with the conventional SIGABRT status.
    call::exit(134)
}

/// Terminate the whole process.
pub fn rustos_exit(code: i32) -> ! {
    call::exit(code)
}
