use crate::sync::atomic::Atomic;
use crate::sys::pal::{abi::FUTEX_NO_TIMEOUT, call};
use crate::time::Duration;

/// An atomic for use as a futex that is at least 32-bits but may be larger
pub type Futex = Atomic<Primitive>;
/// Must be the underlying type of Futex
pub type Primitive = u32;

/// An atomic for use as a futex that is at least 8-bits but may be larger.
pub type SmallFutex = Atomic<SmallPrimitive>;
/// Must be the underlying type of SmallFutex
pub type SmallPrimitive = u32;

/// Wait while `*futex == expected`. Returns `false` if the timeout elapsed.
pub fn futex_wait(futex: &Atomic<u32>, expected: u32, timeout: Option<Duration>) -> bool {
    let ms = match timeout {
        None => FUTEX_NO_TIMEOUT,
        // Round up so we never wake early; clamp below the "no timeout" sentinel.
        Some(d) => (d.as_nanos().div_ceil(1_000_000)).min((FUTEX_NO_TIMEOUT - 1) as u128) as u64,
    };
    call::futex_wait(futex.as_ptr(), expected, ms).is_ok()
}

/// Wake one waiter; returns whether one was woken.
#[inline]
pub fn futex_wake(futex: &Atomic<u32>) -> bool {
    call::futex_wake(futex.as_ptr(), 1) > 0
}

#[inline]
pub fn futex_wake_all(futex: &Atomic<u32>) {
    call::futex_wake(futex.as_ptr(), i32::MAX as u64);
}
