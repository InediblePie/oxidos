//! The console terminal (`/dev/console`): the line discipline (`ldisc.rs`: cooked or raw mode,
//! echo, signal keys) over the keyboard/serial
//! input queue, output to serial + framebuffer. A `tty-pump` task feeds typed bytes through the
//! line discipline even when nobody is reading, so Ctrl-C reaches the foreground process group.

use super::ldisc::LineDisc;
use super::*;
use crate::sync::{IrqLock, WaitQueue};
use core::sync::atomic::AtomicBool;

static INPUT_WQ: WaitQueue = WaitQueue::new();
static READ_WQ: WaitQueue = WaitQueue::new();
static STATE: IrqLock<LineDisc> = IrqLock::new(LineDisc::new());
static PUMP: crate::sync::Mutex<()> = crate::sync::Mutex::new(());
/// Foreground process group of the console (0 = none: Ctrl-C does nothing).
static FG_PGRP: AtomicU64 = AtomicU64::new(0);

/// Wake the pump after input arrived (called from interrupt handlers).
pub fn notify() {
    INPUT_WQ.wake_all();
}

/// Start the task that drains the keyboard queue.
pub fn start() {
    crate::sched::spawn("tty-pump", || loop {
        INPUT_WQ.wait_until_uninterruptible(|| !crate::keyboard::pop_is_empty());
        pump();
    });
}

/// Move typed bytes through the line discipline; echo them; raise Ctrl-C.
fn pump() {
    let _g = PUMP.lock();
    let mut any = false;
    while let Some(c) = crate::keyboard::pop() {
        any = true;
        let mut echo = Vec::new();
        let ev = STATE.lock().feed(c, &mut echo);
        echo.retain(|&b| b != b'\r'); // the framebuffer/serial console wants bare \n
        write_out(&echo);
        match ev {
            Some(super::ldisc::Event::Signal(sig)) => {
                let fg = FG_PGRP.load(Ordering::Relaxed);
                if fg != 0 {
                    crate::proc::signal_group(fg, sig);
                }
            }
            Some(super::ldisc::Event::Status) => write_out(crate::sched::status_report().as_bytes()),
            None => {}
        }
    }
    if any {
        READ_WQ.wake_all();
        POLL_WQ.wake_all();
    }
}

/// Show `prompt`, wait up to `timeout_ns` for a key press and swallow it; false if none came. The
/// pump is held off meanwhile: it would otherwise take the key first, to echo it and queue it for
/// a reader. It is held from before the prompt appears, so that no answer can be too quick.
#[cfg(feature = "hwtest")]
pub fn wait_key(prompt: &str, timeout_ns: u64) -> bool {
    let _g = PUMP.lock();
    crate::println!("{prompt}");
    let t0 = crate::time::monotonic_ns();
    while crate::keyboard::pop_is_empty() {
        if crate::time::monotonic_ns() - t0 >= timeout_ns {
            return false;
        }
        crate::sched::sleep_ms(50);
    }
    while crate::keyboard::pop().is_some() {} // an arrow key is several bytes
    true
}

/// Write raw bytes to the console (UTF-8 passes through; invalid bytes are shown as Latin-1).
pub fn write_out(bytes: &[u8]) {
    match core::str::from_utf8(bytes) {
        Ok(s) => crate::print::_print(format_args!("{s}")),
        Err(_) => {
            for &b in bytes {
                crate::print::_print(format_args!("{}", b as char));
            }
        }
    }
}

/// An open console (`nonblock` is per open file description).
pub struct Console {
    nonblock: AtomicBool,
}

impl Console {
    pub fn new() -> Self {
        Console { nonblock: AtomicBool::new(false) }
    }
}

impl FileOps for Console {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            pump();
            if let Some(n) = STATE.lock().read(buf) {
                return Ok(n);
            }
            if self.nonblock.load(Ordering::Relaxed) {
                return Err(Errno::Again);
            }
            if !READ_WQ.wait_until(|| STATE.lock().readable() || !crate::keyboard::pop_is_empty()) {
                return Err(Errno::Intr);
            }
        }
    }
    fn write(&self, buf: &[u8]) -> Result<usize> {
        for chunk in buf.chunks(512) {
            write_out(chunk);
        }
        Ok(buf.len())
    }
    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Tty as u32, mode: 0o666, nlink: 1, ..Default::default() })
    }
    fn poll(&self, _events: u16) -> u16 {
        let mut r = abi::poll::OUT;
        if STATE.lock().readable() || !crate::keyboard::pop_is_empty() {
            r |= abi::poll::IN;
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
    fn tcgetpgrp(&self) -> Result<u64> {
        Ok(FG_PGRP.load(Ordering::Relaxed))
    }
    fn tcsetpgrp(&self, pgid: u64) -> Result<()> {
        FG_PGRP.store(pgid, Ordering::Relaxed);
        Ok(())
    }
    fn termios(&self) -> Result<abi::Termios> {
        Ok(STATE.lock().termios())
    }
    fn set_termios(&self, t: &abi::Termios) -> Result<()> {
        pump(); // what was typed so far is interpreted under the old modes
        STATE.lock().set_termios(*t);
        READ_WQ.wake_all();
        POLL_WQ.wake_all();
        Ok(())
    }
    fn winsize(&self) -> Result<abi::WinSize> {
        Ok(winsize())
    }
    fn set_winsize(&self, w: &abi::WinSize) -> Result<()> {
        if w.rows == 0 || w.cols == 0 {
            return Err(Errno::Inval);
        }
        let changed = {
            let mut st = STATE.lock();
            let changed = st.winsize != *w;
            st.winsize = *w;
            changed
        };
        let fg = FG_PGRP.load(Ordering::Relaxed);
        if changed && fg != 0 {
            crate::proc::signal_group(fg, abi::sig::WINCH);
        }
        Ok(())
    }
}

/// Size of the console: what `tcsetwinsize` recorded (a serial terminal's size is whatever the
/// user says it is), else the framebuffer's text grid, else the classic 80x24.
pub fn winsize() -> abi::WinSize {
    let set = STATE.lock().winsize;
    if set.rows != 0 {
        return set;
    }
    let (cols, rows) = crate::console::size().unwrap_or((80, 24));
    abi::WinSize { rows: rows as u16, cols: cols as u16, _pad: 0 }
}

/// Make `pgid` the console's foreground group (used by `spawn2`).
pub fn set_foreground(pgid: u64) {
    FG_PGRP.store(pgid, Ordering::Relaxed);
}
