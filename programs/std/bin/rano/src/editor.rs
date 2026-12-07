//! The editor: text, cursor, commands, undo, and how it is drawn with ruit.

use crate::syntax::{Kind, Language, LexState};
use ruit::{Align, Color, Constraint::*, Frame, Input, InputEvent, Key, KeyHints, Line, Paragraph, Rect, Span, Style};
use std::io::Write;

const TAB: usize = 4;
const UNDO_LIMIT: usize = 200;
/// Characters kept in undo snapshots in total (about 4 bytes each).
const UNDO_CHARS: usize = 4 << 20;

type Text = Vec<Vec<char>>;

/// Screen column where character `x` of `line` starts (tabs expand to the next stop).
pub fn col_of(line: &[char], x: usize) -> usize {
    line[..x.min(line.len())].iter().fold(0, |c, &ch| if ch == '\t' { c + TAB - c % TAB } else { c + 1 })
}

/// Character index whose cell contains screen column `col`.
pub fn index_of(line: &[char], col: usize) -> usize {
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

#[derive(Clone)]
struct Snapshot {
    lines: Text,
    y: usize,
    x: usize,
    dirty: bool,
}

impl Snapshot {
    fn chars(&self) -> usize {
        self.lines.iter().map(|l| l.len() + 1).sum()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Insert,
    Delete,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    /// Ask for a file name and write; `quit` leaves the editor afterwards.
    WriteOut { quit: bool },
    Find,
    GoTo,
    /// "Save modified buffer?" (answered with a single key).
    ConfirmExit,
}

struct Prompt {
    kind: PromptKind,
    input: Input,
}

/// Look and feel: colours per token kind.
fn kind_style(k: Kind) -> Style {
    let s = Style::new();
    match k {
        Kind::Normal => s,
        Kind::Keyword => s.fg(Color::LightMagenta),
        Kind::Type => s.fg(Color::Cyan),
        Kind::Function => s.fg(Color::LightBlue),
        Kind::Macro => s.fg(Color::LightBlue).bold(),
        Kind::String | Kind::Char => s.fg(Color::Green),
        Kind::Number | Kind::Constant => s.fg(Color::Yellow),
        Kind::Comment | Kind::DocComment => s.fg(Color::DarkGray),
        Kind::Lifetime => s.fg(Color::LightYellow),
        Kind::Attribute => s.fg(Color::LightCyan),
    }
}

pub struct Editor {
    path: Option<String>,
    lines: Text,
    /// Cursor line and character index; `want_col` is the screen column vertical moves keep.
    y: usize,
    x: usize,
    want_col: usize,
    top: usize,
    left: usize,
    dirty: bool,
    message: String,
    cut: Text,
    cut_chain: bool,
    search: String,
    /// The last search hit: line, first character, length (drawn in reverse video).
    hit: Option<(usize, usize, usize)>,
    lang: Language,
    highlight: bool,
    numbers: bool,
    /// `states[i]` is the lexer state at the start of line `i`, valid for `i < valid`.
    states: Vec<LexState>,
    valid: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last_edit: Option<(EditKind, usize)>,
    prompt: Option<Prompt>,
    body_h: usize,
}

impl Editor {
    /// Open `path` (a missing file starts a new one) or an empty buffer.
    pub fn open(path: Option<String>) -> std::io::Result<Editor> {
        let mut message = String::new();
        let lines = match &path {
            Some(p) => match std::fs::read(p) {
                Ok(d) => parse_text(&String::from_utf8_lossy(&d)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    message = "[ New file ]".into();
                    vec![Vec::new()]
                }
                Err(e) => return Err(e),
            },
            None => vec![Vec::new()],
        };
        let mut ed = Editor::new(path, lines);
        ed.message = message;
        Ok(ed)
    }

    pub fn new(path: Option<String>, lines: Text) -> Editor {
        let lang = path.as_deref().map_or(Language::Plain, Language::from_path);
        Editor {
            path,
            lines,
            y: 0,
            x: 0,
            want_col: 0,
            top: 0,
            left: 0,
            dirty: false,
            message: String::new(),
            cut: Vec::new(),
            cut_chain: false,
            search: String::new(),
            hit: None,
            lang,
            highlight: true,
            numbers: false,
            states: vec![LexState::Normal],
            valid: 1,
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: None,
            prompt: None,
            body_h: 20,
        }
    }

    pub fn set_numbers(&mut self, on: bool) {
        self.numbers = on;
    }

    pub fn set_highlight(&mut self, on: bool) {
        self.highlight = on;
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        for l in &self.lines {
            s.extend(l);
            s.push('\n');
        }
        if self.lines.len() == 1 && self.lines[0].is_empty() {
            s.clear();
        }
        s
    }

    #[cfg(test)]
    pub fn cursor(&self) -> (usize, usize) {
        (self.y, self.x)
    }

    #[cfg(test)]
    pub fn message(&self) -> &str {
        &self.message
    }

    // ---- bookkeeping --------------------------------------------------------------------

    /// Text changed from line `y` down: mark dirty and forget the lexer states below it.
    fn changed(&mut self, y: usize) {
        self.dirty = true;
        self.valid = self.valid.min(y + 1).max(1);
    }

    fn ensure_states(&mut self, upto: usize) {
        let mut kinds = Vec::new();
        while self.valid <= upto && self.valid <= self.lines.len() {
            let i = self.valid - 1;
            let mut st = self.states[i];
            self.lang.highlight_line(&self.lines[i], &mut st, &mut kinds);
            self.states.truncate(self.valid);
            self.states.push(st);
            self.valid += 1;
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { lines: self.lines.clone(), y: self.y, x: self.x, dirty: self.dirty }
    }

    /// Remember the text for undo before a change (typing on one line is one step).
    fn begin_edit(&mut self, kind: EditKind) {
        if kind != EditKind::Other && self.last_edit == Some((kind, self.y)) {
            return;
        }
        self.last_edit = Some((kind, self.y));
        let snap = self.snapshot();
        self.undo.push(snap);
        self.redo.clear();
        let mut total: usize = self.undo.iter().map(Snapshot::chars).sum();
        while self.undo.len() > UNDO_LIMIT || (total > UNDO_CHARS && self.undo.len() > 1) {
            total -= self.undo.remove(0).chars();
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.lines = s.lines;
        self.y = s.y.min(self.lines.len() - 1);
        self.x = s.x.min(self.lines[self.y].len());
        self.dirty = true;
        self.valid = 1;
        self.last_edit = None;
        self.want_col = col_of(&self.lines[self.y], self.x);
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            Some(s) => {
                let now = self.snapshot();
                self.redo.push(now);
                let was_dirty = s.dirty;
                self.restore(s);
                self.dirty = was_dirty;
                self.message = "[ Undid the last change ]".into();
            }
            None => self.message = "[ Nothing to undo ]".into(),
        }
    }

    fn redo(&mut self) {
        match self.redo.pop() {
            Some(s) => {
                let now = self.snapshot();
                self.undo.push(now);
                self.restore(s);
                self.message = "[ Redid the change ]".into();
            }
            None => self.message = "[ Nothing to redo ]".into(),
        }
    }

    // ---- files --------------------------------------------------------------------------

    /// Write the text to `path`; on success it becomes the file name.
    fn save_to(&mut self, path: &str) -> bool {
        let text = self.text();
        let r = std::fs::File::create(path).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()));
        match r {
            Ok(()) => {
                if self.path.as_deref() != Some(path) {
                    self.path = Some(path.to_string());
                    self.lang = Language::from_path(path);
                    self.valid = 1;
                }
                self.dirty = false;
                let n = self.lines.len();
                self.message = format!("[ Wrote {n} line{} ]", if n == 1 { "" } else { "s" });
                true
            }
            Err(e) => {
                self.message = format!("[ Error writing {path}: {e} ]");
                false
            }
        }
    }

    fn write_out_prompt(&mut self, quit: bool) {
        let input = Input::new("File Name to Write: ").with_text(self.path.as_deref().unwrap_or(""));
        self.prompt = Some(Prompt { kind: PromptKind::WriteOut { quit }, input });
    }

    // ---- keys ---------------------------------------------------------------------------

    /// Handle one key. Returns `false` when the editor should exit.
    pub fn handle_key(&mut self, key: Key) -> bool {
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        self.hit = None;
        self.message.clear();
        let chained_cut = key == Key::Ctrl('k');
        if !matches!(key, Key::Char(_) | Key::Backspace | Key::Delete | Key::Tab) {
            self.last_edit = None;
        }
        let len = self.lines[self.y].len();
        let mut vertical = false;
        match key {
            Key::Ctrl('x') => {
                if !self.dirty {
                    return false;
                }
                self.prompt = Some(Prompt { kind: PromptKind::ConfirmExit, input: Input::new("") });
            }
            Key::Ctrl('o') => self.write_out_prompt(false),
            Key::Ctrl('w') => {
                let label = if self.search.is_empty() { "Search: ".to_string() } else { format!("Search [{}]: ", self.search) };
                self.prompt = Some(Prompt { kind: PromptKind::Find, input: Input::new(label) });
            }
            Key::Ctrl('g') => self.prompt = Some(Prompt { kind: PromptKind::GoTo, input: Input::new("Go to line[,column]: ") }),
            Key::Ctrl('c') => {
                let total: usize = self.lines.iter().map(|l| l.len() + 1).sum();
                self.message = format!(
                    "[ line {}/{} ({}%), col {}/{}, char {}/{} ]",
                    self.y + 1,
                    self.lines.len(),
                    (self.y + 1) * 100 / self.lines.len(),
                    col_of(&self.lines[self.y], self.x) + 1,
                    col_of(&self.lines[self.y], len) + 1,
                    self.lines[..self.y].iter().map(|l| l.len() + 1).sum::<usize>() + self.x + 1,
                    total
                );
            }
            Key::Ctrl('t') => {
                self.highlight = !self.highlight;
                self.message = match (self.highlight, self.lang) {
                    (true, Language::Plain) => "[ Syntax highlighting on (no syntax for this file type) ]".into(),
                    (true, l) => format!("[ Syntax highlighting on: {} ]", l.name()),
                    (false, _) => "[ Syntax highlighting off ]".into(),
                };
            }
            Key::Ctrl('l') => {
                self.numbers = !self.numbers;
                self.message = format!("[ Line numbers {} ]", if self.numbers { "on" } else { "off" });
            }
            Key::Ctrl('z') => self.undo(),
            Key::Alt('u') => self.undo(),
            Key::Alt('e') => self.redo(),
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
            Key::PageUp | Key::Ctrl('y') => {
                self.y = self.y.saturating_sub(self.body_h);
                self.top = self.top.saturating_sub(self.body_h);
                vertical = true;
            }
            Key::PageDown | Key::Ctrl('v') => {
                self.y = (self.y + self.body_h).min(self.lines.len() - 1);
                self.top += self.body_h;
                vertical = true;
            }
            Key::Home | Key::Ctrl('a') => self.x = 0,
            Key::End | Key::Ctrl('e') => self.x = len,
            Key::WordLeft => {
                let l = &self.lines[self.y];
                let mut i = self.x;
                while i > 0 && l[i - 1].is_whitespace() {
                    i -= 1;
                }
                while i > 0 && !l[i - 1].is_whitespace() {
                    i -= 1;
                }
                self.x = i;
            }
            Key::WordRight => {
                let l = &self.lines[self.y];
                let mut i = self.x;
                while i < len && !l[i].is_whitespace() {
                    i += 1;
                }
                while i < len && l[i].is_whitespace() {
                    i += 1;
                }
                self.x = i;
            }
            Key::Enter => {
                self.begin_edit(EditKind::Other);
                let rest = self.lines[self.y].split_off(self.x);
                let mut indent: Vec<char> = self.lines[self.y].iter().take_while(|c| **c == ' ' || **c == '\t').copied().collect();
                if self.lang == Language::Rust && self.lines[self.y].iter().rev().find(|c| !c.is_whitespace()) == Some(&'{') {
                    if indent.contains(&'\t') { indent.push('\t') } else { indent.extend([' '; TAB]) }
                }
                let mut new = indent.clone();
                new.extend(rest);
                self.lines.insert(self.y + 1, new);
                self.changed(self.y);
                self.y += 1;
                self.x = indent.len();
            }
            Key::Backspace if self.x > 0 => {
                self.begin_edit(EditKind::Delete);
                self.x -= 1;
                self.lines[self.y].remove(self.x);
                self.changed(self.y);
            }
            Key::Backspace if self.y > 0 => {
                self.begin_edit(EditKind::Other);
                let line = self.lines.remove(self.y);
                self.y -= 1;
                self.x = self.lines[self.y].len();
                self.lines[self.y].extend(line);
                self.changed(self.y);
            }
            Key::Delete if self.x < len => {
                self.begin_edit(EditKind::Delete);
                self.lines[self.y].remove(self.x);
                self.changed(self.y);
            }
            Key::Delete if self.y + 1 < self.lines.len() => {
                self.begin_edit(EditKind::Other);
                let next = self.lines.remove(self.y + 1);
                self.lines[self.y].extend(next);
                self.changed(self.y);
            }
            Key::Ctrl('k') => {
                self.begin_edit(EditKind::Other);
                if !self.cut_chain {
                    self.cut.clear();
                }
                if self.lines.len() > 1 {
                    self.cut.push(self.lines.remove(self.y));
                    self.y = self.y.min(self.lines.len() - 1);
                } else {
                    self.cut.push(std::mem::take(&mut self.lines[0]));
                }
                self.x = 0;
                self.changed(self.y.saturating_sub(1));
            }
            Key::Ctrl('u') if self.cut.is_empty() => self.message = "[ Cutbuffer is empty ]".into(),
            Key::Ctrl('u') => {
                self.begin_edit(EditKind::Other);
                let n = self.cut.len();
                for (i, l) in self.cut.clone().into_iter().enumerate() {
                    self.lines.insert(self.y + i, l);
                }
                self.changed(self.y);
                self.y += n;
                self.x = self.x.min(self.lines[self.y].len());
            }
            Key::Tab => {
                self.begin_edit(EditKind::Insert);
                if self.lang == Language::Rust {
                    let n = TAB - col_of(&self.lines[self.y], self.x) % TAB;
                    for _ in 0..n {
                        self.lines[self.y].insert(self.x, ' ');
                        self.x += 1;
                    }
                } else {
                    self.lines[self.y].insert(self.x, '\t');
                    self.x += 1;
                }
                self.changed(self.y);
            }
            Key::Char(c) if !c.is_control() => {
                self.begin_edit(EditKind::Insert);
                self.lines[self.y].insert(self.x, c);
                self.x += 1;
                self.changed(self.y);
            }
            _ => {}
        }
        self.cut_chain = chained_cut;
        let len = self.lines[self.y].len();
        self.x = self.x.min(len);
        if vertical {
            self.x = index_of(&self.lines[self.y], self.want_col);
        } else {
            self.want_col = col_of(&self.lines[self.y], self.x);
        }
        true
    }

    fn prompt_key(&mut self, key: Key) -> bool {
        let Some(mut p) = self.prompt.take() else { return true };
        if p.kind == PromptKind::ConfirmExit {
            match key {
                Key::Char('y') | Key::Char('Y') => match self.path.clone() {
                    Some(path) => return !self.save_to(&path),
                    None => self.write_out_prompt(true),
                },
                Key::Char('n') | Key::Char('N') => return false,
                Key::Ctrl('c') | Key::Esc => self.message = "[ Cancelled ]".into(),
                _ => self.prompt = Some(p),
            }
            return true;
        }
        match p.input.handle_key(key) {
            InputEvent::None => self.prompt = Some(p),
            InputEvent::Cancel => self.message = "[ Cancelled ]".into(),
            InputEvent::Submit => return self.submit(p.kind, p.input.text()),
        }
        true
    }

    fn submit(&mut self, kind: PromptKind, text: String) -> bool {
        match kind {
            PromptKind::WriteOut { quit } => {
                let name = text.trim();
                if name.is_empty() {
                    self.message = "[ Cancelled ]".into();
                } else if self.save_to(name) && quit {
                    return false;
                }
            }
            PromptKind::Find => {
                if !text.is_empty() {
                    self.search = text;
                }
                self.find_next();
            }
            PromptKind::GoTo => {
                let mut parts = text.split(',');
                let line = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
                let col = parts.next().and_then(|s| s.trim().parse::<usize>().ok());
                match line {
                    Some(n) => {
                        self.y = n.clamp(1, self.lines.len()) - 1;
                        self.x = col.map_or(0, |c| index_of(&self.lines[self.y], c.max(1) - 1));
                        self.want_col = col_of(&self.lines[self.y], self.x);
                    }
                    None => self.message = "[ Not a line number ]".into(),
                }
            }
            PromptKind::ConfirmExit => {}
        }
        true
    }

    /// Move to the next match of the search text after the cursor (wrapping round).
    fn find_next(&mut self) {
        if self.search.is_empty() {
            self.message = "[ No search text ]".into();
            return;
        }
        let q: Vec<char> = self.search.chars().collect();
        let n = self.lines.len();
        for step in 0..=n {
            let y = (self.y + step) % n;
            let line = &self.lines[y];
            let start = if step == 0 { self.x + 1 } else { 0 };
            let end = if step == n { self.x } else { usize::MAX };
            let last = line.len().saturating_sub(q.len());
            let found = (start..=last).filter(|&i| i <= end && i + q.len() <= line.len()).find(|&i| line[i..i + q.len()].iter().zip(&q).all(|(a, b)| a.to_lowercase().eq(b.to_lowercase())));
            if let Some(i) = found {
                if step > 0 && y <= self.y {
                    self.message = "[ Search Wrapped ]".into();
                }
                self.y = y;
                self.x = i;
                self.want_col = col_of(&self.lines[y], i);
                self.hit = Some((y, i, q.len()));
                return;
            }
        }
        self.message = format!("[ \"{}\" not found ]", self.search);
    }

    // ---- drawing ------------------------------------------------------------------------

    pub fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let hints_h = if area.height >= 9 { 2 } else { 0 };
        let status_h = if area.height >= 4 { 1 } else { 0 };
        let parts = area.rows(&[Length(1), Fill(1), Length(status_h), Length(hints_h)]);
        let (title, body, status, hints) = (parts[0], parts[1], parts[2], parts[3]);

        self.draw_title(f, title);
        self.draw_body(f, body);
        match &self.prompt {
            Some(Prompt { kind: PromptKind::ConfirmExit, .. }) => {
                f.render(Paragraph::new("Save modified buffer?  (Y)es  (N)o  (^C) Cancel").style(Style::new().bold()), status);
            }
            Some(p) => {
                f.render(&p.input, status);
                let (cx, cy) = p.input.cursor_position(status);
                f.set_cursor(cx, cy);
            }
            None if !self.message.is_empty() => {
                let text = Line::from(Span::styled(self.message.clone(), Style::new().reverse()));
                f.render(Paragraph::new(text).align(Align::Center), status);
            }
            None => {}
        }
        f.render(
            KeyHints::new(&[
                ("^O", "Save"),
                ("^W", "Find"),
                ("^K", "Cut"),
                ("^G", "Go To"),
                ("^T", "Syntax"),
                ("^X", "Exit"),
                ("^U", "Paste"),
                ("^Z", "Undo"),
                ("M-E", "Redo"),
                ("^L", "Numbers"),
                ("^A", "Home"),
                ("^E", "End"),
            ]),
            hints,
        );
    }

    fn draw_title(&self, f: &mut Frame, area: Rect) {
        let rev = Style::new().reverse();
        f.buffer_mut().fill(area, ' ', rev);
        let name = self.path.as_deref().unwrap_or("New Buffer");
        let left = format!(" rano  {name}{}", if self.dirty { "  [Modified]" } else { "" });
        let lang = if self.highlight && self.lang != Language::Plain { format!("{}  ", self.lang.name()) } else { String::new() };
        let right = format!("{lang}{}:{} ", self.y + 1, col_of(&self.lines[self.y], self.x) + 1);
        f.render(Paragraph::new(right).align(Align::Right).style(rev), area);
        let room = area.width.saturating_sub(right_len(&lang, self.y, self.x, &self.lines) + 1);
        f.render(Paragraph::new(left).style(rev), Rect::new(area.x, area.y, room, 1));
    }

    fn draw_body(&mut self, f: &mut Frame, body: Rect) {
        if body.is_empty() {
            return;
        }
        let h = body.height as usize;
        self.body_h = h.max(1);
        let gutter = if self.numbers { self.lines.len().to_string().len() + 1 } else { 0 };
        let text_w = (body.width as usize).saturating_sub(gutter).max(1);

        // Keep the cursor on screen.
        if self.y < self.top {
            self.top = self.y;
        } else if self.y >= self.top + h {
            self.top = self.y + 1 - h;
        }
        self.top = self.top.min(self.lines.len() - 1);
        let col = col_of(&self.lines[self.y], self.x);
        if col < self.left {
            self.left = col;
        } else if col >= self.left + text_w {
            self.left = col + 1 - text_w;
        }

        let colour = self.highlight && self.lang != Language::Plain;
        if colour {
            self.ensure_states(self.top + h);
        }
        let mut kinds = Vec::new();
        for i in 0..h {
            let n = self.top + i;
            let y = body.y + i as u16;
            let Some(line) = self.lines.get(n) else { break };
            if colour {
                let mut st = self.states[n];
                self.lang.highlight_line(line, &mut st, &mut kinds);
            } else {
                kinds.clear();
                kinds.resize(line.len(), Kind::Normal);
            }
            let buf = f.buffer_mut();
            if gutter > 0 {
                let num = format!("{:>w$} ", n + 1, w = gutter - 1);
                buf.set_string(body.x, y, &num, Style::new().fg(Color::DarkGray));
            }
            let x0 = body.x + gutter as u16;
            let mut c = 0;
            for (j, &ch) in line.iter().enumerate() {
                let w = if ch == '\t' { TAB - c % TAB } else { 1 };
                let mut st = kind_style(kinds[j]);
                if self.hit.is_some_and(|(hy, hx, hl)| hy == n && (hx..hx + hl).contains(&j)) {
                    st = st.reverse();
                }
                for k in 0..w {
                    let cc = c + k;
                    if cc >= self.left && cc < self.left + text_w {
                        buf.set_char(x0 + (cc - self.left) as u16, y, if ch == '\t' { ' ' } else { ch }, st);
                    }
                }
                c += w;
                if c >= self.left + text_w {
                    break;
                }
            }
        }
        if self.prompt.is_none() {
            f.set_cursor(body.x + (gutter + col - self.left) as u16, body.y + (self.y - self.top) as u16);
        }
    }
}

