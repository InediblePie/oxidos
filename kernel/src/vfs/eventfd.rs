//! `eventfd`: a 64-bit counter behind a handle. Writing adds to it, reading takes it (or one
//! from it), and `poll` sees whether there is anything to take. One handle can be passed to
//! another process, which makes it a semaphore between the two (ADR 0027).

use super::*;
use crate::sync::{IrqLock, WaitQueue};
use core::sync::atomic::{AtomicBool, Ordering};

pub struct EventFd {
    count: IrqLock<u64>,
    /// Each read takes one instead of everything.
    semaphore: bool,
    nonblock: AtomicBool,
    readable: WaitQueue,
    writable: WaitQueue,
}

/// The highest value the counter holds.
const MAX: u64 = u64::MAX - 1;

pub fn create(initial: u64, semaphore: bool, nonblock: bool) -> Arc<dyn FileOps> {
    Arc::new(EventFd {
        count: IrqLock::new(initial),
        semaphore,
        nonblock: AtomicBool::new(nonblock),
        readable: WaitQueue::new(),
        writable: WaitQueue::new(),
    })
}

impl FileOps for EventFd {
    fn read(&self, out: &mut [u8]) -> Result<usize> {
        let Some(out) = out.first_chunk_mut::<8>() else { return Err(Errno::Inval) };
        loop {
            {
                let mut c = self.count.lock();
                if *c != 0 {
                    let taken = if self.semaphore { 1 } else { *c };
                    *c -= taken;
                    drop(c);
                    *out = taken.to_le_bytes();
                    self.writable.wake_all();
                    POLL_WQ.wake_all();
                    return Ok(8);
                }
            }
            if self.nonblock.load(Ordering::Relaxed) {
                return Err(Errno::Again);
            }
            if !self.readable.wait_until(|| *self.count.lock() != 0) {
                return Err(Errno::Intr);
            }
        }
    }
    fn write(&self, data: &[u8]) -> Result<usize> {
        let Ok(add) = <[u8; 8]>::try_from(data) else { return Err(Errno::Inval) };
        let add = u64::from_le_bytes(add);
        if add > MAX {
            return Err(Errno::Inval);
        }
        loop {
            {
                let mut c = self.count.lock();
                if let Some(sum) = c.checked_add(add).filter(|&s| s <= MAX) {
                    *c = sum;
                    drop(c);
                    self.readable.wake_all();
                    POLL_WQ.wake_all();
                    return Ok(8);
                }
            }
            if self.nonblock.load(Ordering::Relaxed) {
                return Err(Errno::Again);
            }
            if !self.writable.wait_until(|| *self.count.lock() <= MAX - add) {
                return Err(Errno::Intr);
            }
        }
    }
    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Char as u32, mode: 0o600, nlink: 1, ..Default::default() })
    }
    fn poll(&self, _events: u16) -> u16 {
        let c = *self.count.lock();
        let mut r = 0;
        if c != 0 {
            r |= abi::poll::IN;
        }
        if c < MAX {
            r |= abi::poll::OUT;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        if self.nonblock.load(Ordering::Relaxed) { open::NONBLOCK } else { 0 }
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.nonblock.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
}
