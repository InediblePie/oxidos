//! Pure-logic memory-management building blocks, host-testable with `cargo test -p mm`.
#![no_std]

mod bitmap;
pub use bitmap::{FrameBitmap, FreeError};

pub mod oom;

mod vma;
pub use vma::{Backing, Vma, VmaError, VmaMap};

pub const PAGE_SIZE: u64 = 4096;

pub const fn align_down(x: u64, align: u64) -> u64 {
    x & !(align - 1)
}

pub const fn align_up(x: u64, align: u64) -> u64 {
    (x + align - 1) & !(align - 1)
}
