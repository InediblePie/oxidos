//! A VT100/xterm screen: bytes of program output in, a grid of cells out.

use std::collections::VecDeque;

/// Lines kept above the screen.
const HISTORY: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Default,
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
    pub inverse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell { c: ' ', style: Style::default() }
    }
}

type Line = Vec<Cell>;

#[derive(Clone, Copy, Default)]
struct Cursor {
    x: usize,
    y: usize,
    /// The last column has been written; the next character wraps.
    wrap: bool,
    style: Style,
}

enum State {
    Ground,
    Escape,
    /// ESC followed by an intermediate: one more byte, ignored.
    Skip,
    Csi { params: Vec<u16>, private: bool, ignore: bool },
    Osc { text: Vec<u8>, escape: bool },
}

pub struct Screen {
    cols: usize,
    rows: usize,
    lines: Vec<Line>,
    history: VecDeque<Line>,
    /// The primary screen while the alternate one is shown.
    primary: Option<(Vec<Line>, Cursor)>,
    cursor: Cursor,
    saved: Cursor,
    top: usize,
    bottom: usize,
    autowrap: bool,
    pub cursor_visible: bool,
    state: State,
    utf8: Vec<u8>,
    title: Option<String>,
    /// Answers to the program's questions, to be written back to it.
    pub replies: Vec<u8>,
}

