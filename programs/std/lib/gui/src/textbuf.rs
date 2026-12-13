//! The text of an editor: lines, a cursor, a selection and undo. No drawing.

/// A place in the text: line, and character within it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

struct Edit {
    at: Pos,
    removed: String,
    inserted: String,
    /// The cursor before, to go back to.
    cursor: Pos,
    /// Which state of the text this edit led to.
    serial: u64,
    /// Typed characters that follow each other are undone together.
    typed: bool,
}

pub struct TextBuf {
    /// Never empty. No line holds `\n`.
    lines: Vec<Vec<char>>,
    pub cursor: Pos,
    /// The other end of the selection.
    anchor: Option<Pos>,
    /// The column that moving up and down keeps to.
    goal: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    next_serial: u64,
    saved_serial: u64,
    /// Changes whenever the text does.
    pub version: u64,
    /// The first line changed since [`TextBuf::take_dirty`].
    dirty: Option<usize>,
}

/// Which way [`TextBuf::go`] moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    PageUp(usize),
    PageDown(usize),
    Start,
    End,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Default for TextBuf {
    fn default() -> TextBuf {
        TextBuf::new("")
    }
}

impl TextBuf {
    pub fn new(text: &str) -> TextBuf {
        TextBuf {
            lines: text.split('\n').map(|l| l.chars().collect()).collect(),
            cursor: Pos::default(),
            anchor: None,
            goal: None,
            undo: Vec::new(),
            redo: Vec::new(),
            next_serial: 1,
            saved_serial: 0,
            version: 0,
            dirty: Some(0),
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.extend(line);
        }
        out
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, i: usize) -> &[char] {
        &self.lines[i]
    }

    pub fn modified(&self) -> bool {
        self.undo.last().map_or(0, |e| e.serial) != self.saved_serial
    }

    pub fn mark_saved(&mut self) {
        self.saved_serial = self.undo.last().map_or(0, |e| e.serial);
        // Typing after a save is undone on its own.
        if let Some(e) = self.undo.last_mut() {
            e.typed = false;
        }
    }

    /// The first line that has changed since the last call.
    pub fn take_dirty(&mut self) -> Option<usize> {
        self.dirty.take()
    }

    fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        Pos { line, col: p.col.min(self.lines[line].len()) }
    }

    /// (start, end) of the selection, if something is selected.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }

    fn slice(&self, from: Pos, to: Pos) -> String {
        let mut out = String::new();
        for i in from.line..=to.line {
            let line = &self.lines[i];
            let start = if i == from.line { from.col } else { 0 };
            let end = if i == to.line { to.col } else { line.len() };
            out.extend(&line[start..end]);
            if i != to.line {
                out.push('\n');
            }
        }
        out
    }

    pub fn selected_text(&self) -> String {
        self.selection().map_or_else(String::new, |(a, b)| self.slice(a, b))
    }

    /// Where `text` put at `from` ends.
    fn end_of(from: Pos, text: &str) -> Pos {
        match text.rsplit_once('\n') {
            Some((before, last)) => Pos { line: from.line + before.matches('\n').count() + 1, col: last.chars().count() },
            None => Pos { line: from.line, col: from.col + text.chars().count() },
        }
    }

    /// Put `text` where `from..to` was; returns the end of what was put.
    fn splice(&mut self, from: Pos, to: Pos, text: &str) -> Pos {
        let tail: Vec<char> = self.lines[to.line][to.col..].to_vec();
        let mut new: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
        let mut first = self.lines[from.line][..from.col].to_vec();
        first.append(&mut new[0]);
        new[0] = first;
        new.last_mut().expect("split gives one").extend(tail);
        self.lines.splice(from.line..=to.line, new);
        self.version += 1;
        self.dirty = Some(self.dirty.map_or(from.line, |d| d.min(from.line)));
        Self::end_of(from, text)
    }

    /// Replace `from..to` with `text`, remembering how to take it back.
    fn replace(&mut self, from: Pos, to: Pos, text: &str, typed: bool) {
        let removed = self.slice(from, to);
        if removed.is_empty() && text.is_empty() {
            return;
        }
        let cursor = self.cursor;
        let end = self.splice(from, to, text);
        self.cursor = end;
        self.anchor = None;
        self.goal = None;
        self.redo.clear();
        let serial = self.next_serial;
        self.next_serial += 1;
        if typed
            && removed.is_empty()
            && let Some(last) = self.undo.last_mut()
            && last.typed
            && last.removed.is_empty()
            && Self::end_of(last.at, &last.inserted) == from
        {
            last.inserted.push_str(text);
            last.serial = serial;
            return;
        }
        self.undo.push(Edit { at: from, removed, inserted: text.to_string(), cursor, serial, typed });
    }

    /// Type or paste: replaces the selection.
    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let (from, to) = self.selection().unwrap_or((self.cursor, self.cursor));
        let typed = text.chars().count() == 1 && text != "\n";
        self.replace(from, to, &text, typed);
    }

    /// A new line that starts with the indentation of this one.
    pub fn newline(&mut self) {
        let start = self.selection().map_or(self.cursor, |s| s.0);
        let line = &self.lines[start.line];
        let indent: String = line.iter().take(start.col).take_while(|c| matches!(c, ' ' | '\t')).collect();
        self.insert(&format!("\n{indent}"));
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.replace(a, b, "", false);
        true
    }

    pub fn backspace(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let at = self.cursor;
        let from = if word { self.moved(Move::WordLeft) } else { self.moved(Move::Left) };
        self.replace(from, at, "", false);
    }

    pub fn delete(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let at = self.cursor;
        let to = if word { self.moved(Move::WordRight) } else { self.moved(Move::Right) };
        self.replace(at, to, "", false);
        self.cursor = at;
    }

    fn moved(&self, m: Move) -> Pos {
        let Pos { line, col } = self.cursor;
        let len = self.lines[line].len();
        let last = self.lines.len() - 1;
        let vertical = |to: usize| Pos { line: to, col: self.goal.unwrap_or(col).min(self.lines[to].len()) };
        match m {
            Move::Left if col > 0 => Pos { line, col: col - 1 },
            Move::Left if line > 0 => Pos { line: line - 1, col: self.lines[line - 1].len() },
            Move::Right if col < len => Pos { line, col: col + 1 },
            Move::Right if line < last => Pos { line: line + 1, col: 0 },
            Move::Left | Move::Right => self.cursor,
            Move::Up if line > 0 => vertical(line - 1),
            Move::Up => Pos { line, col: 0 },
            Move::Down if line < last => vertical(line + 1),
            Move::Down => Pos { line, col: len },
            Move::PageUp(n) => vertical(line.saturating_sub(n)),
            Move::PageDown(n) => vertical((line + n).min(last)),
            Move::LineStart => {
                // To the first word, then to the margin.
                let indent = self.lines[line].iter().take_while(|c| c.is_whitespace()).count();
                Pos { line, col: if col == indent { 0 } else { indent } }
            }
            Move::LineEnd => Pos { line, col: len },
            Move::Start => Pos::default(),
            Move::End => Pos { line: last, col: self.lines[last].len() },
            Move::WordLeft => {
                if col == 0 {
                    return self.moved(Move::Left);
                }
                let text = &self.lines[line];
                let mut i = col;
                while i > 0 && !is_word(text[i - 1]) {
                    i -= 1;
                }
                while i > 0 && is_word(text[i - 1]) {
                    i -= 1;
                }
                Pos { line, col: i }
            }
            Move::WordRight => {
                if col == len {
                    return self.moved(Move::Right);
                }
                let text = &self.lines[line];
                let mut i = col;
                while i < len && !is_word(text[i]) {
                    i += 1;
                }
                while i < len && is_word(text[i]) {
                    i += 1;
                }
                Pos { line, col: i }
            }
        }
    }

    /// Move the cursor; `extend` keeps the other end of the selection where it is.
    pub fn go(&mut self, m: Move, extend: bool) {
        // A plain arrow goes to the end of the selection it points at.
        if !extend
            && let Some((a, b)) = self.selection()
            && matches!(m, Move::Left | Move::Right)
        {
            self.anchor = None;
            self.cursor = if m == Move::Left { a } else { b };
            return;
        }
        let goal = matches!(m, Move::Up | Move::Down | Move::PageUp(_) | Move::PageDown(_)).then(|| self.goal.unwrap_or(self.cursor.col));
        self.goal = goal;
        let to = self.moved(m);
        self.place(to, extend);
        self.goal = goal;
    }

    /// Put the cursor somewhere (a click or a drag).
    pub fn place(&mut self, to: Pos, extend: bool) {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = self.clamp(to);
        self.goal = None;
        // What is typed after moving is undone apart.
        if let Some(e) = self.undo.last_mut() {
            e.typed = false;
        }
    }

    pub fn select_word(&mut self) {
        let text = &self.lines[self.cursor.line];
        let mut a = self.cursor.col;
        let mut b = a;
        while a > 0 && is_word(text[a - 1]) {
            a -= 1;
        }
        while b < text.len() && is_word(text[b]) {
            b += 1;
        }
        self.anchor = Some(Pos { line: self.cursor.line, col: a });
        self.cursor = Pos { line: self.cursor.line, col: b };
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(Pos::default());
        self.cursor = self.moved(Move::End);
    }

    pub fn undo(&mut self) {
        let Some(e) = self.undo.pop() else { return };
        let end = Self::end_of(e.at, &e.inserted);
        self.splice(e.at, end, &e.removed);
        self.cursor = self.clamp(e.cursor);
        self.anchor = None;
        self.redo.push(e);
    }

    pub fn redo(&mut self) {
        let Some(e) = self.redo.pop() else { return };
        let end = Self::end_of(e.at, &e.removed);
        self.cursor = self.splice(e.at, end, &e.inserted);
        self.anchor = None;
        self.undo.push(e);
    }

    /// Select the next occurrence of `needle` after the cursor, going around at the end.
    /// Letter case is ignored unless `needle` has a capital.
    pub fn find(&mut self, needle: &str) -> bool {
        let exact = needle.chars().any(char::is_uppercase);
        let fold = |c: char| if exact { c } else { c.to_lowercase().next().unwrap_or(c) };
        let needle: Vec<char> = needle.chars().map(fold).collect();
        if needle.is_empty() {
            return false;
        }
        let count = self.lines.len();
        for step in 0..=count {
            let line = (self.cursor.line + step) % count;
            let text: Vec<char> = self.lines[line].iter().copied().map(fold).collect();
            let from = if step == 0 { self.cursor.col } else { 0 };
            let found = (from..=text.len().saturating_sub(needle.len())).find(|&i| text[i..].starts_with(&needle));
            if let Some(col) = found {
                self.anchor = Some(Pos { line, col });
                self.cursor = Pos { line, col: col + needle.len() };
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: usize, col: usize) -> Pos {
        Pos { line, col }
    }

    #[test]
    fn typing_is_undone_in_one_go() {
        let mut t = TextBuf::new("");
        for c in "abc".chars() {
            t.insert(&c.to_string());
        }
        t.newline();
        t.insert("d");
        assert_eq!(t.text(), "abc\nd");
        assert!(t.modified());
        t.undo();
        assert_eq!(t.text(), "abc\n");
        t.undo();
        t.undo();
        assert_eq!(t.text(), "");
        assert!(!t.modified());
        t.redo();
        assert_eq!(t.text(), "abc");
        assert_eq!(t.cursor, at(0, 3));
    }

    #[test]
    fn selections_across_lines() {
        let mut t = TextBuf::new("one two\nthree\nfour");
        t.place(at(0, 4), false);
        t.place(at(2, 1), true);
        assert_eq!(t.selected_text(), "two\nthree\nf");
        t.insert("X\nY");
        assert_eq!(t.text(), "one X\nYour");
        t.undo();
        assert_eq!(t.text(), "one two\nthree\nfour");
        t.select_all();
        t.delete_selection();
        assert_eq!((t.text().as_str(), t.line_count()), ("", 1));
    }

    #[test]
    fn moving_and_deleting() {
        let mut t = TextBuf::new("  indented line\nx\nlonger again");
        t.place(at(0, 8), false);
        t.go(Move::Down, false);
        assert_eq!(t.cursor, at(1, 1));
        t.go(Move::Down, false);
        assert_eq!(t.cursor, at(2, 8), "the column is kept past a short line");
        t.go(Move::LineStart, false);
        assert_eq!(t.cursor, at(2, 0));
        t.backspace(false);
        assert_eq!(t.line(1), ['x', 'l', 'o', 'n', 'g', 'e', 'r', ' ', 'a', 'g', 'a', 'i', 'n']);
        t.place(at(0, 15), false);
        t.backspace(true);
        assert_eq!(t.line(0).iter().collect::<String>(), "  indented ");
        t.newline();
        assert_eq!(t.line(1).iter().collect::<String>(), "  ");
    }

    #[test]
    fn finding() {
        let mut t = TextBuf::new("Abc abc\nxx abc");
        assert!(t.find("abc"));
        assert_eq!(t.selection(), Some((at(0, 0), at(0, 3))), "case is ignored");
        assert!(t.find("abc"));
        assert!(t.find("abc"));
        assert_eq!(t.selection(), Some((at(1, 3), at(1, 6))));
        assert!(t.find("abc"));
        assert_eq!(t.selection(), Some((at(0, 0), at(0, 3))), "it goes around");
        assert!(!t.find("zz"));
        assert!(t.find("Abc"));
    }
}
