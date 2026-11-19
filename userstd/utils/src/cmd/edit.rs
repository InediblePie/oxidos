//! `edit [FILE]`: a small full-screen text editor (also: `nano`, `vi` print a hint).
//!
//! Arrows, Home/End, PgUp/PgDn move; typing inserts; Backspace/Delete remove. Ctrl-S saves,
//! Ctrl-Q quits (twice if there are unsaved changes), Ctrl-F finds (again: next match),
//! Ctrl-G goes to a line, Ctrl-K cuts the line, Ctrl-U pastes it, Ctrl-A/E start/end of line.
use lineedit::Key;
use std::io::Write;
use utils::{Term, out};

const TAB: usize = 4;

struct Editor {
    path: Option<String>,
    lines: Vec<Vec<char>>,
    /// Cursor (line, character index), and the column the cursor wants on vertical moves.
    y: usize,
    x: usize,
    want_col: usize,
    top: usize,
    left: usize,
    dirty: bool,
    quit_armed: bool,
    message: String,
    cut: Vec<Vec<char>>,
    search: String,
}

/// Screen column of character index `x` in `line` (tabs expand).
fn col_of(line: &[char], x: usize) -> usize {
    line[..x.min(line.len())].iter().fold(0, |c, &ch| if ch == '\t' { c + TAB - c % TAB } else { c + 1 })
}

fn index_of(line: &[char], col: usize) -> usize {
    let mut c = 0;
    for (i, &ch) in line.iter().enumerate() {
        let w = if ch == '\t' { TAB - c % TAB } else { 1 };
        if c + w > col {
            return i;
        }
        c += w;
    }
    line.len()
}

impl Editor {
    fn load(path: Option<String>) -> Editor {
        let mut message = String::from("Ctrl-S save  Ctrl-Q quit  Ctrl-F find  Ctrl-G go to line  Ctrl-K cut  Ctrl-U paste");
        let lines: Vec<Vec<char>> = match &path {
            Some(p) => match std::fs::read(p) {
                Ok(d) => {
                    let t = String::from_utf8_lossy(&d);
                    let mut v: Vec<Vec<char>> = t.split('\n').map(|l| l.trim_end_matches('\r').chars().collect()).collect();
                    if v.len() > 1 && v.last().is_some_and(|l| l.is_empty()) {
                        v.pop();
                    }
                    v
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    message = format!("new file {p}");
                    vec![Vec::new()]
                }
                Err(e) => utils::fail("edit", &format!("{p}: {}", utils::msg(&e))),
            },
            None => vec![Vec::new()],
        };
        Editor { path, lines, y: 0, x: 0, want_col: 0, top: 0, left: 0, dirty: false, quit_armed: false, message, cut: Vec::new(), search: String::new() }
    }

