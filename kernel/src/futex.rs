//! Futexes: `futex_wait(addr, expected, timeout)` sleeps while the 32-bit word at `addr` equals
//! `expected`; `futex_wake(addr, n)` wakes up to `n` waiters on `addr` in the same process.
//!
//! A waiter registers itself *before* reading the word, so a wake that follows a change of the
//! word can never be lost.

use crate::sync::{IrqLock, WaitQueue, WaitResult};
use crate::{proc::Process, usercopy};
use abi::Errno;
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

struct Waiter {
    pid: u64,
    addr: u64,
    woken: Arc<AtomicBool>,
}

static WAITERS: IrqLock<Vec<Waiter>> = IrqLock::new(Vec::new());
static WQ: WaitQueue = WaitQueue::new();

fn unregister(woken: &Arc<AtomicBool>) {
    WAITERS.lock().retain(|w| !Arc::ptr_eq(&w.woken, woken));
}

pub fn wait(me: &Process, addr: u64, expected: u32, timeout_ms: u64) -> Result<u64, Errno> {
    if addr % 4 != 0 {
        return Err(Errno::Inval);
    }
    let woken = Arc::new(AtomicBool::new(false));
    WAITERS.lock().push(Waiter { pid: me.pid, addr, woken: woken.clone() });
    let value: u32 = match usercopy::read_struct(addr) {
        Ok(v) => v,
        Err(e) => {
            unregister(&woken);
            return Err(e);
        }
    };
    if value != expected {
        unregister(&woken);
        return Err(Errno::Again);
    }
    let deadline = if timeout_ms == abi::FUTEX_NO_TIMEOUT {
        u64::MAX
    } else {
        crate::time::ticks().saturating_add((timeout_ms.saturating_mul(crate::time::TICK_HZ)).div_ceil(1000).max(1))
    };
    let r = WQ.wait_until_deadline(|| woken.load(Ordering::Acquire), deadline);
    unregister(&woken);
    match r {
        WaitResult::Ready => Ok(0),
        WaitResult::TimedOut => Err(Errno::TimedOut),
        WaitResult::Killed => Err(Errno::Intr),
    }
}

pub fn wake(me: &Process, addr: u64, count: u64) -> u64 {
    let mut n = 0;
    {
        let mut ws = WAITERS.lock();
        ws.retain(|w| {
            if n < count && w.pid == me.pid && w.addr == addr {
                w.woken.store(true, Ordering::Release);
                n += 1;
                false
            } else {
                true
            }
        });
    }
    if n > 0 {
        WQ.wake_all();
    }
    n
}
