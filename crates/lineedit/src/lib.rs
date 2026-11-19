//! Terminal input for interactive programs, as pure logic:
//!
//! - [`KeyParser`]: the bytes a terminal sends (ASCII, UTF-8, control codes and VT100/xterm
//!   escape sequences for arrows and friends) -> [`Key`]s;
//! - [`Editor`]: a one-line editor with history, reverse search and a kill buffer, the kind
//!   every Unix shell has. It never touches a terminal: `handle` takes a key and appends the
//!   bytes to draw to a buffer, so it can be tested on the host and used over the console, a
//!   serial line or a pseudo-terminal alike.
//!
//! The line is drawn on a single screen row and scrolls sideways when it is longer than the
//! terminal is wide. That needs only three escape sequences (`CR`, erase-to-end-of-line and
//! cursor-right) and stays correct when the real terminal is wider than the size we were told.
#![no_std]
extern crate alloc;

use alloc::{format, string::String, vec::Vec};

/// A decoded key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Insert,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    /// Ctrl-Left / Ctrl-Right.
    WordLeft,
    WordRight,
    /// Ctrl with a letter (always lower case: `Ctrl('c')`).
    Ctrl(char),
    /// Alt with a key (or `ESC` followed by it).
    Alt(char),
    /// A lone Escape.
    Esc,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// After `ESC`.
    Esc,
    /// After `ESC [`: collecting parameter bytes.
    Csi,
    /// After `ESC O`.
    Ss3,
    /// Inside a UTF-8 character: bytes still expected.
    Utf8(u8),
}

/// Decodes terminal input one byte at a time.
pub struct KeyParser {
    state: State,
    params: [u8; 8],
    nparams: usize,
    utf8: u32,
}

impl Default for KeyParser {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyParser {
    pub const fn new() -> Self {
        KeyParser { state: State::Ground, params: [0; 8], nparams: 0, utf8: 0 }
    }

    /// Is the parser in the middle of an escape sequence? If no more input arrives shortly, the
    /// user pressed Escape by itself: call [`KeyParser::flush`].
    pub fn pending(&self) -> bool {
        self.state == State::Esc
    }

    /// Give up waiting for the rest of a sequence.
    pub fn flush(&mut self) -> Option<Key> {
        let was = self.state;
        self.state = State::Ground;
        (was == State::Esc).then_some(Key::Esc)
    }

    fn control(b: u8) -> Key {
        match b {
            b'\r' | b'\n' => Key::Enter,
            b'\t' => Key::Tab,
            0x08 | 0x7f => Key::Backspace,
            0 => Key::Ctrl('@'),
            1..=26 => Key::Ctrl((b'a' + b - 1) as char),
            _ => Key::Ctrl((b'@' + b) as char), // 0x1c..0x1f: Ctrl-\ ] ^ _
        }
    }

    fn csi_final(&self, b: u8) -> Option<Key> {
        let params = core::str::from_utf8(&self.params[..self.nparams]).unwrap_or("");
        let mut it = params.split(';');
        let first = it.next().unwrap_or("");
        let modifier = it.next().unwrap_or("");
        let ctrl = modifier == "5";
        Some(match b {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' if ctrl => Key::WordRight,
            b'D' if ctrl => Key::WordLeft,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            b'~' => match first {
                "1" | "7" => Key::Home,
                "2" => Key::Insert,
                "3" => Key::Delete,
                "4" | "8" => Key::End,
                "5" => Key::PageUp,
                "6" => Key::PageDown,
                _ => return None,
            },
            _ => return None,
        })
    }

