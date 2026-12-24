//! The view of a [`TextBuf`]: line numbers, selection, cursor, scrolling and the keys and
//! pointer that edit it.

use crate::Rect;
use crate::canvas::{fade, rgb};
use crate::font::Face;
use crate::keys::Key;
use crate::textbuf::{Move, Pos, TextBuf};
use crate::theme;
use crate::ui::{Scroll, Ui};

/// Columns a tab goes to the next multiple of.
const TAB: usize = 4;

/// Where an editor is looking.
#[derive(Default)]
pub struct View {
    scroll: Scroll,
    /// Columns scrolled past on the left.
    left: usize,
    /// The pointer is selecting.
    dragging: bool,
    /// Where a double click selected a word: dragging away from there selects from there.
    word_at: Option<(i32, i32)>,
    /// Bring the cursor into view at the next frame.
    follow: bool,
}

impl View {
    pub fn follow(&mut self) {
        self.follow = true;
    }

    /// The first line shown.
    pub fn top(&self, line_height: i32) -> usize {
        (self.scroll.offset / line_height.max(1)) as usize
    }
}

/// The screen column of character `col` of `line`.
fn column(line: &[char], col: usize) -> usize {
    line.iter().take(col).fold(0, |at, &c| if c == '\t' { at + TAB - at % TAB } else { at + 1 })
}

/// The character at screen column `target`.
fn character(line: &[char], target: usize) -> usize {
    let mut at = 0;
    for (i, &c) in line.iter().enumerate() {
        let next = if c == '\t' { at + TAB - at % TAB } else { at + 1 };
        if target < next {
            return if target - at > (next - at) / 2 { i + 1 } else { i };
        }
        at = next;
    }
    line.len()
}

