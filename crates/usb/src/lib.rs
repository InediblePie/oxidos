//! Pure-logic parts of the USB stack (host-testable with `cargo test -p usb`): descriptor
//! parsing, HID boot-keyboard decoding and the SCSI / bulk-only-transport encodings used by
//! USB mass storage. The controller driver (xHCI) lives in the kernel.
#![no_std]
extern crate alloc;

pub mod descriptors;
pub mod hid;
pub mod msc;
