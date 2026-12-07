//! Widgets: things that draw themselves into a rectangle of a [`Buffer`].
//!
//! A widget is a plain value built with chained methods and consumed by
//! [`Frame::render`](crate::Frame::render):
//!
//! ```ignore
//! let block = Block::new().title("Files").border_style(Style::new().fg(Color::Cyan));
//! let inner = block.inner(area);
//! frame.render(block, area);
//! frame.render(Paragraph::new("hello"), inner);
//! ```

use crate::buffer::Buffer;
use crate::geom::Rect;
use crate::style::Style;
use lineedit::Key;

/// Something that can draw itself.
pub trait Widget {
    fn render(self, area: Rect, buf: &mut Buffer);
}

/// A widget whose drawing depends on state that outlives the frame (scroll position, selection).
pub trait StatefulWidget {
    type State;
    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State);
}

/// A run of text in one style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub content: String,
    pub style: Style,
}

impl Span {
    pub fn new(content: impl Into<String>) -> Span {
        Span { content: content.into(), style: Style::new() }
    }

    pub fn styled(content: impl Into<String>, style: Style) -> Span {
        Span { content: content.into(), style }
    }

    pub fn width(&self) -> usize {
        self.content.chars().count()
    }
}

impl From<&str> for Span {
    fn from(s: &str) -> Span {
        Span::new(s)
    }
}

impl From<String> for Span {
    fn from(s: String) -> Span {
        Span::new(s)
    }
}

/// One line of spans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub spans: Vec<Span>,
}

impl Line {
    pub fn new(spans: Vec<Span>) -> Line {
        Line { spans }
    }

    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    /// Draw from column `x` of row `y`, skipping the first `skip` characters and writing at
    /// most `max` of them, over `base`. Returns the column after the last character.
    pub fn render_at(&self, buf: &mut Buffer, x: u16, y: u16, skip: usize, max: u16, base: Style) -> u16 {
        let mut cx = x;
        let end = x.saturating_add(max);
        let mut skip = skip;
        for span in &self.spans {
            let st = base.patch(span.style);
            for ch in span.content.chars() {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                if cx >= end {
                    return cx;
                }
                buf.set_char(cx, y, ch, st);
                cx += 1;
            }
        }
        cx
    }
}

impl From<&str> for Line {
    fn from(s: &str) -> Line {
        Line { spans: vec![Span::new(s)] }
    }
}

impl From<String> for Line {
    fn from(s: String) -> Line {
        Line { spans: vec![Span::new(s)] }
    }
}

impl From<Span> for Line {
    fn from(s: Span) -> Line {
        Line { spans: vec![s] }
    }
}

impl From<Vec<Span>> for Line {
    fn from(spans: Vec<Span>) -> Line {
        Line { spans }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

// ---- Block ----------------------------------------------------------------------------------

/// Characters used to draw a [`Block`] border.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BorderKind {
    /// `+-|`: any console can show it.
    #[default]
    Ascii,
    /// Box-drawing characters.
    Unicode,
}

/// An optional border with an optional title, around other widgets.
#[derive(Clone, Debug, Default)]
pub struct Block {
    border: Option<BorderKind>,
    title: Option<Line>,
    style: Style,
    border_style: Style,
}

impl Block {
    /// A block with a border (ASCII; see [`border_kind`](Self::border_kind)).
    pub fn new() -> Block {
        Block { border: Some(BorderKind::Ascii), ..Block::default() }
    }

    /// A block that only fills its area with its style (no border).
    pub fn plain() -> Block {
        Block::default()
    }

    pub fn border_kind(mut self, k: BorderKind) -> Block {
        self.border = Some(k);
        self
    }

    pub fn title(mut self, t: impl Into<Line>) -> Block {
        self.title = Some(t.into());
        self
    }

    /// Style of the whole area (the background of what is inside).
    pub fn style(mut self, s: Style) -> Block {
        self.style = s;
        self
    }

    pub fn border_style(mut self, s: Style) -> Block {
        self.border_style = s;
        self
    }

