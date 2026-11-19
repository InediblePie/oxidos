//! Thread-local storage (x86_64 variant II): `fs:0` holds a pointer to itself; the TLS block
//! (`.tdata` copy + zeroed `.tbss`) lies immediately below the thread pointer, exactly
//! `align_up(memsz, align)` bytes before it (that is what the linker's offsets assume).
use super::abi::{self, sys};
use super::call;

fn block_size(info: &abi::StartInfo) -> usize {
    (info.tls_memsz as usize).next_multiple_of((info.tls_align as usize).max(1))
}

fn tp_align(info: &abi::StartInfo) -> usize {
    (info.tls_align as usize).max(8)
}

/// Bytes needed for the TLS block and thread control block.
pub fn size(info: &abi::StartInfo) -> usize {
    block_size(info) + tp_align(info) + 16
}

/// Initialise TLS in `base..base+size(info)` (zeroed, page-aligned). Returns the thread pointer
/// (the value for FS base).
///
/// # Safety
/// The range must be writable, zeroed memory aligned to 4096.
pub unsafe fn install_template(base: *mut u8, info: &abi::StartInfo) -> u64 {
    let blk = block_size(info);
    let tp = (base as usize + blk).next_multiple_of(tp_align(info));
    // SAFETY: per the contract, `tp - blk ..= tp + 8` lies within the range.
    unsafe {
        if info.tls_filesz > 0 {
            crate::ptr::copy_nonoverlapping(info.tls_addr as *const u8, (tp - blk) as *mut u8, info.tls_filesz as usize);
        }
        (tp as *mut u64).write(tp as u64);
    }
    tp as u64
}

pub fn set_fs_base(tp: u64) {
    let _ = call::raw(sys::SET_FS_BASE, [tp, 0, 0, 0, 0, 0]);
}

/// Set up TLS for the initial thread.
///
/// # Safety
/// Must be called once, first thing in `_start`.
pub unsafe fn init_main(info: &abi::StartInfo) {
    let len = size(info).next_multiple_of(4096);
    let Ok(base) = call::map(len) else { call::exit(127) };
    // SAFETY: fresh zeroed, page-aligned mapping of sufficient size.
    let tp = unsafe { install_template(base, info) };
    set_fs_base(tp);
    // Remember the template for threads started later.
    // SAFETY: single-threaded at this point.
    unsafe { TEMPLATE = *info };
}

// SAFETY: `StartInfo` is plain integers; all-zero is a valid value.
static mut TEMPLATE: abi::StartInfo = unsafe { crate::mem::zeroed() };

/// The program's `StartInfo` (TLS template, program headers). `init_main` records it; where it
/// did not run (std inside a `cdylib`), the kernel's copy is used.
pub fn template() -> abi::StartInfo {
    // SAFETY: written once before any other thread exists; read-only afterwards.
    let t = unsafe { *(&raw const TEMPLATE) };
    if t.abi_version != 0 { t } else { call::start_info() }
}
