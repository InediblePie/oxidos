//! rustos extensions for virtual memory: mapping, protection, file mappings and limits.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::fs::File;
use crate::io;
use crate::sys::abi::{self, sys};
use crate::sys::{AsInner, call};

/// Protection bits for [`map`], [`map_file`] and [`protect`].
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub const PROT_READ: u32 = abi::prot::READ;
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub const PROT_WRITE: u32 = abi::prot::WRITE;
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub const PROT_EXEC: u32 = abi::prot::EXEC;

/// Reserve `len` bytes of zero-filled memory. Pages are allocated when first touched.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn map(len: usize, prot: u32) -> io::Result<*mut u8> {
    call::raw(sys::MAP, [len as u64, prot as u64, 0, 0, 0, 0]).map(|a| a as *mut u8)
}

/// Like [`map`], but place the area exactly at `hint` (page aligned) if that range is free;
/// otherwise it goes wherever there is room.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn map_at(hint: *mut u8, len: usize, prot: u32) -> io::Result<*mut u8> {
    call::raw(sys::MAP, [len as u64, prot as u64, hint as u64, 0, 0, 0]).map(|a| a as *mut u8)
}

/// Unmap `[addr, addr + len)`; any part of it may be unmapped already.
///
/// # Safety
/// Nothing may use the range afterwards.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub unsafe fn unmap(addr: *mut u8, len: usize) -> io::Result<()> {
    call::raw(sys::UNMAP, [addr as u64, len as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Change the protection of a range that is entirely mapped.
///
/// # Safety
/// The new protection must suit all users of the range.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub unsafe fn protect(addr: *mut u8, len: usize, prot: u32) -> io::Result<()> {
    call::raw(sys::MPROTECT, [addr as u64, len as u64, prot as u64, 0, 0, 0]).map(|_| ())
}

/// Map `len` bytes of `file` starting at `offset` (a multiple of 4096). With `shared`, stores
/// reach the file and other mappers; otherwise the mapping is private (copy-on-write).
///
/// # Safety
/// Another process or handle may change the file under the mapping, and a mapping past the end
/// of the file kills the process when touched.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub unsafe fn map_file(file: &File, offset: u64, len: usize, prot: u32, shared: bool) -> io::Result<*mut u8> {
    let flags = if shared { abi::mmap::SHARED } else { 0 };
    call::raw(sys::MMAP, [file.as_inner().raw_handle() as u64, offset, len as u64, prot as u64, flags as u64, 0])
        .map(|a| a as *mut u8)
}

/// Write the shared file mappings in `[addr, addr + len)` back to their files.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn msync(addr: *mut u8, len: usize) -> io::Result<()> {
    call::raw(sys::MSYNC, [addr as u64, len as u64, 0, 0, 0, 0]).map(|_| ())
}

/// Cap the address space (total mapped bytes) of this process and its future children.
/// Returns the previous limit; `1 << 62` (or more) means none.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_memory_limit(bytes: u64) -> io::Result<u64> {
    call::raw(sys::MEM_LIMIT, [bytes, 0, 0, 0, 0, 0])
}

/// The current address-space limit (`1 << 62` = none).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn memory_limit() -> u64 {
    call::raw(sys::MEM_LIMIT, [u64::MAX, 0, 0, 0, 0, 0]).unwrap_or(1 << 62)
}