    /// Feed one byte; returns a key when one is complete.
    pub fn feed(&mut self, b: u8) -> Option<Key> {
        match self.state {
            State::Ground => match b {
                0x1b => {
                    self.state = State::Esc;
                    None
                }
                0..=0x1f | 0x7f => Some(Self::control(b)),
                0x20..=0x7e => Some(Key::Char(b as char)),
                0xC0..=0xDF => self.utf8_start(b & 0x1F, 1),
                0xE0..=0xEF => self.utf8_start(b & 0x0F, 2),
                0xF0..=0xF7 => self.utf8_start(b & 0x07, 3),
                _ => None, // a stray continuation byte
            },
            State::Esc => {
                self.state = State::Ground;
                match b {
                    b'[' => {
                        self.state = State::Csi;
                        self.nparams = 0;
                        None
                    }
                    b'O' => {
                        self.state = State::Ss3;
                        None
                    }
                    0x1b => {
                        self.state = State::Esc;
                        Some(Key::Esc)
                    }
                    0x7f | 0x08 => Some(Key::Alt('\x7f')),
                    0x20..=0x7e => Some(Key::Alt(b as char)),
                    _ => Some(Self::control(b)),
                }
            }
            State::Csi => match b {
                0x30..=0x3f => {
                    if self.nparams < self.params.len() {
                        self.params[self.nparams] = b;
                        self.nparams += 1;
                    }
                    None
                }
                0x20..=0x2f => None,
                _ => {
                    self.state = State::Ground;
                    self.csi_final(b)
                }
            },
            State::Ss3 => {
                self.state = State::Ground;
                self.nparams = 0;
                self.csi_final(b)
            }
            State::Utf8(left) => {
                if b & 0xC0 != 0x80 {
                    // Not a continuation: drop the broken character and start over.
                    self.state = State::Ground;
                    return self.feed(b);
                }
                self.utf8 = self.utf8 << 6 | (b & 0x3F) as u32;
                if left > 1 {
                    self.state = State::Utf8(left - 1);
                    return None;
                }
                self.state = State::Ground;
                char::from_u32(self.utf8).map(Key::Char)
            }
        }
    }

