//! What the kernel and userland share for graphics and input (ADR 0024): rectangles, the
//! messages of `/dev/gpu`, the events of `/dev/input` and the PS/2 and USB mouse reports.
//!
//! `/dev/gpu` takes one request per `write`; `read` then returns the reply to it (empty for a
//! request that has none). Everything is little-endian 32-bit words. A surface is mapped by
//! opening `/dev/gpubuf`, writing its 8-byte key and `mmap`ing the handle.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod hid;
pub mod input;
pub mod pixels;
pub mod proto;
mod rect;
pub mod touchpad;

pub use pixels::Frame;
pub use rect::Rect;
