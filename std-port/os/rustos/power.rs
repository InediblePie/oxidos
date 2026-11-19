//! rustos extensions for powering the machine off or restarting it.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::io;
use crate::sys::abi::{power, sys};
use crate::sys::call;

/// Stop all other processes, flush the filesystems and power the machine off (root only).
/// Only returns on error.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn poweroff() -> io::Result<()> {
    call::raw(sys::POWER, [power::OFF, 0, 0, 0, 0, 0]).map(|_| ())
}

/// Stop all other processes, flush the filesystems and restart the machine (root only).
/// Only returns on error.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn reboot() -> io::Result<()> {
    call::raw(sys::POWER, [power::REBOOT, 0, 0, 0, 0, 0]).map(|_| ())
}
