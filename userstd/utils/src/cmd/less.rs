//! `less [FILE...]` (also `more`): show text a screen at a time.
//!
//! Keys: Space / PgDn / f  next screen, b / PgUp  previous, Enter / j / Down  one line,
//! k / Up  back one line, g / Home  top, G / End  bottom, /TEXT  search, n / N  next / previous
//! match, q  quit. Not on a terminal it just copies its input.
use lineedit::Key;
use utils::{Term, clip_line, out};

struct Pager {
    lines: Vec<String>,
    top: usize,
    left: usize,
    search: Option<String>,
    message: String,
    name: String,
}

impl Pager {
    fn draw(&self, cols: usize, rows: usize) {
        let body = rows - 1;
        let mut s = String::from("\x1b[H");
        for i in 0..body {
            match self.lines.get(self.top + i) {
                Some(l) => {
                    let shown = clip_line(l, self.left, cols, 8);
                    match &self.search {
                        Some(q) if !q.is_empty() => s.push_str(&shown.replace(q.as_str(), &format!("\x1b[7m{q}\x1b[27m"))),
                        _ => s.push_str(&shown),
                    }
                }
                None => s.push_str("\x1b[2m~\x1b[22m"),
            }
            s.push_str("\x1b[K\r\n");
        }
        let end = (self.top + body).min(self.lines.len());
        let pct = if self.lines.is_empty() { 100 } else { end * 100 / self.lines.len() };
        let status = if self.message.is_empty() {
            format!("{} lines {}-{} of {} ({pct}%)  q quits, / searches", self.name, self.top + 1, end, self.lines.len())
        } else {
            self.message.clone()
        };
        s.push_str(&format!("\x1b[7m{}\x1b[0m\x1b[K", clip_line(&status, 0, cols - 1, 8)));
        out(s.as_bytes());
    }

    fn find(&mut self, forward: bool, from: usize) -> bool {
        let Some(q) = self.search.clone().filter(|q| !q.is_empty()) else { return false };
        let hit = if forward { (from..self.lines.len()).find(|&i| self.lines[i].contains(&q)) } else { (0..from.min(self.lines.len())).rev().find(|&i| self.lines[i].contains(&q)) };
        match hit {
            Some(i) => {
                self.top = i;
                true
            }
            None => {
                self.message = format!("not found: {q}");
                false
            }
        }
    }
}

/// Read a line of text on the status row (for `/`).
fn prompt(term: &mut Term, cols: usize, rows: usize, label: &str) -> Option<String> {
    let mut text = String::new();
    loop {
        out(format!("\x1b[{rows};1H{label}{text}\x1b[K").as_bytes());
        match term.key()? {
            Key::Enter => return Some(text),
            Key::Esc | Key::Ctrl('c') | Key::Ctrl('g') => return None,
            Key::Backspace => {
                text.pop();
            }
            Key::Char(c) if text.chars().count() + label.len() + 1 < cols => text.push(c),
            _ => {}
        }
    }
}

pub fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let (data, ok) = utils::read_inputs("less", &files);
    use std::io::IsTerminal;
    let term = std::io::stdout().is_terminal().then(Term::open).flatten();
    let Some(mut term) = term else {
        out(&data);
        std::process::exit(!ok as i32);
    };
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let (_, rows) = term.size();
    // Short input fits on the screen: no need to page (like `less -F`).
    if lines.len() < rows {
        drop(term);
        out(&data);
        std::process::exit(!ok as i32);
    }
    let name = if files.len() == 1 { files[0].clone() } else { "(input)".into() };
    let mut p = Pager { lines, top: 0, left: 0, search: None, message: String::new(), name };
    out(b"\x1b[?25l\x1b[2J");
    loop {
        let (cols, rows) = term.size();
        let body = rows - 1;
        let max_top = p.lines.len().saturating_sub(body);
        p.top = p.top.min(max_top);
        p.draw(cols, rows);
        p.message.clear();
        let Some(k) = term.key() else { break };
        match k {
            Key::Char('q') | Key::Char('Q') | Key::Ctrl('c') | Key::Esc => break,
            Key::Char(' ') | Key::PageDown | Key::Char('f') | Key::Ctrl('f') | Key::Ctrl('v') => p.top += body,
            Key::Char('b') | Key::PageUp | Key::Ctrl('b') | Key::Alt('v') => p.top = p.top.saturating_sub(body),
            Key::Enter | Key::Char('j') | Key::Down | Key::Ctrl('n') | Key::Ctrl('e') => p.top += 1,
            Key::Char('k') | Key::Up | Key::Ctrl('p') | Key::Ctrl('y') => p.top = p.top.saturating_sub(1),
            Key::Char('d') | Key::Ctrl('d') => p.top += body / 2,
            Key::Char('u') | Key::Ctrl('u') => p.top = p.top.saturating_sub(body / 2),
            Key::Char('g') | Key::Home | Key::Char('<') => p.top = 0,
            Key::Char('G') | Key::End | Key::Char('>') => p.top = max_top,
            Key::Right => p.left += cols / 2,
            Key::Left => p.left = p.left.saturating_sub(cols / 2),
            Key::Char('/') => {
                if let Some(q) = prompt(&mut term, cols, rows, "/") {
                    p.search = Some(q);
                    let from = p.top + 1;
                    p.find(true, from);
                }
            }
            Key::Char('n') => {
                let from = p.top + 1;
                p.find(true, from);
            }
            Key::Char('N') => {
                let from = p.top;
                p.find(false, from);
            }
            Key::Char('h') => p.message = "Space/b page, j/k line, g/G top/bottom, /text search, n/N next/previous, q quit".into(),
            _ => {}
        }
    }
    let (_, rows) = term.size();
    out(format!("\x1b[{rows};1H\x1b[K\x1b[?25h").as_bytes());
}
