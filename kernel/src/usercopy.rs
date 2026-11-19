//! Checked access to user memory. The kernel never dereferences user pointers
//! directly: each page is translated through the current process's page tables
//! (checking PRESENT/USER/WRITABLE) and accessed through the HHDM.

use crate::mem::phys_to_virt;
use abi::Errno;

fn walk_user(addr: u64, len: usize, write: bool, mut f: impl FnMut(*mut u8, usize, usize)) -> Result<(), Errno> {
    let proc = crate::proc::current().ok_or(Errno::Fault)?;
    let end = addr.checked_add(len as u64).ok_or(Errno::Fault)?;
    if end > crate::vmm::USER_END {
        return Err(Errno::Fault);
    }
    let mut done = 0usize;
    while done < len {
        let va = addr + done as u64;
        let phys = proc.resolve(va, write)?;
        let n = (4096 - (va & 0xFFF) as usize).min(len - done);
        f(phys_to_virt(phys) as *mut u8, done, n);
        done += n;
    }
    Ok(())
}

pub fn copy_from_user(addr: u64, dst: &mut [u8]) -> Result<(), Errno> {
    let base = dst.as_mut_ptr();
    // SAFETY: `walk_user` yields valid HHDM pointers for `n` bytes; `done..done+n` is within `dst`.
    walk_user(addr, dst.len(), false, |p, done, n| unsafe {
        core::ptr::copy_nonoverlapping(p, base.add(done), n)
    })
}

pub fn copy_to_user(addr: u64, src: &[u8]) -> Result<(), Errno> {
    // SAFETY: as in `copy_from_user`, in the other direction.
    walk_user(addr, src.len(), true, |p, done, n| unsafe {
        core::ptr::copy_nonoverlapping(src.as_ptr().add(done), p, n)
    })
}

/// Copy a user string (not NUL-terminated) of known length into a kernel `String`.
pub fn string_from_user(addr: u64, len: u64) -> Result<alloc::string::String, Errno> {
    if len as usize > abi::MAX_PATH {
        return Err(Errno::NameTooLong);
    }
    let mut v = alloc::vec![0u8; len as usize];
    copy_from_user(addr, &mut v)?;
    alloc::string::String::from_utf8(v).map_err(|_| Errno::Inval)
}

/// Read a plain-data struct from user memory.
pub fn read_struct<T: Copy>(addr: u64) -> Result<T, Errno> {
    let mut v = core::mem::MaybeUninit::<T>::uninit();
    // SAFETY: we fill all bytes before assuming init; T is plain data (Copy, repr(C) by contract).
    unsafe {
        let bytes = core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, core::mem::size_of::<T>());
        copy_from_user(addr, bytes)?;
        Ok(v.assume_init())
    }
}

pub fn write_struct<T: Copy>(addr: u64, v: &T) -> Result<(), Errno> {
    // SAFETY: viewing a Copy value as bytes.
    let bytes = unsafe { core::slice::from_raw_parts(v as *const T as *const u8, core::mem::size_of::<T>()) };
    copy_to_user(addr, bytes)
}
