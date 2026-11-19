//! Line discipline shared by the console and pseudo-terminals. It owns the terminal's modes
//! (`abi::Termios`) and size and turns typed bytes into what a reader gets:
//!
//! - canonical mode (`ICANON`, the default): line editing (erase, word erase, kill), Ctrl-D,
//!   delivery of whole lines;
//! - non-canonical ("raw") mode: bytes are delivered as they are typed, which is what line
//!   editors, pagers and full-screen programs ask for;
//! - `ECHO` and `ISIG` (Ctrl-C, and the status key Ctrl-T) work the same in both.
//!
//! Pure state machine: output (echo) goes to a buffer the caller sends.

use abi::termios::*;
use abi::{Termios, WinSize};
use alloc::{collections::VecDeque, vec::Vec};

/// What the terminal must do after a byte, besides echoing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Raise this signal on the foreground process group (Ctrl-C = `abi::sig::INT`).
    Signal(u32),
    /// Print the status report (Ctrl-T, as on BSD): every task and what it waits for.
    Status,
}

/// Where the canonical-mode input is inside an escape sequence (arrow and function keys send
/// `ESC [ ... letter`); the whole sequence is dropped instead of leaving `[A` on the line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Esc {
    None,
    Start,
    Body,
}

const LINE_MAX: usize = 4096;
/// Unread bytes kept in raw mode before further input is dropped.
const READY_MAX: usize = 64 * 1024;

pub struct LineDisc {
    line: Vec<u8>,
    ready: VecDeque<u8>,
    eof: bool,
    esc: Esc,
    termios: Termios,
    /// Size set by `tcsetwinsize` (rows 0 = never set: the terminal reports its own).
    pub winsize: WinSize,
}

impl LineDisc {
    pub const fn new() -> Self {
        LineDisc {
            line: Vec::new(),
            ready: VecDeque::new(),
            eof: false,
            esc: Esc::None,
            termios: Termios::cooked(),
            winsize: WinSize { rows: 0, cols: 0, _pad: 0 },
        }
    }

    pub fn termios(&self) -> Termios {
        self.termios
    }

    /// Change the modes. Leaving canonical mode hands over what was typed so far.
    pub fn set_termios(&mut self, t: Termios) {
        if t.lflag & ICANON == 0 {
            self.ready.extend(self.line.drain(..));
            self.esc = Esc::None;
        }
        self.termios = t;
    }

    /// Does output need `\n` -> `\r\n` (pseudo-terminals; the console does it itself)?
    pub fn onlcr(&self) -> bool {
        self.termios.oflag & (OPOST | ONLCR) == OPOST | ONLCR
    }

    fn flag(&self, f: u32) -> bool {
        self.termios.lflag & f != 0
    }

    /// Erase the last typed character from the line and (with echo) the screen.
    fn erase_one(&mut self, echo: &mut Vec<u8>) -> bool {
        // Bytes 0x80..0xBF continue a UTF-8 character: they go with its first byte.
        let mut any = false;
        while let Some(b) = self.line.pop() {
            any = true;
            if b & 0xC0 != 0x80 {
                break;
            }
        }
        if any && self.flag(ECHO) {
            echo.extend_from_slice(b"\x08 \x08");
        }
        any
    }

    /// Process one input byte. Echo output is appended to `echo`.
    pub fn feed(&mut self, mut c: u8, echo: &mut Vec<u8>) -> Option<Event> {
        let t = self.termios;
        let echo_on = self.flag(ECHO);
        if c == b'\r' && t.iflag & ICRNL != 0 {
            c = b'\n';
        }
        if self.flag(ISIG) {
            if c == t.cc[VINTR] && c != 0 {
                // Ctrl-C: drop everything typed and not yet read, interrupt the foreground group.
                self.line.clear();
                self.ready.clear();
                self.esc = Esc::None;
                if echo_on {
                    echo.extend_from_slice(b"^C\r\n");
                }
                return Some(Event::Signal(abi::sig::INT));
            }
            if c == 0x14 {
                // Ctrl-T: status report; the line being typed stays.
                echo.extend_from_slice(b"^T\r\n");
                return Some(Event::Status);
            }
        }
        if !self.flag(ICANON) {
            if self.ready.len() < READY_MAX {
                self.ready.push_back(c);
            }
            if echo_on {
                if c == b'\n' {
                    echo.push(b'\r');
                }
                echo.push(c);
            }
            return None;
        }
        // Canonical mode. Swallow escape sequences first.
        match self.esc {
            Esc::Start => {
                // `ESC [` and `ESC O` introduce a sequence; anything else was a lone Escape.
                self.esc = if c == b'[' || c == b'O' { Esc::Body } else { Esc::None };
                if self.esc == Esc::Body {
                    return None;
                }
            }
            Esc::Body => {
                if (0x40..=0x7e).contains(&c) {
                    self.esc = Esc::None;
                }
                return None;
            }
            Esc::None => {}
        }
        match c {
            0x1b => self.esc = Esc::Start,
            b'\n' => {
                self.ready.extend(self.line.drain(..));
                self.ready.push_back(b'\n');
                if echo_on {
                    echo.extend_from_slice(b"\r\n");
                }
            }
            _ if c == 0x08 || c == 0x7f || (c == t.cc[VERASE] && c != 0) => {
                self.erase_one(echo);
            }
            _ if c == t.cc[VEOF] && c != 0 => {
                // Ctrl-D: flush what was typed, or signal EOF on an empty line.
                if self.line.is_empty() {
                    self.eof = true;
                } else {
                    self.ready.extend(self.line.drain(..));
                }
            }
            _ if c == t.cc[VKILL] && c != 0 => while self.erase_one(echo) {},
            0x17 => {
                // Ctrl-W: erase the last word.
                while self.line.last() == Some(&b' ') {
                    self.erase_one(echo);
                }
                while self.line.last().is_some_and(|&b| b != b' ') {
                    self.erase_one(echo);
                }
            }
            b'\t' | 0x20..=0x7e | 0x80..=0xff => {
                if self.line.len() < LINE_MAX {
                    self.line.push(c);
                    if echo_on {
                        // A tab is shown as one space so that erasing it stays simple; UTF-8
                        // continuation bytes are echoed but do not move the erase position.
                        echo.push(if c == b'\t' { b' ' } else { c });
                    }
                }
            }
            _ => {}
        }
        None
    }

    /// A read would not block (data, a pending end-of-file, or raw mode with `VMIN` 0).
    pub fn readable(&self) -> bool {
        !self.ready.is_empty() || self.eof || (!self.flag(ICANON) && self.termios.cc[VMIN] == 0)
    }

    /// Take available bytes: `Some(n)` (0 = end of file, or nothing typed with `VMIN` 0), or
    /// `None` if a read must wait.
    pub fn read(&mut self, buf: &mut [u8]) -> Option<usize> {
        if !self.ready.is_empty() {
            let n = buf.len().min(self.ready.len());
            for (i, b) in self.ready.drain(..n).enumerate() {
                buf[i] = b;
            }
            return Some(n);
        }
        if self.eof {
            self.eof = false;
            return Some(0);
        }
        if !self.flag(ICANON) && self.termios.cc[VMIN] == 0 {
            return Some(0);
        }
        None
    }
}
