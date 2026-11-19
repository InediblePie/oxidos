//! rustos extensions for terminals: modes (raw input, echo) and the window size.
//!
//! ```no_run
//! use std::os::rustos::tty;
//! let stdin = std::io::stdin();
//! let saved = tty::modes(&stdin)?;
//! tty::set_modes(&stdin, &saved.raw())?;   // keys arrive one by one, nothing is echoed
//! // ... read keys ...
//! tty::set_modes(&stdin, &saved)?;
//! # Ok::<(), std::io::Error>(())
//! ```
#![stable(feature = "rustos_ext", since = "1.100.0")]

use super::io::AsRawHandle;
use crate::io;
use crate::sys::abi::{self, sys, termios};
use crate::sys::call;

/// The modes of a terminal. They belong to the terminal, not to a handle or a process: a
/// program that changes them should put them back before it exits.
#[stable(feature = "rustos_ext", since = "1.100.0")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes(abi::Termios);

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl Modes {
    /// The usual line-at-a-time modes: editing, echo and Ctrl-C all on.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn cooked() -> Modes {
        Modes(abi::Termios::cooked())
    }
    /// These modes with line editing, echo and signal keys off: every key is delivered as it
    /// is typed.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn raw(&self) -> Modes {
        Modes(self.0.raw())
    }
    /// Are typed characters echoed?
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn echo(&self) -> bool {
        self.0.lflag & termios::ECHO != 0
    }
    /// Turn echo on or off (off: for typing passwords).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_echo(&mut self, on: bool) {
        self.set(termios::ECHO, on)
    }
    /// Is input delivered a line at a time (with editing)?
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn canonical(&self) -> bool {
        self.0.lflag & termios::ICANON != 0
    }
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_canonical(&mut self, on: bool) {
        self.set(termios::ICANON, on)
    }
    /// Does Ctrl-C interrupt the foreground job?
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn signals(&self) -> bool {
        self.0.lflag & termios::ISIG != 0
    }
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn set_signals(&mut self, on: bool) {
        self.set(termios::ISIG, on)
    }
    fn set(&mut self, flag: u32, on: bool) {
        if on {
            self.0.lflag |= flag;
        } else {
            self.0.lflag &= !flag;
        }
    }
}

/// The modes of the terminal behind `h` (an error if it is not a terminal).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn modes(h: &impl AsRawHandle) -> io::Result<Modes> {
    let mut t = abi::Termios::cooked();
    call::raw(sys::TCGETATTR, [h.as_raw_handle() as u64, &mut t as *mut abi::Termios as u64, 0, 0, 0, 0])?;
    Ok(Modes(t))
}

/// Set the modes of the terminal behind `h`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_modes(h: &impl AsRawHandle, m: &Modes) -> io::Result<()> {
    call::raw(sys::TCSETATTR, [h.as_raw_handle() as u64, &m.0 as *const abi::Termios as u64, 0, 0, 0, 0]).map(|_| ())
}

/// `(columns, rows)` of the terminal behind `h`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn window_size(h: &impl AsRawHandle) -> io::Result<(u16, u16)> {
    let mut w = abi::WinSize::default();
    call::raw(sys::TCGETWINSIZE, [h.as_raw_handle() as u64, &mut w as *mut abi::WinSize as u64, 0, 0, 0, 0])?;
    Ok((w.cols, w.rows))
}

/// Tell the terminal behind `h` its size (a terminal emulator on a pseudo-terminal's master
/// does this; so does `stty` for a serial line, whose size the system cannot know).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn set_window_size(h: &impl AsRawHandle, cols: u16, rows: u16) -> io::Result<()> {
    let w = abi::WinSize { rows, cols, _pad: 0 };
    call::raw(sys::TCSETWINSIZE, [h.as_raw_handle() as u64, &w as *const abi::WinSize as u64, 0, 0, 0, 0]).map(|_| ())
}