fn blank(cols: usize, style: Style) -> Line {
    // Erased cells keep the background colour.
    vec![Cell { c: ' ', style: Style { bg: style.bg, ..Style::default() } }; cols]
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Screen {
        let (cols, rows) = (cols.max(2), rows.max(2));
        Screen {
            cols,
            rows,
            lines: vec![blank(cols, Style::default()); rows],
            history: VecDeque::new(),
            primary: None,
            cursor: Cursor::default(),
            saved: Cursor::default(),
            top: 0,
            bottom: rows - 1,
            autowrap: true,
            cursor_visible: true,
            state: State::Ground,
            utf8: Vec::new(),
            title: None,
            replies: Vec::new(),
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.cursor.x, self.cursor.y)
    }

    /// Lines that have scrolled off the top.
    pub fn history_len(&self) -> usize {
        if self.primary.is_some() { 0 } else { self.history.len() }
    }

    /// Row `y` of the view `back` lines above the live screen.
    pub fn view(&self, y: usize, back: usize) -> &[Cell] {
        let back = back.min(self.history_len());
        if y < back { &self.history[self.history.len() - back + y] } else { &self.lines[y - back] }
    }

    pub fn take_title(&mut self) -> Option<String> {
        self.title.take()
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(2));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        // Keep the cursor's line on the screen: lines above go into the history.
        let shift = (self.cursor.y + 1).saturating_sub(rows);
        for line in self.lines.drain(..shift) {
            if self.primary.is_none() {
                self.history.push_back(line);
            }
        }
        self.cursor.y -= shift;
        // A taller screen brings lines back.
        let mut grow = rows.saturating_sub(self.rows);
        while grow > 0
            && self.primary.is_none()
            && let Some(line) = self.history.pop_back()
        {
            self.lines.insert(0, line);
            self.cursor.y += 1;
            grow -= 1;
        }
        self.lines.resize_with(rows, || blank(cols, Style::default()));
        for line in &mut self.lines {
            line.resize(cols, Cell::default());
        }
        for line in &mut self.history {
            line.resize(cols, Cell::default());
        }
        if let Some((lines, _)) = &mut self.primary {
            lines.resize_with(rows, || blank(cols, Style::default()));
            lines.iter_mut().for_each(|l| l.resize(cols, Cell::default()));
        }
        (self.cols, self.rows, self.top, self.bottom) = (cols, rows, 0, rows - 1);
        self.cursor.x = self.cursor.x.min(cols - 1);
        self.cursor.y = self.cursor.y.min(rows - 1);
        self.cursor.wrap = false;
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    fn scroll_up(&mut self, n: usize) {
        for _ in 0..n.min(self.bottom - self.top + 1) {
            let line = self.lines.remove(self.top);
            if self.top == 0 && self.primary.is_none() {
                self.history.push_back(line);
                if self.history.len() > HISTORY {
                    self.history.pop_front();
                }
            }
            self.lines.insert(self.bottom, blank(self.cols, self.cursor.style));
        }
    }

    fn scroll_down(&mut self, n: usize) {
        for _ in 0..n.min(self.bottom - self.top + 1) {
            self.lines.remove(self.bottom);
            self.lines.insert(self.top, blank(self.cols, self.cursor.style));
        }
    }

    fn line_feed(&mut self) {
        self.cursor.wrap = false;
        if self.cursor.y == self.bottom {
            self.scroll_up(1);
        } else if self.cursor.y + 1 < self.rows {
            self.cursor.y += 1;
        }
    }

    fn put(&mut self, c: char) {
        if self.cursor.wrap && self.autowrap {
            self.cursor.x = 0;
            self.line_feed();
        }
        let Cursor { x, y, style, .. } = self.cursor;
        self.lines[y][x] = Cell { c, style };
        if x + 1 < self.cols {
            self.cursor.x += 1;
        } else {
            self.cursor.wrap = true;
        }
    }

    fn goto(&mut self, x: usize, y: usize) {
        self.cursor.x = x.min(self.cols - 1);
        self.cursor.y = y.min(self.rows - 1);
        self.cursor.wrap = false;
    }

    fn control(&mut self, b: u8) {
        match b {
            b'\r' => self.goto(0, self.cursor.y),
            b'\n' | 0x0b | 0x0c => self.line_feed(),
            0x08 => self.goto(self.cursor.x.saturating_sub(1), self.cursor.y),
            b'\t' => self.goto((self.cursor.x / 8 + 1) * 8, self.cursor.y),
            _ => {}
        }
    }

    fn byte(&mut self, b: u8) {
        // Controls act in the middle of sequences too.
        if b < 0x20 && b != 0x1b && !matches!(self.state, State::Osc { .. }) {
            self.utf8.clear();
            return self.control(b);
        }
        match std::mem::replace(&mut self.state, State::Ground) {
            State::Ground => match b {
                0x1b => self.state = State::Escape,
                0x7f => {}
                0..0x80 => {
                    self.utf8.clear();
                    self.put(b as char);
                }
                _ => {
                    // A continuation byte with nothing before it is noise.
                    if b & 0xC0 == 0xC0 {
                        self.utf8.clear();
                    } else if self.utf8.is_empty() {
                        return;
                    }
                    self.utf8.push(b);
                    let need = match self.utf8[0] {
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        _ => 4,
                    };
                    if self.utf8.len() >= need {
                        let c = std::str::from_utf8(&self.utf8).ok().and_then(|s| s.chars().next());
                        self.utf8.clear();
                        self.put(c.unwrap_or('\u{FFFD}'));
                    }
                }
            },
            State::Escape => self.escape(b),
            State::Skip => {}
            State::Csi { mut params, mut private, mut ignore } => {
                match b {
                    b'0'..=b'9' => {
                        if let Some(p) = params.last_mut() {
                            *p = p.saturating_mul(10).saturating_add(u16::from(b - b'0'));
                        }
                    }
                    b';' | b':' => {
                        if params.len() < 16 {
                            params.push(0);
                        }
                    }
                    b'?' => private = true,
                    b' '..=b'/' | b'<'..=b'>' => ignore = true,
                    0x40..=0x7e => {
                        if !ignore {
                            self.csi(b, &params, private);
                        }
                        return;
                    }
                    0x1b => {
                        self.state = State::Escape;
                        return;
                    }
                    _ => return,
                }
                self.state = State::Csi { params, private, ignore };
            }
            State::Osc { mut text, escape } => match b {
                0x07 => self.osc(&text),
                b'\\' if escape => self.osc(&text),
                0x1b => self.state = State::Osc { text, escape: true },
                _ => {
                    if text.len() < 256 {
                        text.push(b);
                    }
                    self.state = State::Osc { text, escape: false };
                }
            },
        }
    }

    fn escape(&mut self, b: u8) {
        match b {
            b'[' => self.state = State::Csi { params: vec![0], private: false, ignore: false },
            b']' => self.state = State::Osc { text: Vec::new(), escape: false },
            b'(' | b')' | b'#' | b'%' => self.state = State::Skip,
            b'7' => self.saved = self.cursor,
            b'8' => {
                self.cursor = self.saved;
                self.goto(self.cursor.x, self.cursor.y);
            }
            b'D' => self.line_feed(),
            b'E' => {
                self.goto(0, self.cursor.y);
                self.line_feed();
            }
            b'M' => {
                if self.cursor.y == self.top {
                    self.scroll_down(1);
                } else {
                    self.goto(self.cursor.x, self.cursor.y.saturating_sub(1));
                }
            }
            b'c' => {
                let history = std::mem::take(&mut self.history);
                *self = Screen::new(self.cols, self.rows);
                self.history = history;
            }
            _ => {}
        }
    }

    fn osc(&mut self, text: &[u8]) {
        let text = String::from_utf8_lossy(text);
        if let Some(t) = text.strip_prefix("0;").or_else(|| text.strip_prefix("2;")) {
            self.title = Some(t.to_string());
        }
    }

    fn csi(&mut self, command: u8, params: &[u16], private: bool) {
        let first = usize::from(params[0]);
        let n = first.max(1);
        let second = params.get(1).map_or(1, |&v| usize::from(v).max(1));
        let Cursor { x, y, .. } = self.cursor;
        if private {
            let on = command == b'h';
            if command == b'h' || command == b'l' {
                for &p in params {
                    match p {
                        7 => self.autowrap = on,
                        25 => self.cursor_visible = on,
                        47 | 1047 | 1049 => self.alternate(on),
                        _ => {}
                    }
                }
            }
            return;
        }
        match command {
            b'A' => self.goto(x, y.saturating_sub(n)),
            b'B' | b'e' => self.goto(x, y + n),
            b'C' | b'a' => self.goto(x + n, y),
            b'D' => self.goto(x.saturating_sub(n), y),
            b'E' => self.goto(0, y + n),
            b'F' => self.goto(0, y.saturating_sub(n)),
            b'G' | b'`' => self.goto(n - 1, y),
            b'd' => self.goto(x, n - 1),
            b'H' | b'f' => self.goto(second - 1, n - 1),
            b'J' => {
                let style = self.cursor.style;
                let (from, to) = match first {
                    0 => {
                        self.erase(x, self.cols);
                        (y + 1, self.rows)
                    }
                    1 => {
                        self.erase(0, x + 1);
                        (0, y)
                    }
                    3 => {
                        self.history.clear();
                        (0, 0)
                    }
                    _ => (0, self.rows),
                };
                for line in &mut self.lines[from..to] {
                    *line = blank(self.cols, style);
                }
            }
            b'K' => match first {
                0 => self.erase(x, self.cols),
                1 => self.erase(0, x + 1),
                _ => self.erase(0, self.cols),
            },
            b'X' => self.erase(x, x + n),
            b'@' => {
                for _ in 0..n.min(self.cols - x) {
                    self.lines[y].pop();
                    self.lines[y].insert(x, Cell::default());
                }
            }
            b'P' => {
                for _ in 0..n.min(self.cols - x) {
                    self.lines[y].remove(x);
                    self.lines[y].push(Cell::default());
                }
            }
            b'L' | b'M' if y >= self.top && y <= self.bottom => {
                let top = std::mem::replace(&mut self.top, y);
                // Inserting or deleting lines never adds to the history.
                let primary = self.primary.is_none() && command == b'M' && y == 0;
                let kept = primary.then(|| self.history.len());
                if command == b'L' { self.scroll_down(n) } else { self.scroll_up(n) }
                if let Some(len) = kept {
                    self.history.truncate(len);
                }
                self.top = top;
            }
            b'S' => self.scroll_up(n),
            b'T' => self.scroll_down(n),
            b'm' => self.sgr(params),
            b'r' => {
                let bottom = params.get(1).map_or(self.rows, |&v| if v == 0 { self.rows } else { usize::from(v) });
                let (top, bottom) = (n - 1, bottom.min(self.rows) - 1);
                if top < bottom {
                    (self.top, self.bottom) = (top, bottom);
                    self.goto(0, 0);
                }
            }
            b's' => self.saved = self.cursor,
            b'u' => {
                self.cursor = self.saved;
                self.goto(self.cursor.x, self.cursor.y);
            }
            b'n' if first == 6 => self.replies.extend_from_slice(format!("\x1b[{};{}R", y + 1, x + 1).as_bytes()),
            b'n' if first == 5 => self.replies.extend_from_slice(b"\x1b[0n"),
            b'c' if first == 0 => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }

    fn erase(&mut self, from: usize, to: usize) {
        let to = to.min(self.cols);
        let empty = blank(1, self.cursor.style)[0];
        self.lines[self.cursor.y][from.min(to)..to].fill(empty);
    }

    fn alternate(&mut self, on: bool) {
        match (on, self.primary.take()) {
            (true, None) => {
                let lines = std::mem::replace(&mut self.lines, vec![blank(self.cols, Style::default()); self.rows]);
                self.primary = Some((lines, self.cursor));
                self.goto(0, 0);
            }
            (false, Some((lines, cursor))) => {
                self.lines = lines;
                self.cursor = cursor;
                self.goto(cursor.x, cursor.y);
            }
            (_, primary) => self.primary = primary,
        }
        (self.top, self.bottom) = (0, self.rows - 1);
    }

    fn sgr(&mut self, params: &[u16]) {
        let mut p = params.iter().map(|&v| v.min(255) as u8);
        while let Some(v) = p.next() {
            let s = &mut self.cursor.style;
            match v {
                0 => *s = Style::default(),
                1 => s.bold = true,
                2 => s.dim = true,
                4 => s.underline = true,
                7 => s.inverse = true,
                22 => (s.bold, s.dim) = (false, false),
                24 => s.underline = false,
                27 => s.inverse = false,
                30..=37 => s.fg = Color::Index(v - 30),
                90..=97 => s.fg = Color::Index(v - 90 + 8),
                40..=47 => s.bg = Color::Index(v - 40),
                100..=107 => s.bg = Color::Index(v - 100 + 8),
                39 => s.fg = Color::Default,
                49 => s.bg = Color::Default,
                38 | 48 => {
                    let color = match p.next() {
                        Some(5) => p.next().map(Color::Index),
                        Some(2) => match (p.next(), p.next(), p.next()) {
                            (Some(r), Some(g), Some(b)) => Some(Color::Rgb(r, g, b)),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(c) = color {
                        if v == 38 { s.fg = c } else { s.bg = c }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The red, green and blue of a palette entry.
pub fn palette(i: u8) -> (u8, u8, u8) {
    const BASE: [(u8, u8, u8); 16] = [
        (0x2E, 0x33, 0x44),
        (0xF0, 0x6B, 0x6B),
        (0x5F, 0xD3, 0x8D),
        (0xF2, 0xC1, 0x4E),
        (0x6C, 0x9B, 0xFF),
        (0xC9, 0x84, 0xF2),
        (0x4F, 0xD1, 0xD9),
        (0xC8, 0xCD, 0xDA),
        (0x66, 0x6E, 0x86),
        (0xFF, 0x8E, 0x8E),
        (0x84, 0xEB, 0xAC),
        (0xFF, 0xD9, 0x7A),
        (0x94, 0xB8, 0xFF),
        (0xDD, 0xA8, 0xFF),
        (0x7E, 0xEB, 0xF0),
        (0xFF, 0xFF, 0xFF),
    ];
    match i {
        0..16 => BASE[usize::from(i)],
        16..232 => {
            let v = i - 16;
            let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
            (level(v / 36), level(v / 6 % 6), level(v % 6))
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            (g, g, g)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(s: &Screen, y: usize) -> String {
        s.view(y, 0).iter().map(|c| c.c).collect::<String>().trim_end().to_string()
    }

    fn screen(input: &str) -> Screen {
        let mut s = Screen::new(10, 4);
        s.feed(input.as_bytes());
        s
    }

    #[test]
    fn text_wraps_and_scrolls_into_history() {
        let mut s = screen("0123456789ab\r\nü\r\nx\r\ny\r\nz");
        assert_eq!([row(&s, 0), row(&s, 1), row(&s, 2), row(&s, 3)], ["ü", "x", "y", "z"]);
        assert_eq!(s.history_len(), 2);
        assert_eq!(s.view(0, 2)[0].c, '0');
        assert_eq!(s.view(2, 2)[0].c, 'ü');
        // The last column does not wrap until something follows.
        s.feed(b"\x1b[2J\x1b[H0123456789");
        assert_eq!(s.cursor(), (9, 0));
    }

    #[test]
    fn cursor_erase_and_colour() {
        let s = screen("hello\x1b[1;31m!\x1b[0m\x1b[1;3H\x1b[K\x1b[3;5Hat");
        assert_eq!(row(&s, 0), "he");
        assert_eq!(row(&s, 2), "    at");
        let s = screen("\x1b[1;38;5;200;48;2;1;2;3mc");
        let style = s.view(0, 0)[0].style;
        assert_eq!((style.bold, style.fg, style.bg), (true, Color::Index(200), Color::Rgb(1, 2, 3)));
    }

    #[test]
    fn alternate_screen_and_regions() {
        let mut s = screen("one\r\ntwo\x1b[?1049h\x1b[Hfull\x1b[?1049l");
        assert_eq!(row(&s, 0), "one");
        assert_eq!(s.cursor(), (3, 1));
        s.feed(b"\x1b[2J\x1b[H1\r\n2\r\n3\r\n4\x1b[2;3r\x1b[3;1H\n");
        assert_eq!([row(&s, 0), row(&s, 1), row(&s, 2), row(&s, 3)], ["1", "3", "", "4"]);
        s.feed(b"\x1b[r\x1b[2;1H\x1b[M");
        assert_eq!([row(&s, 1), row(&s, 2)], ["", "4"]);
    }

    #[test]
    fn titles_replies_and_broken_input() {
        let mut s = screen("\x1b]0;a title\x07\x1b[2;4H\x1b[6n\x1b[>c\x1b(B\u{1b}[999999999C\x1b[5P");
        assert_eq!(s.take_title().as_deref(), Some("a title"));
        assert_eq!(s.replies, b"\x1b[2;4R");
        s.feed(&[0xff, 0x80, 0xc3, b'x']);
    }

    #[test]
    fn resizing_keeps_the_cursor_line() {
        let mut s = screen("a\r\nb\r\nc\r\nd");
        s.resize(20, 2);
        assert_eq!([row(&s, 0), row(&s, 1)], ["c", "d"]);
        s.resize(20, 4);
        assert_eq!([row(&s, 0), row(&s, 3)], ["a", "d"]);
    }
}