    fn utf8_start(&mut self, bits: u8, more: u8) -> Option<Key> {
        self.utf8 = bits as u32;
        self.state = State::Utf8(more);
        None
    }
}

/// Command history: oldest first, no empty lines, no immediate repeats.
#[derive(Default)]
pub struct History {
    entries: Vec<String>,
    max: usize,
}

impl History {
    pub fn new(max: usize) -> Self {
        History { entries: Vec::new(), max }
    }
    /// Remember `line`; returns whether it was added (not blank, not a repeat of the last one).
    pub fn add(&mut self, line: &str) -> bool {
        let line = line.trim_end();
        if line.trim().is_empty() || self.entries.last().is_some_and(|l| l == line) {
            return false;
        }
        self.entries.push(line.into());
        if self.entries.len() > self.max {
            self.entries.remove(0);
        }
        true
    }
    pub fn entries(&self) -> &[String] {
        &self.entries
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// What a key did, for the program driving the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Keep reading keys.
    Continue,
    /// Enter: the finished line.
    Submit(String),
    /// Ctrl-D on an empty line.
    Eof,
    /// Ctrl-C: the line was abandoned.
    Interrupt,
    /// Tab: the program may complete the word before the cursor ([`Editor::replace`]).
    Complete,
    /// Ctrl-L: the program should clear the screen and call [`Editor::refresh`].
    Clear,
}

struct Search {
    query: String,
    /// History index of the current match.
    at: Option<usize>,
}

pub struct Editor {
    buf: Vec<char>,
    cur: usize,
    prompt: String,
    prompt_width: usize,
    cols: usize,
    /// First character of `buf` shown (sideways scrolling).
    scroll: usize,
    pub history: History,
    /// History entry being shown (`None`: the line being typed), and that line while browsing.
    hist_pos: Option<usize>,
    typed: Vec<char>,
    search: Option<Search>,
    /// Text removed by Ctrl-K/U/W, pasted back by Ctrl-Y.
    killed: Vec<char>,
}

/// Width of `s` on screen: characters outside escape sequences.
pub fn visible_width(s: &str) -> usize {
    let mut n = 0;
    let mut cs = s.chars();
    while let Some(c) = cs.next() {
        if c == '\x1b' {
            // `ESC [ ... final`
            if cs.next() == Some('[') {
                for c in cs.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
        } else if !c.is_control() {
            n += 1;
        }
    }
    n
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Editor {
    pub fn new(history_max: usize) -> Self {
        Editor {
            buf: Vec::new(),
            cur: 0,
            prompt: String::new(),
            prompt_width: 0,
            cols: 80,
            scroll: 0,
            history: History::new(history_max),
            hist_pos: None,
            typed: Vec::new(),
            search: None,
            killed: Vec::new(),
        }
    }

    /// Start a new line with this prompt (which may contain colour escape sequences) on a
    /// terminal `cols` wide, and draw it.
    pub fn begin(&mut self, prompt: &str, cols: usize, out: &mut Vec<u8>) {
        self.buf.clear();
        self.cur = 0;
        self.scroll = 0;
        self.hist_pos = None;
        self.search = None;
        self.prompt = prompt.into();
        self.prompt_width = visible_width(prompt);
        self.cols = cols.max(20);
        self.refresh(out);
    }

    pub fn line(&self) -> String {
        self.buf.iter().collect()
    }

    /// Cursor position as a character index into the line.
    pub fn cursor(&self) -> usize {
        self.cur
    }

    /// Replace characters `start..end` with `text` and put the cursor after it (completion).
    pub fn replace(&mut self, start: usize, end: usize, text: &str, out: &mut Vec<u8>) {
        let (start, end) = (start.min(self.buf.len()), end.min(self.buf.len()));
        self.buf.splice(start..end, text.chars());
        self.cur = start + text.chars().count();
        self.refresh(out);
    }

    /// Characters that fit between the prompt and the right margin.
    fn room(&self) -> usize {
        self.cols.saturating_sub(self.shown_prompt_width() + 1).max(4)
    }

    fn shown_prompt_width(&self) -> usize {
        match &self.search {
            Some(s) => "(search)`': ".len() + s.query.chars().count(),
            None => self.prompt_width,
        }
    }

    /// Redraw the line and put the terminal cursor where the edit cursor is.
    pub fn refresh(&mut self, out: &mut Vec<u8>) {
        let room = self.room();
        // Jump by half a screen, so typing at the end of a long line redraws only now and then
        // (each redraw is a line's worth of output on a slow serial line).
        if self.cur < self.scroll {
            self.scroll = self.cur.saturating_sub(room / 2);
        } else if self.cur > self.scroll + room {
            self.scroll = self.cur - room / 2;
        }
        if self.buf.len() <= room {
            self.scroll = 0;
        }
        out.push(b'\r');
        match &self.search {
            Some(s) => out.extend_from_slice(format!("(search)`{}': ", s.query).as_bytes()),
            None => out.extend_from_slice(self.prompt.as_bytes()),
        }
        let end = self.buf.len().min(self.scroll + room);
        let shown: String = self.buf[self.scroll..end].iter().collect();
        out.extend_from_slice(shown.as_bytes());
        out.extend_from_slice(b"\x1b[K\r");
        let col = self.shown_prompt_width() + self.cur - self.scroll;
        if col > 0 {
            out.extend_from_slice(format!("\x1b[{col}C").as_bytes());
        }
    }

    fn set_buf(&mut self, text: Vec<char>) {
        self.cur = text.len();
        self.buf = text;
    }

    fn history_move(&mut self, back: bool) {
        let n = self.history.len();
        let next = match (self.hist_pos, back) {
            (None, true) if n > 0 => Some(n - 1),
            (None, _) => return,
            (Some(0), true) => return,
            (Some(i), true) => Some(i - 1),
            (Some(i), false) if i + 1 < n => Some(i + 1),
            (Some(_), false) => None,
        };
        if self.hist_pos.is_none() {
            self.typed = self.buf.clone();
        }
        self.hist_pos = next;
        let text = match next {
            Some(i) => self.history.entries[i].chars().collect(),
            None => core::mem::take(&mut self.typed),
        };
        self.set_buf(text);
    }

    /// Find the newest history entry before index `before` containing the search text.
    fn search_from(&mut self, before: usize) {
        let Some(s) = &mut self.search else { return };
        let hit = (0..before.min(self.history.entries.len())).rev().find(|&i| self.history.entries[i].contains(s.query.as_str()));
        if let Some(i) = hit {
            s.at = Some(i);
            let entry = &self.history.entries[i];
            let pos = entry.find(s.query.as_str()).map_or(0, |b| entry[..b].chars().count());
            self.buf = entry.chars().collect();
            self.cur = pos;
        }
    }

    fn word_left(&self) -> usize {
        let mut i = self.cur;
        while i > 0 && !is_word(self.buf[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word(self.buf[i - 1]) {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let mut i = self.cur;
        while i < self.buf.len() && !is_word(self.buf[i]) {
            i += 1;
        }
        while i < self.buf.len() && is_word(self.buf[i]) {
            i += 1;
        }
        i
    }

    fn kill(&mut self, start: usize, end: usize) {
        if start < end {
            self.killed = self.buf.drain(start..end).collect();
            self.cur = start;
        }
    }

    /// Keys while Ctrl-R search is active. Returns `None` if the key ends the search and
    /// should then be handled normally.
    fn search_key(&mut self, key: Key) -> Option<Outcome> {
        let s = self.search.as_mut()?;
        match key {
            Key::Char(c) => {
                s.query.push(c);
                let from = s.at.map_or(self.history.len(), |i| i + 1);
                self.search_from(from);
            }
            Key::Backspace => {
                s.query.pop();
                s.at = None;
                self.search_from(self.history.len());
            }
            Key::Ctrl('r') => {
                let from = s.at.unwrap_or(self.history.len());
                self.search_from(from);
            }
            Key::Ctrl('c') | Key::Ctrl('g') => {
                self.search = None;
                let typed = core::mem::take(&mut self.typed);
                self.set_buf(typed);
            }
            _ => {
                // Anything else accepts the match and acts on it.
                self.search = None;
                return None;
            }
        }
        Some(Outcome::Continue)
    }

    /// Apply a key. Whatever must be drawn is appended to `out`.
    pub fn handle(&mut self, key: Key, out: &mut Vec<u8>) -> Outcome {
        if self.search.is_some() {
            if let Some(o) = self.search_key(key) {
                self.refresh(out);
                return o;
            }
        }
        let len = self.buf.len();
        match key {
            Key::Char(c) => {
                self.buf.insert(self.cur, c);
                self.cur += 1;
                // Typing at the end of the line while the cursor stays on screen needs no redraw.
                if self.cur == self.buf.len() && self.cur <= self.scroll + self.room() {
                    let mut b = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                    return Outcome::Continue;
                }
            }
            Key::Enter => {
                self.search = None;
                let line = self.line();
                self.history.add(&line);
                // Leave the whole line visible, cursor at its end, then go to the next row.
                self.cur = self.buf.len();
                out.push(b'\n');
                return Outcome::Submit(line);
            }
            Key::Tab => return Outcome::Complete,
            Key::Ctrl('c') => {
                out.extend_from_slice(b"^C\n");
                return Outcome::Interrupt;
            }
            Key::Ctrl('d') if len == 0 => return Outcome::Eof,
            Key::Ctrl('l') => return Outcome::Clear,
            Key::Backspace if self.cur > 0 => {
                self.cur -= 1;
                self.buf.remove(self.cur);
            }
            Key::Delete | Key::Ctrl('d') if self.cur < len => {
                self.buf.remove(self.cur);
            }
            Key::Left | Key::Ctrl('b') => self.cur = self.cur.saturating_sub(1),
            Key::Right | Key::Ctrl('f') => self.cur = (self.cur + 1).min(len),
            Key::Home | Key::Ctrl('a') => self.cur = 0,
            Key::End | Key::Ctrl('e') => self.cur = len,
            Key::WordLeft | Key::Alt('b') => self.cur = self.word_left(),
            Key::WordRight | Key::Alt('f') => self.cur = self.word_right(),
            Key::Up | Key::Ctrl('p') => self.history_move(true),
            Key::Down | Key::Ctrl('n') => self.history_move(false),
            Key::Ctrl('k') => self.kill(self.cur, len),
            Key::Ctrl('u') => self.kill(0, self.cur),
            Key::Ctrl('w') => {
                // Back to the start of the blank-delimited word.
                let mut i = self.cur;
                while i > 0 && self.buf[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.buf[i - 1] != ' ' {
                    i -= 1;
                }
                self.kill(i, self.cur);
            }
            Key::Alt('\x7f') => self.kill(self.word_left(), self.cur),
            Key::Alt('d') => self.kill(self.cur, self.word_right()),
            Key::Ctrl('y') => {
                let text = self.killed.clone();
                let n = text.len();
                self.buf.splice(self.cur..self.cur, text);
                self.cur += n;
            }
            Key::Ctrl('r') => {
                self.typed = self.buf.clone();
                self.search = Some(Search { query: String::new(), at: None });
            }
            _ => return Outcome::Continue,
        }
        self.refresh(out);
        Outcome::Continue
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    fn keys(bytes: &[u8]) -> Vec<Key> {
        let mut p = KeyParser::new();
        bytes.iter().filter_map(|&b| p.feed(b)).collect()
    }

    #[test]
    fn plain_and_control_keys() {
        assert_eq!(keys(b"a\r\t\x7f\x03\x04"), [Key::Char('a'), Key::Enter, Key::Tab, Key::Backspace, Key::Ctrl('c'), Key::Ctrl('d')]);
        assert_eq!(keys(b"\n\x08\x01"), [Key::Enter, Key::Backspace, Key::Ctrl('a')]);
    }

    #[test]
    fn escape_sequences() {
        assert_eq!(keys(b"\x1b[A\x1b[B\x1b[C\x1b[D"), [Key::Up, Key::Down, Key::Right, Key::Left]);
        assert_eq!(keys(b"\x1b[H\x1b[F\x1b[1~\x1b[4~\x1b[3~"), [Key::Home, Key::End, Key::Home, Key::End, Key::Delete]);
        assert_eq!(keys(b"\x1bOA\x1bOH\x1b[5~\x1b[6~\x1b[2~"), [Key::Up, Key::Home, Key::PageUp, Key::PageDown, Key::Insert]);
        assert_eq!(keys(b"\x1b[1;5C\x1b[1;5D"), [Key::WordRight, Key::WordLeft]);
        assert_eq!(keys(b"\x1bb\x1bf\x1b\x7f"), [Key::Alt('b'), Key::Alt('f'), Key::Alt('\x7f')]);
        assert_eq!(keys(b"\x1b[99zx"), [Key::Char('x')], "unknown sequences are swallowed whole");
    }

    #[test]
    fn lone_escape_needs_a_flush() {
        let mut p = KeyParser::new();
        assert_eq!(p.feed(0x1b), None);
        assert!(p.pending());
        assert_eq!(p.flush(), Some(Key::Esc));
        assert!(!p.pending());
        assert_eq!(p.feed(b'x'), Some(Key::Char('x')));
        assert_eq!(p.flush(), None);
    }

    #[test]
    fn utf8() {
        assert_eq!(keys("é€😀".as_bytes()), [Key::Char('é'), Key::Char('€'), Key::Char('😀')]);
        assert_eq!(keys(b"\xC3x"), [Key::Char('x')], "a broken character is dropped");
        assert_eq!(keys(b"\x80a"), [Key::Char('a')]);
    }

    /// Type `input` into a fresh editor; returns the editor and the last outcome.
    fn typed(ed: &mut Editor, input: &[u8]) -> Outcome {
        let mut out = Vec::new();
        let mut last = Outcome::Continue;
        for k in keys(input) {
            last = ed.handle(k, &mut out);
        }
        last
    }

    fn editor() -> Editor {
        let mut ed = Editor::new(100);
        ed.begin("$ ", 80, &mut Vec::new());
        ed
    }

    #[test]
    fn typing_and_submitting() {
        let mut ed = editor();
        assert_eq!(typed(&mut ed, b"echo hi\r"), Outcome::Submit("echo hi".into()));
        assert_eq!(ed.history.entries(), ["echo hi"]);
    }

    #[test]
    fn cursor_movement_and_editing() {
        let mut ed = editor();
        typed(&mut ed, b"hello world");
        typed(&mut ed, b"\x01X"); // Ctrl-A, insert at the start
        assert_eq!(ed.line(), "Xhello world");
        typed(&mut ed, b"\x05!"); // Ctrl-E
        assert_eq!(ed.line(), "Xhello world!");
        typed(&mut ed, b"\x1b[D\x1b[D\x7f"); // two left, backspace
        assert_eq!(ed.line(), "Xhello word!");
        typed(&mut ed, b"\x1b[3~"); // delete
        assert_eq!(ed.line(), "Xhello wor!");
        typed(&mut ed, b"\x1bb\x1bb"); // two words back
        assert_eq!(ed.cursor(), 0);
        typed(&mut ed, b"\x1bf");
        assert_eq!(ed.cursor(), 6);
        typed(&mut ed, b"\x1b[H\x1b[3~");
        assert_eq!(ed.line(), "hello wor!");
    }

    #[test]
    fn kill_and_yank() {
        let mut ed = editor();
        typed(&mut ed, b"one two three");
        typed(&mut ed, b"\x17"); // Ctrl-W
        assert_eq!(ed.line(), "one two ");
        typed(&mut ed, b"\x01\x19"); // Ctrl-A Ctrl-Y
        assert_eq!(ed.line(), "threeone two ");
        typed(&mut ed, b"\x0b"); // Ctrl-K
        assert_eq!(ed.line(), "three");
        typed(&mut ed, b"\x15"); // Ctrl-U
        assert_eq!(ed.line(), "");
        typed(&mut ed, b"\x19");
        assert_eq!(ed.line(), "three");
    }

    #[test]
    fn interrupt_eof_complete_clear() {
        let mut ed = editor();
        assert_eq!(typed(&mut ed, b"\x04"), Outcome::Eof);
        assert_eq!(typed(&mut ed, b"ab\x04"), Outcome::Continue, "Ctrl-D on a non-empty line deletes");
        assert_eq!(typed(&mut ed, b"\t"), Outcome::Complete);
        assert_eq!(typed(&mut ed, b"\x0c"), Outcome::Clear);
        assert_eq!(typed(&mut ed, b"\x03"), Outcome::Interrupt);
    }

    #[test]
    fn history_navigation_keeps_the_typed_line() {
        let mut ed = editor();
        for l in ["first", "second", "second", "  ", "third"] {
            ed.history.add(l);
        }
        assert_eq!(ed.history.entries(), ["first", "second", "third"]);
        typed(&mut ed, b"draft\x1b[A");
        assert_eq!(ed.line(), "third");
        typed(&mut ed, b"\x1b[A\x1b[A\x1b[A"); // stops at the oldest
        assert_eq!(ed.line(), "first");
        typed(&mut ed, b"\x1b[B\x1b[B\x1b[B");
        assert_eq!(ed.line(), "draft");
        typed(&mut ed, b"\x1b[B");
        assert_eq!(ed.line(), "draft");
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::new(3);
        for i in 0..5 {
            h.add(&i.to_string());
        }
        assert_eq!(h.entries(), ["2", "3", "4"]);
    }

    #[test]
    fn reverse_search() {
        let mut ed = editor();
        for l in ["cargo build", "ls -l", "cargo test", "echo done"] {
            ed.history.add(l);
        }
        typed(&mut ed, b"\x12car");
        assert_eq!(ed.line(), "cargo test");
        typed(&mut ed, b"\x12"); // older match
        assert_eq!(ed.line(), "cargo build");
        assert_eq!(typed(&mut ed, b"\r"), Outcome::Submit("cargo build".into()));
        ed.begin("$ ", 80, &mut Vec::new());
        typed(&mut ed, b"keep\x12ls\x03"); // Ctrl-C leaves the search, restoring the line
        assert_eq!(ed.line(), "keep");
        typed(&mut ed, b"\x12ls\x05 -a"); // another key accepts the match
        assert_eq!(ed.line(), "ls -l -a");
    }

    #[test]
    fn completion_replaces_a_range() {
        let mut ed = editor();
        typed(&mut ed, b"cat /etc/pa");
        let mut out = Vec::new();
        ed.replace(4, 11, "/etc/passwd ", &mut out);
        assert_eq!(ed.line(), "cat /etc/passwd ");
        assert_eq!(ed.cursor(), 16);
    }

    #[test]
    fn drawing() {
        let mut ed = Editor::new(10);
        let mut out = Vec::new();
        ed.begin("\x1b[1m$\x1b[0m ", 80, &mut out);
        assert_eq!(out, b"\r\x1b[1m$\x1b[0m \x1b[K\r\x1b[2C", "the prompt's escape sequences take no room");
        out.clear();
        ed.handle(Key::Char('a'), &mut out);
        assert_eq!(out, b"a", "typing at the end just prints the character");
        out.clear();
        ed.handle(Key::Home, &mut out);
        assert_eq!(out, b"\r\x1b[1m$\x1b[0m a\x1b[K\r\x1b[2C");
        assert_eq!(visible_width("\x1b[1;32mroot@host\x1b[0m:\x1b[34m~\x1b[0m# "), 13);
    }

    #[test]
    fn long_lines_scroll_sideways() {
        let mut ed = Editor::new(10);
        let mut out = Vec::new();
        ed.begin("$ ", 20, &mut out); // room for 17 characters
        let text: std::string::String = ('a'..='z').collect();
        for c in text.chars() {
            out.clear();
            ed.handle(Key::Char(c), &mut out);
        }
        // The last redraw (when the cursor left the screen) showed the end of the line.
        let mut out = Vec::new();
        ed.refresh(&mut out);
        let drawn = std::string::String::from_utf8(out.clone()).unwrap();
        assert!(drawn.contains("z\x1b[K"), "the tail is shown: {drawn:?}");
        assert!(!drawn.contains("abc"));
        out.clear();
        ed.handle(Key::Home, &mut out);
        let drawn = std::string::String::from_utf8(out).unwrap();
        assert!(drawn.contains("$ abcdefghijklmnopq\x1b[K"), "the head is shown: {drawn:?}");
        assert_eq!(ed.line(), text);
        let _ = vec![0];
    }
}