/// Show and edit `buffer` in `r`. `colors` fills one colour for each character of a line.
/// Returns true if the text changed.
pub fn edit(ui: &mut Ui, r: Rect, buffer: &mut TextBuf, view: &mut View, colors: &mut dyn FnMut(&TextBuf, usize, &mut Vec<u32>)) -> bool {
    let before = buffer.version;
    let (cw, lh) = (ui.fonts.cell_width(Face::Mono, theme::MONO).max(1), ui.fonts.line_height(Face::Mono, theme::MONO).max(1));
    let digits = buffer.line_count().to_string().len().max(3) as i32;
    let gutter = digits * cw + 16;
    let text = Rect::new(r.x + gutter, r.y, (r.w - gutter - 10).max(cw), r.h);
    let columns = ((text.w - 8) / cw).max(1) as usize;
    let page = ((r.h / lh) as usize).saturating_sub(1).max(1);
    let cursor_before = buffer.cursor;

    // Keys, unless a text field or a dialog has them.
    if !ui.typing() {
        for (key, mods) in ui.keys() {
            let go = |b: &mut TextBuf, m: Move| b.go(m, mods.shift);
            match key {
                Key::Char(c) => buffer.insert(&c.to_string()),
                Key::Enter => buffer.newline(),
                Key::Tab => buffer.insert(&" ".repeat(TAB - column(buffer.line(buffer.cursor.line), buffer.cursor.col) % TAB)),
                Key::Backspace => buffer.backspace(mods.ctrl),
                Key::Delete => buffer.delete(mods.ctrl),
                Key::Left => go(buffer, if mods.ctrl { Move::WordLeft } else { Move::Left }),
                Key::Right => go(buffer, if mods.ctrl { Move::WordRight } else { Move::Right }),
                Key::Up => go(buffer, Move::Up),
                Key::Down => go(buffer, Move::Down),
                Key::Home => go(buffer, if mods.ctrl { Move::Start } else { Move::LineStart }),
                Key::End => go(buffer, if mods.ctrl { Move::End } else { Move::LineEnd }),
                Key::PageUp => go(buffer, Move::PageUp(page)),
                Key::PageDown => go(buffer, Move::PageDown(page)),
                Key::Ctrl('a') => buffer.select_all(),
                Key::Ctrl('c') => {
                    let s = buffer.selected_text();
                    if !s.is_empty() {
                        ui.copy(s);
                    }
                }
                Key::Ctrl('x') => {
                    let s = buffer.selected_text();
                    if !s.is_empty() {
                        ui.copy(s);
                        buffer.delete_selection();
                    }
                }
                Key::Ctrl('v') => ui.request_paste(),
                Key::Insert if mods.shift => ui.request_paste(),
                Key::Ctrl('z') => buffer.undo(),
                Key::Ctrl('y') => buffer.redo(),
                _ => continue,
            }
            view.follow = true;
        }
        if let Some(paste) = &ui.input.paste {
            buffer.insert(paste);
            view.follow = true;
        }
    }

    // The pointer.
    let top = view.scroll.offset;
    let at = |b: &TextBuf, left: usize, (x, y): (i32, i32)| {
        let line = ((y - r.y + top) / lh).clamp(0, b.line_count() as i32 - 1) as usize;
        let target = (left as i32 + (x - text.x - 4 + cw / 2).div_euclid(cw)).max(0) as usize;
        Pos { line, col: character(b.line(line), target) }
    };
    let pointer = (ui.input.x, ui.input.y);
    if ui.pressed_in(Rect::new(r.x, r.y, r.w - 10, r.h)) {
        ui.release_keyboard();
        let p = at(buffer, view.left, pointer);
        buffer.place(p, false);
        view.word_at = None;
        if ui.input.double {
            buffer.select_word();
            view.word_at = Some(pointer);
        }
        view.dragging = true;
        ui.repaint();
    } else if view.dragging && ui.input.down {
        // A double click that then moves (as a touchpad's tap-and-drag arrives) selects from
        // where it was, not the word.
        if let Some((x, y)) = view.word_at
            && (pointer.0 - x).abs() + (pointer.1 - y).abs() > 4
        {
            let from = at(buffer, view.left, (x, y));
            buffer.place(from, false);
            view.word_at = None;
        }
        let p = at(buffer, view.left, pointer);
        if view.word_at.is_none() && p != buffer.cursor {
            buffer.place(p, true);
            view.follow = true;
        }
    }
    if !ui.input.down {
        view.dragging = false;
    }

    let line = buffer.cursor.line;
    let cursor_column = column(buffer.line(line), buffer.cursor.col);
    if view.follow || buffer.cursor != cursor_before {
        view.follow = false;
        view.scroll.reveal = None;
        let y = line as i32 * lh;
        if y < view.scroll.offset {
            view.scroll.offset = y;
        } else if y + lh > view.scroll.offset + r.h {
            view.scroll.offset = y + lh - r.h;
        }
        if cursor_column < view.left {
            view.left = cursor_column.saturating_sub(columns / 4);
        } else if cursor_column >= view.left + columns {
            view.left = cursor_column + 1 - columns + columns / 8;
        }
    }

    ui.canvas.fill(r, theme::WELL);
    ui.scrollbar(r, buffer.line_count() as i32 * lh + lh, &mut view.scroll, lh);
    ui.canvas.fill(Rect::new(r.x, r.y, gutter - 6, r.h), theme::SIDEBAR);

    let first = (view.scroll.offset / lh).max(0) as usize;
    let selection = buffer.selection();
    let mut ink = Vec::new();
    let fonts = ui.fonts;
    let focused = ui.input.focused && !ui.typing();
    for i in first..buffer.line_count().min(first + (r.h / lh) as usize + 2) {
        let y = r.y + i as i32 * lh - view.scroll.offset;
        let chars = buffer.line(i);
        ink.clear();
        ink.resize(chars.len(), theme::TEXT);
        colors(buffer, i, &mut ink);
        let left = view.left;
        ui.canvas.clipped(r, |c| {
            if i == buffer.cursor.line {
                c.fill(Rect::new(r.x + gutter - 6, y, r.w - gutter - 4, lh), rgb(0x20, 0x24, 0x31));
            }
            let number = (i + 1).to_string();
            let shade = if i == buffer.cursor.line { theme::TEXT } else { theme::DIM };
            let x = r.x + gutter - 12 - fonts.width(&number, Face::Mono, theme::MONO);
            fonts.draw(c, x, y, &number, Face::Mono, theme::MONO, shade);
        });
        ui.canvas.clipped(text.intersect(&r), |c| {
            let px = |col: usize| text.x + 4 + (col as i32 - left as i32) * cw;
            if let Some((a, b)) = selection
                && i >= a.line
                && i <= b.line
            {
                let from = if i == a.line { column(chars, a.col) } else { 0 };
                // A selected line end shows as one more cell.
                let to = if i == b.line { column(chars, b.col) } else { column(chars, chars.len()) + 1 };
                c.fill(Rect::new(px(from), y, (to - from) as i32 * cw, lh), fade(theme::accent_dark(), 160));
            }
            let mut col = 0;
            for (j, &ch) in chars.iter().enumerate() {
                if col >= left + columns + 2 {
                    break;
                }
                if col >= left && ch != ' ' && ch != '\t' {
                    fonts.draw_cell(c, px(col), y, ch, Face::Mono, theme::MONO, ink[j]);
                }
                col = if ch == '\t' { col + TAB - col % TAB } else { col + 1 };
            }
            if i == buffer.cursor.line && focused {
                c.fill(Rect::new(px(cursor_column) - 1, y + 1, 2, lh - 2), theme::accent());
            }
        });
    }
    buffer.version != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_columns() {
        let line: Vec<char> = "a\tbc".chars().collect();
        assert_eq!([0, 1, 2, 3, 4].map(|i| column(&line, i)), [0, 1, 4, 5, 6]);
        assert_eq!([0, 1, 2, 4, 5, 6, 9].map(|c| character(&line, c)), [0, 1, 1, 2, 3, 4, 4]);
    }
}
