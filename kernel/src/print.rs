//! `print!`/`println!` (serial + framebuffer) and leveled logging macros.

use core::fmt::{self, Write};

struct Both;

impl Write for Both {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        crate::serial::write_str(s);
        crate::console::write_str(s);
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

/// Messages above this level are dropped.
pub const MAX_LEVEL: Level = Level::Debug;

pub fn _print(args: fmt::Arguments) {
    // Interrupts off for the whole message so concurrent tasks cannot interleave mid-line.
    x86_64::instructions::interrupts::without_interrupts(|| {
        let _ = Both.write_fmt(args);
    });
}

pub fn _log(level: Level, args: fmt::Arguments) {
    if level > MAX_LEVEL {
        return;
    }
    let tag = match level {
        Level::Error => "ERROR",
        Level::Warn => "WARN ",
        Level::Info => "INFO ",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    };
    _print(format_args!("[{tag}] {args}\n"));
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::print::_print(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::print!("{}\n", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error { ($($arg:tt)*) => { $crate::print::_log($crate::print::Level::Error, format_args!($($arg)*)) }; }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { $crate::print::_log($crate::print::Level::Warn, format_args!($($arg)*)) }; }
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { $crate::print::_log($crate::print::Level::Info, format_args!($($arg)*)) }; }
#[macro_export]
macro_rules! debug { ($($arg:tt)*) => { $crate::print::_log($crate::print::Level::Debug, format_args!($($arg)*)) }; }