    /// The area left inside the border.
    pub fn inner(&self, area: Rect) -> Rect {
        if self.border.is_some() { area.inner(1) } else { area }
    }
}

impl Widget for &Block {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        buf.fill(area, ' ', self.style);
        let Some(kind) = self.border else { return };
        let (h, v, tl, tr, bl, br) = match kind {
            BorderKind::Ascii => ('-', '|', '+', '+', '+', '+'),
            BorderKind::Unicode => ('─', '│', '┌', '┐', '└', '┘'),
        };
        let st = self.style.patch(self.border_style);
        let (r, b) = (area.right() - 1, area.bottom() - 1);
        for x in area.x..=r {
            buf.set_char(x, area.y, h, st);
            buf.set_char(x, b, h, st);
        }
        for y in area.y..=b {
            buf.set_char(area.x, y, v, st);
            buf.set_char(r, y, v, st);
        }
        buf.set_char(area.x, area.y, tl, st);
        buf.set_char(r, area.y, tr, st);
        buf.set_char(area.x, b, bl, st);
        buf.set_char(r, b, br, st);
        if let Some(t) = &self.title {
            if area.width > 4 {
                buf.set_char(area.x + 1, area.y, ' ', st);
                let end = t.render_at(buf, area.x + 2, area.y, 0, area.width - 4, st);
                buf.set_char(end, area.y, ' ', st);
            }
        }
    }
}

impl Widget for Block {
    fn render(self, area: Rect, buf: &mut Buffer) {
        (&self).render(area, buf)
    }
}

// ---- Paragraph ------------------------------------------------------------------------------

/// Lines of text, optionally wrapped or scrolled.
#[derive(Clone, Debug, Default)]
pub struct Paragraph {
    lines: Vec<Line>,
    style: Style,
    align: Align,
    wrap: bool,
    scroll: (u16, u16),
}

impl Paragraph {
    /// From a string (split at newlines) or a list of [`Line`]s.
    pub fn new(text: impl Into<Text>) -> Paragraph {
        Paragraph { lines: text.into().0, ..Paragraph::default() }
    }

    pub fn style(mut self, s: Style) -> Paragraph {
        self.style = s;
        self
    }

    pub fn align(mut self, a: Align) -> Paragraph {
        self.align = a;
        self
    }

    /// Break long lines at the right edge instead of cutting them.
    pub fn wrap(mut self, on: bool) -> Paragraph {
        self.wrap = on;
        self
    }

    /// Skip this many rows and columns (columns apply to unwrapped, left-aligned text).
    pub fn scroll(mut self, rows: u16, cols: u16) -> Paragraph {
        self.scroll = (rows, cols);
        self
    }
}

/// Text for a [`Paragraph`]: lines.
pub struct Text(pub Vec<Line>);

impl From<&str> for Text {
    fn from(s: &str) -> Text {
        Text(s.split('\n').map(Line::from).collect())
    }
}

impl From<String> for Text {
    fn from(s: String) -> Text {
        Text::from(s.as_str())
    }
}

impl From<Vec<Line>> for Text {
    fn from(v: Vec<Line>) -> Text {
        Text(v)
    }
}

impl From<Line> for Text {
    fn from(l: Line) -> Text {
        Text(vec![l])
    }
}

impl Widget for Paragraph {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        buf.set_style(area, self.style);
        let mut y = area.y;
        let mut skip_rows = self.scroll.0 as usize;
        'lines: for line in &self.lines {
            // Row pieces of this line: (first char, width) segments.
            let w = line.width();
            let pieces: Vec<(usize, usize)> = if self.wrap && area.width > 0 {
                let n = w.div_ceil(area.width as usize).max(1);
                (0..n).map(|i| (i * area.width as usize, area.width as usize)).collect()
            } else {
                vec![(self.scroll.1 as usize, area.width as usize)]
            };
            for (start, width) in pieces {
                if skip_rows > 0 {
                    skip_rows -= 1;
                    continue;
                }
                if y >= area.bottom() {
                    break 'lines;
                }
                let shown = w.saturating_sub(start).min(width);
                let off = match self.align {
                    Align::Left => 0,
                    Align::Center => (width - shown) / 2,
                    Align::Right => width - shown,
                };
                line.render_at(buf, area.x + off as u16, y, start, shown as u16, self.style);
                y += 1;
            }
        }
    }
}

// ---- List -----------------------------------------------------------------------------------

