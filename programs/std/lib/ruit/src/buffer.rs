//! The cell grid widgets draw into, and the minimal escape sequences that turn one grid into
//! the next.
//!
//! Every character occupies exactly one cell (no wide-character handling); control characters
//! are drawn as `?` and tabs as a space, so callers expand tabs themselves.

use crate::geom::Rect;
use crate::style::Style;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell { ch: ' ', style: Style::new() }
    }
}

/// `width x height` cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    width: u16,
    height: u16,
    cells: Vec<Cell>,
}

impl Buffer {
    pub fn new(width: u16, height: u16) -> Buffer {
        Buffer { width, height, cells: vec![Cell::default(); width as usize * height as usize] }
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    /// The whole buffer as a rectangle at the origin.
    pub fn area(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    fn index(&self, x: u16, y: u16) -> Option<usize> {
        (x < self.width && y < self.height).then(|| y as usize * self.width as usize + x as usize)
    }

    pub fn get(&self, x: u16, y: u16) -> Option<&Cell> {
        self.index(x, y).map(|i| &self.cells[i])
    }

    /// Put one character (outside the buffer: ignored).
    pub fn set_char(&mut self, x: u16, y: u16, ch: char, style: Style) {
        if let Some(i) = self.index(x, y) {
            let ch = if ch == '\t' { ' ' } else if ch.is_control() { '?' } else { ch };
            self.cells[i] = Cell { ch, style };
        }
    }

    /// Write `s` from `(x, y)`, stopping at the right edge. Returns the column after the last
    /// character written.
    pub fn set_string(&mut self, x: u16, y: u16, s: &str, style: Style) -> u16 {
        self.set_string_within(x, y, s, self.width.saturating_sub(x), style)
    }

    /// Like [`set_string`](Self::set_string) but writes at most `max` characters.
    pub fn set_string_within(&mut self, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
        let mut cx = x;
        for ch in s.chars().take(max as usize) {
            if cx >= self.width {
                break;
            }
            self.set_char(cx, y, ch, style);
            cx += 1;
        }
        cx
    }

    /// Fill `area` (clipped to the buffer) with `ch` in `style`.
    pub fn fill(&mut self, area: Rect, ch: char, style: Style) {
        for y in area.y..area.bottom().min(self.height) {
            for x in area.x..area.right().min(self.width) {
                self.set_char(x, y, ch, style);
            }
        }
    }

    /// Layer `style` over every cell of `area`, keeping the characters.
    pub fn set_style(&mut self, area: Rect, style: Style) {
        for y in area.y..area.bottom().min(self.height) {
            for x in area.x..area.right().min(self.width) {
                if let Some(i) = self.index(x, y) {
                    self.cells[i].style = self.cells[i].style.patch(style);
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.cells.fill(Cell::default());
    }

    /// The text of row `y` (for tests and debugging).
    pub fn row_text(&self, y: u16) -> String {
        (0..self.width).filter_map(|x| self.get(x, y)).map(|c| c.ch).collect()
    }

    /// Escape sequences that turn what `prev` shows into this buffer. With no `prev` (or one
    /// of another size) everything is written. Ends with a style reset.
    pub fn diff(&self, prev: Option<&Buffer>, out: &mut Vec<u8>) {
        let prev = prev.filter(|p| p.width == self.width && p.height == self.height);
        let mut at: Option<(u16, u16)> = None; // where the terminal cursor is after the last write
        let mut cur: Option<Style> = None;
        for y in 0..self.height {
            for x in 0..self.width {
                let cell = self.cells[y as usize * self.width as usize + x as usize];
                if prev.is_some_and(|p| p.cells[y as usize * self.width as usize + x as usize] == cell) {
                    continue;
                }
                if at != Some((x, y)) {
                    out.extend_from_slice(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
                }
                if cur != Some(cell.style) {
                    out.extend_from_slice(cell.style.sgr().as_bytes());
                    cur = Some(cell.style);
                }
                let mut b = [0u8; 4];
                out.extend_from_slice(cell.ch.encode_utf8(&mut b).as_bytes());
                // After the last column the cursor is in an unknown (pending wrap) state.
                at = (x + 1 < self.width).then_some((x + 1, y));
            }
        }
        if cur.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    #[test]
    fn set_string_clips() {
        let mut b = Buffer::new(5, 2);
        assert_eq!(b.set_string(2, 0, "abcdef", Style::new()), 5);
        assert_eq!(b.row_text(0), "  abc");
        assert_eq!(b.set_string_within(0, 1, "xyz", 2, Style::new()), 2);
        assert_eq!(b.row_text(1), "xy   ");
        b.set_char(9, 9, 'q', Style::new()); // ignored
    }

    #[test]
    fn control_and_tab() {
        let mut b = Buffer::new(3, 1);
        b.set_string(0, 0, "\ta\x01", Style::new());
        assert_eq!(b.row_text(0), " a?");
    }

    #[test]
    fn fill_and_style() {
        let mut b = Buffer::new(4, 2);
        b.fill(Rect::new(1, 0, 2, 2), '#', Style::new());
        assert_eq!(b.row_text(1), " ## ");
        b.set_style(Rect::new(0, 0, 4, 1), Style::new().bg(Color::Blue));
        assert_eq!(b.get(0, 0).unwrap().style.bg, Some(Color::Blue));
        assert_eq!(b.get(0, 1).unwrap().style.bg, None);
    }

    #[test]
    fn diff_full_then_only_changes() {
        let mut a = Buffer::new(4, 2);
        a.set_string(0, 0, "hi", Style::new());
        let mut out = Vec::new();
        a.diff(None, &mut out);
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("\x1b[1;1H\x1b[0mhi"), "{s:?}");

        let mut b = a.clone();
        let mut out = Vec::new();
        b.diff(Some(&a), &mut out);
        assert!(out.is_empty());

        b.set_char(3, 1, 'Z', Style::new().fg(Color::Red));
        let mut out = Vec::new();
        b.diff(Some(&a), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[2;4H\x1b[0;31mZ\x1b[0m");
    }

    #[test]
    fn diff_skips_cursor_moves_for_runs() {
        let a = Buffer::new(6, 1);
        let mut b = a.clone();
        b.set_string(1, 0, "abc", Style::new());
        let mut out = Vec::new();
        b.diff(Some(&a), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b[1;2H\x1b[0mabc\x1b[0m");
    }

    #[test]
    fn size_change_redraws_everything() {
        let a = Buffer::new(2, 1);
        let b = Buffer::new(3, 1);
        let mut out = Vec::new();
        b.diff(Some(&a), &mut out);
        assert!(String::from_utf8(out).unwrap().contains("   "));
    }
}