    fn save(&mut self, term: &mut Term) {
        if self.path.is_none() {
            let (cols, rows) = term.size();
            match ask(term, cols, rows, "Save as: ") {
                Some(p) if !p.is_empty() => self.path = Some(p),
                _ => {
                    self.message = "not saved".into();
                    return;
                }
            }
        }
        let path = self.path.clone().unwrap();
        let mut text = String::new();
        for l in &self.lines {
            text.extend(l);
            text.push('\n');
        }
        let r = std::fs::File::create(&path).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()));
        match r {
            Ok(()) => {
                self.dirty = false;
                self.message = format!("wrote {} lines to {path}", self.lines.len());
            }
            Err(e) => self.message = format!("cannot save {path}: {}", utils::msg(&e)),
        }
    }

    fn scroll(&mut self, cols: usize, rows: usize) {
        let body = rows - 2;
        if self.y < self.top {
            self.top = self.y;
        } else if self.y >= self.top + body {
            self.top = self.y + 1 - body;
        }
        let gutter = self.gutter();
        let col = col_of(&self.lines[self.y], self.x);
        let width = cols - gutter;
        if col < self.left {
            self.left = col;
        } else if col >= self.left + width - 1 {
            self.left = col + 2 - width;
        }
    }

    fn gutter(&self) -> usize {
        self.lines.len().to_string().len() + 1
    }

    fn draw(&self, cols: usize, rows: usize) {
        let body = rows - 2;
        let gutter = self.gutter();
        let width = cols - gutter;
        let mut s = String::from("\x1b[?25l\x1b[H");
        let name = self.path.as_deref().unwrap_or("(new file)");
        let title = format!(" edit: {name}{}", if self.dirty { " (modified)" } else { "" });
        let pos = format!("line {}/{}, col {} ", self.y + 1, self.lines.len(), col_of(&self.lines[self.y], self.x) + 1);
        let pad = cols.saturating_sub(title.chars().count() + pos.len());
        s.push_str(&format!("\x1b[7m{}{}{}\x1b[0m\r\n", utils::clip_line(&title, 0, cols, TAB), " ".repeat(pad), if pad > 0 { pos.as_str() } else { "" }));
        for i in 0..body {
            let n = self.top + i;
            match self.lines.get(n) {
                Some(l) => {
                    let text: String = l.iter().collect();
                    s.push_str(&format!("\x1b[2m{:>w$}\x1b[22m ", n + 1, w = gutter - 1));
                    s.push_str(&utils::clip_line(&text, self.left, width, TAB));
                }
                None => s.push_str("\x1b[2m~\x1b[22m"),
            }
            s.push_str("\x1b[K\r\n");
        }
        s.push_str(&format!("\x1b[1m{}\x1b[0m\x1b[K", utils::clip_line(&self.message, 0, cols - 1, TAB)));
        let cy = self.y - self.top + 2;
        let cx = gutter + col_of(&self.lines[self.y], self.x) - self.left + 1;
        s.push_str(&format!("\x1b[{cy};{cx}H\x1b[?25h"));
        out(s.as_bytes());
    }

    fn find(&mut self) -> bool {
        if self.search.is_empty() {
            return false;
        }
        let q: Vec<char> = self.search.chars().collect();
        let n = self.lines.len();
        for step in 0..=n {
            let y = (self.y + step) % n;
            let start = if step == 0 { self.x + 1 } else { 0 };
            let line = &self.lines[y];
            if let Some(i) = (start..=line.len().saturating_sub(q.len())).find(|&i| line[i..].starts_with(&q)) {
                self.y = y;
                self.x = i;
                return true;
            }
        }
        false
    }

    fn key(&mut self, k: Key, term: &mut Term, rows: usize) -> bool {
        if k != Key::Ctrl('q') {
            self.quit_armed = false;
        }
        let body = rows - 2;
        let len = self.lines[self.y].len();
        let mut vertical = false;
        match k {
            Key::Ctrl('q') => {
                if !self.dirty || self.quit_armed {
                    return false;
                }
                self.quit_armed = true;
                self.message = "unsaved changes: Ctrl-Q again to quit without saving, Ctrl-S to save".into();
            }
            Key::Ctrl('s') => self.save(term),
            Key::Left if self.x > 0 => self.x -= 1,
            Key::Left if self.y > 0 => {
                self.y -= 1;
                self.x = self.lines[self.y].len();
            }
            Key::Right if self.x < len => self.x += 1,
            Key::Right if self.y + 1 < self.lines.len() => {
                self.y += 1;
                self.x = 0;
            }
            Key::Up if self.y > 0 => {
                self.y -= 1;
                vertical = true;
            }
            Key::Down if self.y + 1 < self.lines.len() => {
                self.y += 1;
                vertical = true;
            }
            Key::PageUp => {
                self.y = self.y.saturating_sub(body);
                self.top = self.top.saturating_sub(body);
                vertical = true;
            }
            Key::PageDown => {
                self.y = (self.y + body).min(self.lines.len() - 1);
                self.top += body;
                vertical = true;
            }
            Key::Home | Key::Ctrl('a') => self.x = 0,
            Key::End | Key::Ctrl('e') => self.x = len,
            Key::WordLeft => self.x = self.lines[self.y][..self.x].iter().rposition(|c| c.is_whitespace()).unwrap_or(0),
            Key::WordRight => self.x = self.lines[self.y][self.x..].iter().position(|c| c.is_whitespace()).map_or(len, |i| (self.x + i + 1).min(len)),
            Key::Enter => {
                let rest = self.lines[self.y].split_off(self.x);
                // Keep the indentation of the line.
                let indent: Vec<char> = self.lines[self.y].iter().take_while(|c| **c == ' ' || **c == '\t').copied().collect();
                let mut new = indent.clone();
                new.extend(rest);
                self.lines.insert(self.y + 1, new);
                self.y += 1;
                self.x = indent.len();
                self.dirty = true;
            }
            Key::Backspace if self.x > 0 => {
                self.x -= 1;
                self.lines[self.y].remove(self.x);
                self.dirty = true;
            }
            Key::Backspace if self.y > 0 => {
                let line = self.lines.remove(self.y);
                self.y -= 1;
                self.x = self.lines[self.y].len();
                self.lines[self.y].extend(line);
                self.dirty = true;
            }
            Key::Delete if self.x < len => {
                self.lines[self.y].remove(self.x);
                self.dirty = true;
            }
            Key::Delete if self.y + 1 < self.lines.len() => {
                let next = self.lines.remove(self.y + 1);
                self.lines[self.y].extend(next);
                self.dirty = true;
            }
            Key::Ctrl('k') => {
                if self.lines.len() > 1 {
                    self.cut = vec![self.lines.remove(self.y)];
                    self.y = self.y.min(self.lines.len() - 1);
                } else {
                    self.cut = vec![std::mem::take(&mut self.lines[0])];
                }
                self.x = 0;
                self.dirty = true;
            }
            Key::Ctrl('u') if !self.cut.is_empty() => {
                for (i, l) in self.cut.clone().into_iter().enumerate() {
                    self.lines.insert(self.y + i, l);
                }
                self.dirty = true;
            }
            Key::Ctrl('f') => {
                let (cols, rows) = term.size();
                let label = format!("Find [{}]: ", self.search);
                if let Some(q) = ask(term, cols, rows, &label) {
                    if !q.is_empty() {
                        self.search = q;
                    }
                    if !self.find() {
                        self.message = format!("not found: {}", self.search);
                    }
                }
            }
            Key::Ctrl('g') => {
                let (cols, rows) = term.size();
                if let Some(n) = ask(term, cols, rows, "Go to line: ").and_then(|s| s.trim().parse::<usize>().ok()) {
                    self.y = n.clamp(1, self.lines.len()) - 1;
                    self.x = 0;
                }
            }
            Key::Tab => {
                self.lines[self.y].insert(self.x, '\t');
                self.x += 1;
                self.dirty = true;
            }
            Key::Char(c) => {
                self.lines[self.y].insert(self.x, c);
                self.x += 1;
                self.dirty = true;
            }
            _ => {}
        }
        if vertical {
            self.x = index_of(&self.lines[self.y], self.want_col);
        } else {
            self.want_col = col_of(&self.lines[self.y], self.x);
        }
        true
    }
}

/// Read a line of text on the bottom row.
fn ask(term: &mut Term, cols: usize, rows: usize, label: &str) -> Option<String> {
    let mut text = String::new();
    loop {
        out(format!("\x1b[{rows};1H\x1b[1m{label}\x1b[0m{}\x1b[K", utils::clip_line(&text, 0, cols.saturating_sub(label.len() + 1), TAB)).as_bytes());
        match term.key()? {
            Key::Enter => return Some(text),
            Key::Esc | Key::Ctrl('c') | Key::Ctrl('g') | Key::Ctrl('q') => return None,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) => text.push(c),
            _ => {}
        }
    }
}

pub fn main() {
    let path = std::env::args().nth(1);
    let Some(mut term) = Term::open() else { utils::fail("edit", "needs a terminal") };
    let mut ed = Editor::load(path);
    out(b"\x1b[2J");
    loop {
        let (cols, rows) = term.size();
        ed.scroll(cols, rows);
        ed.draw(cols, rows);
        let Some(k) = term.key() else { break };
        if !ed.message.is_empty() && !ed.quit_armed {
            ed.message.clear();
        }
        if !ed.key(k, &mut term, rows) {
            break;
        }
    }
    out(b"\x1b[0m\x1b[H\x1b[2J");
}