/// Which item is selected and where the visible window starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListState {
    pub selected: Option<usize>,
    pub offset: usize,
}

impl ListState {
    pub fn select(&mut self, i: Option<usize>) {
        self.selected = i;
    }

    /// Move the selection by `delta` (clamped to `0..len`); selects the first item if none was.
    pub fn move_by(&mut self, delta: isize, len: usize) {
        if len == 0 {
            self.selected = None;
            return;
        }
        let cur = self.selected.unwrap_or(0) as isize;
        let next = if self.selected.is_none() { 0 } else { cur + delta };
        self.selected = Some(next.clamp(0, len as isize - 1) as usize);
    }

    /// Up/Down/Home/End/PageUp/PageDown. Returns whether the key was one of them.
    pub fn handle_key(&mut self, key: Key, len: usize, page: usize) -> bool {
        match key {
            Key::Up => self.move_by(-1, len),
            Key::Down => self.move_by(1, len),
            Key::PageUp => self.move_by(-(page.max(1) as isize), len),
            Key::PageDown => self.move_by(page.max(1) as isize, len),
            Key::Home => self.selected = (len > 0).then_some(0),
            Key::End => self.selected = len.checked_sub(1),
            _ => return false,
        }
        true
    }
}

/// A scrolling list with one highlighted item.
#[derive(Clone, Debug, Default)]
pub struct List {
    items: Vec<Line>,
    style: Style,
    highlight: Style,
    symbol: String,
}

impl List {
    pub fn new<I, L>(items: I) -> List
    where
        I: IntoIterator<Item = L>,
        L: Into<Line>,
    {
        List { items: items.into_iter().map(Into::into).collect(), highlight: Style::new().reverse(), symbol: String::new(), ..List::default() }
    }

    pub fn style(mut self, s: Style) -> List {
        self.style = s;
        self
    }

    /// Style of the selected row (default: reverse video).
    pub fn highlight_style(mut self, s: Style) -> List {
        self.highlight = s;
        self
    }

    /// Text in front of the selected row (other rows get as many blanks).
    pub fn highlight_symbol(mut self, s: impl Into<String>) -> List {
        self.symbol = s.into();
        self
    }
}

impl StatefulWidget for List {
    type State = ListState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut ListState) {
        if area.is_empty() {
            return;
        }
        buf.set_style(area, self.style);
        let rows = area.height as usize;
        if let Some(s) = state.selected {
            let s = s.min(self.items.len().saturating_sub(1));
            state.selected = (!self.items.is_empty()).then_some(s);
            if s < state.offset {
                state.offset = s;
            } else if s >= state.offset + rows {
                state.offset = s + 1 - rows;
            }
        }
        state.offset = state.offset.min(self.items.len().saturating_sub(rows));
        let sym = self.symbol.chars().count() as u16;
        for (i, item) in self.items.iter().skip(state.offset).take(rows).enumerate() {
            let y = area.y + i as u16;
            let selected = state.selected == Some(state.offset + i);
            let row_style = if selected { self.style.patch(self.highlight) } else { self.style };
            buf.fill(Rect::new(area.x, y, area.width, 1), ' ', row_style);
            let mut x = area.x;
            if sym > 0 {
                let text = if selected { self.symbol.clone() } else { " ".repeat(sym as usize) };
                x = buf.set_string_within(x, y, &text, area.width, row_style);
            }
            item.render_at(buf, x, y, 0, area.right().saturating_sub(x), row_style);
        }
    }
}

// ---- Input ----------------------------------------------------------------------------------

/// What a key did to an [`Input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// Nothing the caller needs to react to (the text or cursor may have changed).
    None,
    /// Enter was pressed.
    Submit,
    /// Esc or Ctrl-C was pressed.
    Cancel,
}

/// A one-line text field: a label, the text and a cursor. Drawn in the area it is given; the
/// text scrolls sideways to keep the cursor in view.
#[derive(Clone, Debug, Default)]
pub struct Input {
    label: String,
    text: Vec<char>,
    cursor: usize,
    style: Style,
    label_style: Style,
}

impl Input {
    pub fn new(label: impl Into<String>) -> Input {
        Input { label: label.into(), label_style: Style::new().bold(), ..Input::default() }
    }