fn right_len(lang: &str, y: usize, x: usize, lines: &Text) -> u16 {
    (lang.chars().count() + format!("{}:{} ", y + 1, col_of(&lines[y], x) + 1).len()) as u16
}

/// Split file contents into lines (a trailing newline does not add an empty line; CR is dropped).
pub fn parse_text(t: &str) -> Text {
    let mut v: Text = t.split('\n').map(|l| l.trim_end_matches('\r').chars().collect()).collect();
    if v.len() > 1 && v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruit::{Terminal, TestBackend};

    fn ed(src: &str) -> Editor {
        Editor::new(Some("t.rs".into()), parse_text(src))
    }

    fn type_str(e: &mut Editor, s: &str) {
        for c in s.chars() {
            e.handle_key(if c == '\n' { Key::Enter } else { Key::Char(c) });
        }
    }

    fn lines(e: &Editor) -> Vec<String> {
        e.lines.iter().map(|l| l.iter().collect()).collect()
    }

    #[test]
    fn parse_and_text_round_trip() {
        assert_eq!(parse_text("a\nb\n").len(), 2);
        assert_eq!(parse_text("a\r\nb").len(), 2);
        assert_eq!(parse_text("").len(), 1);
        assert_eq!(ed("a\nb\n").text(), "a\nb\n");
        assert_eq!(ed("").text(), "");
    }

    #[test]
    fn typing_enter_and_autoindent() {
        let mut e = Editor::new(None, parse_text(""));
        type_str(&mut e, "  ab\ncd");
        assert_eq!(lines(&e), vec!["  ab", "  cd"]);
        assert!(e.is_dirty());
        let mut r = ed("");
        type_str(&mut r, "fn main() {\nx");
        assert_eq!(lines(&r), vec!["fn main() {", "    x"]);
    }

    #[test]
    fn backspace_joins_and_delete_joins() {
        let mut e = ed("ab\ncd");
        e.handle_key(Key::Down);
        e.handle_key(Key::Backspace);
        assert_eq!(lines(&e), vec!["abcd"]);
        assert_eq!(e.cursor(), (0, 2));
        e.handle_key(Key::Home);
        e.handle_key(Key::Delete);
        assert_eq!(lines(&e), vec!["bcd"]);
    }

    #[test]
    fn cut_chain_and_paste() {
        let mut e = ed("a\nb\nc\nd");
        e.handle_key(Key::Ctrl('k'));
        e.handle_key(Key::Ctrl('k'));
        assert_eq!(lines(&e), vec!["c", "d"]);
        e.handle_key(Key::Down);
        e.handle_key(Key::Ctrl('u'));
        assert_eq!(lines(&e), vec!["c", "a", "b", "d"]);
        // A cut after another command starts a new cut buffer.
        e.handle_key(Key::Ctrl('k'));
        assert_eq!(e.cut.len(), 1);
    }

    #[test]
    fn cut_last_line_leaves_empty_buffer() {
        let mut e = ed("only");
        e.handle_key(Key::Ctrl('k'));
        assert_eq!(lines(&e), vec![""]);
        e.handle_key(Key::Ctrl('u'));
        assert_eq!(lines(&e), vec!["only", ""]);
    }

    #[test]
    fn undo_redo_coalesce_typing() {
        let mut e = ed("x");
        type_str(&mut e, "abc");
        assert_eq!(lines(&e), vec!["abcx"]);
        e.handle_key(Key::Ctrl('z'));
        assert_eq!(lines(&e), vec!["x"]);
        assert!(!e.is_dirty());
        e.handle_key(Key::Alt('e'));
        assert_eq!(lines(&e), vec!["abcx"]);
        e.handle_key(Key::Alt('u'));
        e.handle_key(Key::Ctrl('z'));
        assert!(e.message().contains("Nothing to undo"));
    }

    #[test]
    fn edit_after_undo_drops_redo() {
        let mut e = ed("a");
        type_str(&mut e, "b");
        e.handle_key(Key::Ctrl('z'));
        type_str(&mut e, "c");
        e.handle_key(Key::Alt('e'));
        assert!(e.message().contains("Nothing to redo"));
    }

    #[test]
    fn find_wraps_and_ignores_case() {
        let mut e = ed("one\nTwo two\nthree");
        e.handle_key(Key::Ctrl('w'));
        type_str_prompt(&mut e, "TWO");
        assert_eq!(e.cursor(), (1, 0));
        e.handle_key(Key::Ctrl('w'));
        e.handle_key(Key::Enter); // empty: repeat the last search
        assert_eq!(e.cursor(), (1, 4));
        e.handle_key(Key::Ctrl('w'));
        e.handle_key(Key::Enter);
        assert_eq!(e.cursor(), (1, 0));
        assert!(e.message().contains("Wrapped"));
        e.handle_key(Key::Ctrl('w'));
        type_str_prompt(&mut e, "zzz");
        assert!(e.message().contains("not found"));
    }

    fn type_str_prompt(e: &mut Editor, s: &str) {
        for c in s.chars() {
            e.handle_key(Key::Char(c));
        }
        e.handle_key(Key::Enter);
    }

    #[test]
    fn go_to_line_and_column() {
        let mut e = ed("aaa\nbbbbb\nc");
        e.handle_key(Key::Ctrl('g'));
        type_str_prompt(&mut e, "2,4");
        assert_eq!(e.cursor(), (1, 3));
        e.handle_key(Key::Ctrl('g'));
        type_str_prompt(&mut e, "99");
        assert_eq!(e.cursor().0, 2);
        e.handle_key(Key::Ctrl('g'));
        type_str_prompt(&mut e, "x");
        assert!(e.message().contains("Not a line"));
    }

    #[test]
    fn vertical_moves_keep_column_over_tabs() {
        let mut e = Editor::new(None, parse_text("\tab\nxxxxxxxxxx"));
        e.handle_key(Key::Right);
        e.handle_key(Key::Right); // after "\ta": column 5
        e.handle_key(Key::Down);
        assert_eq!(e.cursor(), (1, 5));
        e.handle_key(Key::Up);
        assert_eq!(e.cursor(), (0, 2));
    }

    #[test]
    fn tab_inserts_spaces_in_rust_and_tab_elsewhere() {
        let mut e = ed("");
        e.handle_key(Key::Char('a'));
        e.handle_key(Key::Tab);
        assert_eq!(lines(&e), vec!["a   "]);
        let mut p = Editor::new(Some("notes.txt".into()), parse_text(""));
        p.handle_key(Key::Tab);
        assert_eq!(lines(&p), vec!["\t"]);
    }

    #[test]
    fn exit_asks_when_modified() {
        let mut e = ed("a");
        assert!(!{
            let mut c = ed("a");
            c.handle_key(Key::Ctrl('x'))
        });
        e.handle_key(Key::Char('q'));
        assert!(e.handle_key(Key::Ctrl('x')));
        assert!(e.handle_key(Key::Char('x'))); // ignored, still asking
        assert!(e.handle_key(Key::Ctrl('c'))); // cancel
        assert!(e.is_dirty());
        e.handle_key(Key::Ctrl('x'));
        assert!(!e.handle_key(Key::Char('n')));
    }

    #[test]
    fn save_and_exit_writes_the_file() {
        let dir = std::env::temp_dir().join(format!("rano-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.rs").to_string_lossy().into_owned();
        let mut e = Editor::new(None, parse_text(""));
        type_str(&mut e, "fn x() {}\nlast");
        e.handle_key(Key::Ctrl('x'));
        e.handle_key(Key::Char('y')); // no name yet: asks for one
        type_str_prompt_quit(&mut e, &path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn x() {}\nlast\n");
        assert_eq!(e.lang, Language::Rust);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn type_str_prompt_quit(e: &mut Editor, s: &str) {
        for c in s.chars() {
            assert!(e.handle_key(Key::Char(c)));
        }
        assert!(!e.handle_key(Key::Enter), "saving from the exit prompt should quit");
    }

    #[test]
    fn open_missing_file_is_new_and_errors_surface() {
        let e = Editor::open(Some("/nonexistent-dir-for-rano/x.rs".into())).unwrap();
        assert!(e.message().contains("New file"));
        assert!(Editor::open(Some("/".into())).is_err());
    }

    fn screen(e: &mut Editor, w: u16, h: u16) -> (Vec<String>, Terminal<TestBackend>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| e.draw(f)).unwrap();
        // Replay the output on a tiny terminal model: easier to inspect the frame directly.
        let mut rows = vec![String::new(); h as usize];
        let mut f_buf = ruit::Buffer::new(w, h);
        let mut tmp = Terminal::new(TestBackend::new(w, h)).unwrap();
        tmp.draw(|f| {
            e.draw(f);
            f_buf = f.buffer_mut().clone();
        })
        .unwrap();
        for (y, r) in rows.iter_mut().enumerate() {
            *r = f_buf.row_text(y as u16);
        }
        (rows, t)
    }

    #[test]
    fn draws_title_body_hints_and_cursor() {
        let mut e = ed("fn main() {}\n\tlet x = 1;");
        let (rows, mut t) = screen(&mut e, 60, 12);
        assert!(rows[0].starts_with(" rano  t.rs"), "{:?}", rows[0]);
        assert!(rows[0].trim_end().ends_with("Rust  1:1"), "{:?}", rows[0]);
        assert!(rows[1].starts_with("fn main() {}"));
        assert!(rows[2].starts_with("    let x = 1;"));
        assert!(rows[10].contains("^O Save"), "{:?}", rows[10]);
        assert!(rows[11].contains("^U Paste"));
        let out = String::from_utf8_lossy(&t.backend_mut().output).into_owned();
        assert!(out.contains("\x1b[2;1H\x1b[?25h"), "cursor at the start of the text: {out:?}");
    }

    #[test]
    fn syntax_colours_reach_the_screen() {
        let mut e = ed("let s = \"x\"; // c");
        let (_, mut t) = screen(&mut e, 40, 10);
        let out = String::from_utf8_lossy(&t.backend_mut().output).into_owned();
        assert!(out.contains("\x1b[0;95mlet"), "keyword colour: {out:?}");
        assert!(out.contains("\x1b[0;32m\"x\""), "string colour");
        assert!(out.contains("\x1b[0;90m// c"), "comment colour");
        e.handle_key(Key::Ctrl('t'));
        let (_, mut t2) = screen(&mut e, 40, 10);
        let out2 = String::from_utf8_lossy(&t2.backend_mut().output).into_owned();
        assert!(!out2.contains("\x1b[0;95m"), "highlighting off");
    }

    #[test]
    fn multiline_comment_colouring_after_edit() {
        let mut e = ed("a\nb\nc");
        e.ensure_states(3);
        assert_eq!(e.states[2], LexState::Normal);
        e.handle_key(Key::Char('/'));
        e.handle_key(Key::Char('*'));
        e.ensure_states(3);
        assert_eq!(e.states[1], LexState::Block { depth: 1, doc: false });
        assert_eq!(e.states[2], LexState::Block { depth: 1, doc: false });
        e.handle_key(Key::Backspace);
        e.ensure_states(3);
        assert_eq!(e.states[2], LexState::Normal);
    }

    #[test]
    fn scrolling_follows_cursor_and_line_numbers() {
        let src: Vec<String> = (1..=50).map(|i| format!("line {i}")).collect();
        let mut e = Editor::new(None, parse_text(&src.join("\n")));
        e.set_numbers(true);
        for _ in 0..30 {
            e.handle_key(Key::Down);
        }
        let (rows, _) = screen(&mut e, 40, 12);
        assert!(rows.iter().any(|r| r.starts_with("30 line 30")), "{rows:#?}");
        assert!(!rows.iter().any(|r| r.starts_with(" 1 line 1")));
    }

    #[test]
    fn horizontal_scroll_on_long_line() {
        let mut e = Editor::new(None, parse_text(&"x".repeat(100)));
        e.handle_key(Key::End);
        let (rows, mut t) = screen(&mut e, 30, 10);
        assert!(rows[1].starts_with("xxx"));
        let out = String::from_utf8_lossy(&t.backend_mut().output).into_owned();
        assert!(out.contains("\x1b[2;30H\x1b[?25h"), "{out:?}");
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        for (w, h) in [(1, 1), (5, 2), (10, 3), (20, 5), (3, 30)] {
            let mut e = ed("fn main() {\n\tprintln!(\"hi\");\n}");
            e.set_numbers(true);
            e.handle_key(Key::Ctrl('w'));
            screen(&mut e, w, h);
        }
    }

    #[test]
    fn matches_are_highlighted() {
        let mut e = ed("alpha beta");
        e.handle_key(Key::Ctrl('w'));
        type_str_prompt(&mut e, "beta");
        let mut buf = None;
        let mut t = Terminal::new(TestBackend::new(30, 10)).unwrap();
        t.draw(|f| {
            e.draw(f);
            buf = Some(f.buffer_mut().clone());
        })
        .unwrap();
        let b = buf.unwrap();
        assert!(b.get(6, 1).unwrap().style.modifier.contains(ruit::Modifier::REVERSE));
        assert!(!b.get(0, 1).unwrap().style.modifier.contains(ruit::Modifier::REVERSE));
    }
}
