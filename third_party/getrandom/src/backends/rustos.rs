//! rust_os backend (ADR 0022): `/dev/urandom` is the kernel's CSPRNG and never blocks once the
//! generator is seeded (the kernel seeds it before the first user program runs).
use crate::Error;
use core::mem::MaybeUninit;
extern crate std;
use std::io::Read;

pub use crate::util::{inner_u32, inner_u64};

pub fn fill_inner(dest: &mut [MaybeUninit<u8>]) -> Result<(), Error> {
    // Zero first: `read_exact` needs an initialised buffer.
    for b in dest.iter_mut() {
        b.write(0);
    }
    // SAFETY: every byte was initialised just above.
    let buf = unsafe { &mut *(dest as *mut [MaybeUninit<u8>] as *mut [u8]) };
    let mut f = std::fs::File::open("/dev/urandom").map_err(|_| Error::UNEXPECTED)?;
    f.read_exact(buf).map_err(|_| Error::UNEXPECTED)
}