    /// Start with some text (the cursor goes to its end).
    pub fn with_text(mut self, t: &str) -> Input {
        self.text = t.chars().collect();
        self.cursor = self.text.len();
        self
    }

    pub fn style(mut self, s: Style) -> Input {
        self.style = s;
        self
    }

    pub fn label_style(mut self, s: Style) -> Input {
        self.label_style = s;
        self
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn set_label(&mut self, l: impl Into<String>) {
        self.label = l.into();
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Edit with a key: characters, Backspace, Delete, Left/Right, Home/End (also Ctrl-A/E),
    /// Ctrl-U (clear before the cursor), Ctrl-K (clear after it).
    pub fn handle_key(&mut self, key: Key) -> InputEvent {
        match key {
            Key::Enter => return InputEvent::Submit,
            Key::Esc | Key::Ctrl('c') => return InputEvent::Cancel,
            Key::Char(c) if !c.is_control() => {
                self.text.insert(self.cursor, c);
                self.cursor += 1;
            }
            Key::Tab => {}
            Key::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
            }
            Key::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            Key::Home | Key::Ctrl('a') => self.cursor = 0,
            Key::End | Key::Ctrl('e') => self.cursor = self.text.len(),
            Key::Ctrl('u') => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
            }
            Key::Ctrl('k') => self.text.truncate(self.cursor),
            _ => {}
        }
        InputEvent::None
    }

    /// First character shown, for a text field `width` cells wide.
    fn scroll_for(&self, width: usize) -> usize {
        let avail = width.saturating_sub(self.label.chars().count());
        (self.cursor + 1).saturating_sub(avail.max(1))
    }

    /// Where the cursor is on screen when drawn in `area`.
    pub fn cursor_position(&self, area: Rect) -> (u16, u16) {
        let label = self.label.chars().count();
        let x = label + self.cursor - self.scroll_for(area.width as usize);
        (area.x + (x as u16).min(area.width.saturating_sub(1)), area.y)
    }
}

impl Widget for &Input {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        buf.fill(Rect::new(area.x, area.y, area.width, 1), ' ', self.style);
        let x = buf.set_string_within(area.x, area.y, &self.label, area.width, self.style.patch(self.label_style));
        let scroll = self.scroll_for(area.width as usize);
        let text: String = self.text.iter().skip(scroll).collect();
        buf.set_string_within(x, area.y, &text, area.right().saturating_sub(x), self.style);
    }
}

// ---- Key hints ------------------------------------------------------------------------------

/// A table of keyboard shortcuts in the style of nano's help bar: the key in reverse video,
/// then its description. Fills the given rows evenly.
#[derive(Clone, Debug, Default)]
pub struct KeyHints<'a> {
    items: Vec<(&'a str, &'a str)>,
    key_style: Style,
    style: Style,
}

impl<'a> KeyHints<'a> {
    pub fn new(items: &[(&'a str, &'a str)]) -> KeyHints<'a> {
        KeyHints { items: items.to_vec(), key_style: Style::new().reverse(), style: Style::new() }
    }

    pub fn style(mut self, s: Style) -> Self {
        self.style = s;
        self
    }

    pub fn key_style(mut self, s: Style) -> Self {
        self.key_style = s;
        self
    }
}

impl Widget for KeyHints<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() || self.items.is_empty() {
            return;
        }
        buf.fill(area, ' ', self.style);
        let per_row = self.items.len().div_ceil(area.height as usize);
        let col_w = area.width as usize / per_row;
        for (i, (key, label)) in self.items.iter().enumerate() {
            let (row, col) = (i / per_row, i % per_row);
            let x = area.x + (col * col_w) as u16;
            let y = area.y + row as u16;
            let room = col_w.min((area.right() - x) as u16 as usize) as u16;
            let after = buf.set_string_within(x, y, key, room, self.style.patch(self.key_style));
            let used = after - x;
            if room > used + 1 {
                buf.set_string_within(after + 1, y, label, room - used - 1, self.style);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    fn render<W: Widget>(w: W, width: u16, height: u16) -> Buffer {
        let mut b = Buffer::new(width, height);
        let area = b.area();
        w.render(area, &mut b);
        b
    }

    fn rows(b: &Buffer) -> Vec<String> {
        (0..b.height()).map(|y| b.row_text(y)).collect()
    }

    #[test]
    fn block_border_and_title() {
        let b = render(Block::new().title("Hi"), 10, 3);
        assert_eq!(rows(&b), vec!["+ Hi ----+", "|        |", "+--------+"]);
    }

    #[test]
    fn block_inner() {
        assert_eq!(Block::new().inner(Rect::new(0, 0, 10, 5)), Rect::new(1, 1, 8, 3));
        assert_eq!(Block::plain().inner(Rect::new(0, 0, 10, 5)), Rect::new(0, 0, 10, 5));
    }

    #[test]
    fn paragraph_align_and_clip() {
        let b = render(Paragraph::new("ab\nxyz123456").align(Align::Right), 6, 3);
        assert_eq!(rows(&b), vec!["    ab", "xyz123", "      "]);
        let b = render(Paragraph::new("ab").align(Align::Center), 6, 1);
        assert_eq!(rows(&b), vec!["  ab  "]);
    }

    #[test]
    fn paragraph_wrap_and_scroll() {
        let b = render(Paragraph::new("abcdefgh").wrap(true), 3, 3);
        assert_eq!(rows(&b), vec!["abc", "def", "gh "]);
        let b = render(Paragraph::new("l1\nl2\nl3").scroll(1, 0), 3, 2);
        assert_eq!(rows(&b), vec!["l2 ", "l3 "]);
    }

    #[test]
    fn list_scrolls_to_selection() {
        let mut st = ListState::default();
        st.select(Some(5));
        let mut b = Buffer::new(8, 3);
        List::new((0..10).map(|i| format!("item{i}"))).highlight_symbol("> ").render(b.area(), &mut b, &mut st);
        assert_eq!(rows(&b), vec!["  item3 ", "  item4 ", "> item5 "]);
        assert_eq!(st.offset, 3);
        assert!(b.get(0, 2).unwrap().style.modifier.contains(crate::style::Modifier::REVERSE));
    }

    #[test]
    fn list_state_keys() {
        let mut st = ListState::default();
        assert!(st.handle_key(Key::Down, 3, 2));
        assert_eq!(st.selected, Some(0));
        st.handle_key(Key::Down, 3, 2);
        st.handle_key(Key::PageDown, 3, 5);
        assert_eq!(st.selected, Some(2));
        st.handle_key(Key::Home, 3, 2);
        assert_eq!(st.selected, Some(0));
        assert!(!st.handle_key(Key::Char('x'), 3, 2));
        st.handle_key(Key::Up, 0, 2);
        assert_eq!(st.selected, None);
    }

    #[test]
    fn input_editing() {
        let mut i = Input::new("Find: ");
        for c in "abc".chars() {
            i.handle_key(Key::Char(c));
        }
        i.handle_key(Key::Left);
        i.handle_key(Key::Char('X'));
        assert_eq!(i.text(), "abXc");
        i.handle_key(Key::Backspace);
        i.handle_key(Key::Delete);
        assert_eq!(i.text(), "ab");
        assert_eq!(i.handle_key(Key::Enter), InputEvent::Submit);
        assert_eq!(i.handle_key(Key::Esc), InputEvent::Cancel);
        i.handle_key(Key::Home);
        i.handle_key(Key::Ctrl('k'));
        assert!(i.is_empty());
    }

    #[test]
    fn input_scrolls_with_cursor() {
        let i = Input::new("> ").with_text("0123456789");
        let b = render(&i, 8, 1);
        assert_eq!(rows(&b), vec!["> 56789 "]);
        assert_eq!(i.cursor_position(Rect::new(0, 0, 8, 1)), (7, 0));
    }

    #[test]
    fn hints_layout() {
        let b = render(KeyHints::new(&[("^O", "Save"), ("^X", "Exit"), ("^W", "Find"), ("^K", "Cut")]), 20, 2);
        assert_eq!(rows(&b), vec!["^O Save   ^X Exit   ", "^W Find   ^K Cut    "]);
        assert!(b.get(0, 0).unwrap().style.modifier.contains(crate::style::Modifier::REVERSE));
        assert_eq!(b.get(3, 0).unwrap().style.fg, None);
        let _ = Color::Red;
    }
}
