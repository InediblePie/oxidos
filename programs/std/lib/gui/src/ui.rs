//! Widgets, immediate mode: there are no widget objects. Each frame the program calls what it
//! wants to show, in order, and a call answers whether the user just used it.
//!
//! Widgets are laid out top to bottom; inside [`Ui::row`] left to right. The widgets whose names
//! end in `_at` go exactly where they are told, for toolbars, sidebars and dialogs.

use crate::Rect;
use crate::canvas::{Canvas, fade, rgb, rgba};
use crate::font::{Face, Fonts};
use crate::icons::{self, Icon};
use crate::keys::{Key, Mods, parse_mods};
use crate::theme;

const PAD: i32 = 16;
const GAP: i32 = 8;
/// Widgets in a row are centred on a line this high (a button's height).
const ROW: i32 = 32;
const SCROLLBAR: i32 = 10;
/// Lines or rows a notch of the wheel moves.
const WHEEL: i32 = 3;

/// The pointer and keys as of this frame.
#[derive(Clone, Default, Debug)]
pub struct Input {
    pub x: i32,
    pub y: i32,
    /// The pointer is over the window.
    pub inside: bool,
    /// The left button is held.
    pub down: bool,
    /// It went down, or came up, since the last frame.
    pub pressed: bool,
    pub released: bool,
    /// The press was the second of a double click.
    pub double: bool,
    /// The right button went down.
    pub right_pressed: bool,
    /// Wheel notches, positive towards the user.
    pub scroll: i32,
    /// Terminal input typed since the last frame.
    pub keys: Vec<u8>,
    /// Text that was asked for from the clipboard.
    pub paste: Option<String>,
    pub focused: bool,
}

/// What widgets remember between frames, and what they ask of the window.
#[derive(Default, Debug)]
pub struct Memory {
    /// The widget the button went down on.
    active: u64,
    /// The text field with the keyboard, its cursor, and whether this frame has shown it.
    focus: u64,
    cursor: usize,
    focus_seen: bool,
    /// The next text field takes the keyboard.
    grab: bool,
    /// Where on its thumb a scrollbar is being held.
    thumb: i32,
    /// To put on the clipboard.
    pub(crate) copy: Option<String>,
    pub(crate) want_paste: bool,
    pub(crate) prefs_changed: bool,
}

/// How a [`Ui::button_at`] looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Normal,
    /// The thing most likely wanted.
    Primary,
    Danger,
    /// No background until pointed at.
    Flat,
    /// Flat, and the chosen one of several.
    Chosen,
    Disabled,
}

/// How far a list or a text is scrolled, in pixels.
#[derive(Clone, Copy, Default, Debug)]
pub struct Scroll {
    pub offset: i32,
    /// Bring this row into view at the next frame.
    pub reveal: Option<usize>,
}

/// What happened in a [`Ui::list_at`].
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ListEvent {
    pub clicked: Option<usize>,
    /// Double-clicked.
    pub activated: Option<usize>,
    /// The right button went down: on a row, or (with `None`) below the rows.
    pub context: Option<Option<usize>>,
}

/// A row being drawn by [`Ui::list_at`].
#[derive(Clone, Copy)]
pub struct Row {
    pub index: usize,
    pub rect: Rect,
    pub hovered: bool,
}

/// One line of a [`Menu`].
#[derive(Clone, Debug)]
pub struct Item {
    pub text: String,
    pub icon: Option<Icon>,
    pub enabled: bool,
    /// Written at the right, such as a shortcut.
    pub hint: &'static str,
}

impl Item {
    pub fn new(text: &str) -> Item {
        Item { text: text.to_string(), icon: None, enabled: true, hint: "" }
    }

    pub fn icon(mut self, icon: Icon) -> Item {
        self.icon = Some(icon);
        self
    }

    pub fn hint(mut self, hint: &'static str) -> Item {
        self.hint = hint;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Item {
        self.enabled = enabled;
        self
    }
}

/// A menu that opens where the right button went down. The program keeps it while it is open,
/// calls [`Ui::shield_all`] before drawing anything else and [`Ui::menu`] last.
#[derive(Clone, Debug)]
pub struct Menu {
    pub x: i32,
    pub y: i32,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    Open,
    /// Dismissed without a choice.
    Closed,
    Picked(usize),
}

pub struct Ui<'a> {
    pub canvas: Canvas<'a>,
    pub fonts: &'a Fonts,
    pub input: &'a Input,
    memory: &'a mut Memory,
    x: i32,
    y: i32,
    width: i32,
    /// Where the flow of widgets ends.
    bottom: i32,
    /// Inside a row: where the next widget goes and the tallest so far.
    row: Option<(i32, i32)>,
    next_id: u64,
    /// The pointer is not to be seen there: something is on top.
    shield: bool,
    /// Something changed after part of the frame was drawn: draw another.
    pub(crate) repaint: bool,
}

impl<'a> Ui<'a> {
    pub fn new(mut canvas: Canvas<'a>, fonts: &'a Fonts, input: &'a Input, memory: &'a mut Memory) -> Ui<'a> {
        canvas.fill(canvas.bounds(), theme::WINDOW);
        let width = canvas.bounds().w - 2 * PAD;
        let bottom = canvas.bounds().h - PAD;
        // A field that was not shown last frame has lost the keyboard.
        if !std::mem::take(&mut memory.focus_seen) {
            memory.focus = 0;
        }
        Ui { canvas, fonts, input, memory, x: PAD, y: PAD, width, bottom, row: None, next_id: 1, shield: false, repaint: false }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Space for a widget `w` wide and `h` high.
    fn place(&mut self, w: i32, h: i32) -> Rect {
        match &mut self.row {
            Some((x, tallest)) => {
                let r = Rect::new(*x, self.y + (ROW - h).max(0) / 2, w, h);
                *x += w + GAP;
                *tallest = (*tallest).max(h.max(ROW));
                r
            }
            None => {
                let r = Rect::new(self.x, self.y, w.min(self.width), h);
                self.y += h + GAP;
                r
            }
        }
    }

    /// The width left for the next widget.
    pub fn available_width(&self) -> i32 {
        match self.row {
            Some((x, _)) => (self.x + self.width - x).max(0),
            None => self.width,
        }
    }

    /// The height left below what has been placed.
    pub fn available_height(&self) -> i32 {
        (self.bottom - self.y).max(0)
    }

    /// Lay the widgets of `f` out inside `rect`, then go on where the flow was.
    pub fn at(&mut self, rect: Rect, f: impl FnOnce(&mut Ui)) {
        let outer = (self.x, self.y, self.width, self.bottom, self.row.take());
        (self.x, self.y, self.width, self.bottom) = (rect.x, rect.y, rect.w, rect.bottom());
        f(self);
        (self.x, self.y, self.width, self.bottom, self.row) = outer;
    }

    pub fn row(&mut self, f: impl FnOnce(&mut Ui)) {
        let outer = self.row.replace((self.x, 0));
        f(self);
        let (_, tallest) = self.row.take().unwrap_or_default();
        self.row = outer;
        if tallest > 0 {
            self.y += tallest + GAP;
        }
    }

    // ---- The pointer and keys -------------------------------------------------------------

    /// The pointer is over `r` (and nothing is on top of it).
    pub fn hovering(&self, r: Rect) -> bool {
        !self.shield && self.input.inside && r.contains(self.input.x, self.input.y)
    }

    pub fn pressed_in(&self, r: Rect) -> bool {
        self.input.pressed && self.hovering(r)
    }

    pub fn right_pressed_in(&self, r: Rect) -> bool {
        self.input.right_pressed && self.hovering(r)
    }

    /// Something covers the window: what is drawn from now on does not react.
    pub fn shield_all(&mut self) {
        self.shield = true;
    }

    /// A text field has the keyboard, so keys are not shortcuts.
    pub fn typing(&self) -> bool {
        self.memory.focus != 0
    }

    /// The keys typed this frame.
    pub fn keys(&self) -> Vec<(Key, Mods)> {
        if self.shield { Vec::new() } else { parse_mods(&self.input.keys) }
    }

    /// Track a press that starts on `r`: (hovered, held, clicked).
    pub fn interact_at(&mut self, id: u64, r: Rect) -> (bool, bool, bool) {
        let hovered = self.hovering(r);
        if self.input.pressed && hovered {
            self.memory.active = id;
        }
        let held = self.memory.active == id && self.input.down;
        let clicked = self.memory.active == id && self.input.released && hovered;
        if self.memory.active == id && self.input.released {
            self.memory.active = 0;
        }
        self.repaint |= clicked;
        (hovered, held, clicked)
    }

    /// An identity for [`Ui::interact_at`], in the order of the calls.
    pub fn widget_id(&mut self) -> u64 {
        self.id()
    }

    pub fn repaint(&mut self) {
        self.repaint = true;
    }

    // ---- The clipboard and preferences ----------------------------------------------------

    pub fn copy(&mut self, text: String) {
        self.memory.copy = Some(text);
    }

    /// Ask for the clipboard's text; it arrives as `input.paste` in a later frame.
    pub fn request_paste(&mut self) {
        self.memory.want_paste = true;
    }

    /// Tell the other windows to read the preferences again.
    pub fn prefs_changed(&mut self) {
        self.memory.prefs_changed = true;
        self.repaint = true;
    }

    // ---- Text -----------------------------------------------------------------------------

    fn text_line(&mut self, text: &str, face: Face, size: u16, color: u32) {
        let w = self.fonts.width(text, face, size);
        let h = self.fonts.line_height(face, size);
        let r = self.place(w, h);
        let fonts = self.fonts;
        self.canvas.clipped(r, |c| {
            fonts.draw(c, r.x, r.y, text, face, size, color);
        });
    }

    pub fn heading(&mut self, text: &str) {
        self.text_line(text, Face::Bold, theme::FONT_HEADING, theme::TEXT);
    }

    pub fn label(&mut self, text: &str) {
        self.text_line(text, Face::Regular, theme::FONT, theme::TEXT);
    }

    /// Secondary text.
    pub fn dim(&mut self, text: &str) {
        self.text_line(text, Face::Regular, theme::FONT_SMALL, theme::DIM);
    }

    pub fn colored(&mut self, text: &str, color: u32) {
        self.text_line(text, Face::Bold, theme::FONT, color);
    }

    pub fn mono(&mut self, text: &str) {
        self.text_line(text, Face::Mono, theme::FONT_SMALL, theme::TEXT);
    }

    /// Text in `r`, cut short with an ellipsis, centred on its height.
    pub fn text_at(&mut self, r: Rect, text: &str, face: Face, size: u16, color: u32) {
        let shown = self.fonts.fit(text, face, size, r.w);
        let y = r.y + (r.h - self.fonts.line_height(face, size)) / 2;
        let fonts = self.fonts;
        self.canvas.clipped(r, |c| {
            fonts.draw(c, r.x, y, &shown, face, size, color);
        });
    }

    /// Text that ends at the right of `r`.
    pub fn text_right(&mut self, r: Rect, text: &str, face: Face, size: u16, color: u32) {
        let w = self.fonts.width(text, face, size).min(r.w);
        self.text_at(Rect::new(r.right() - w, r.y, w, r.h), text, face, size, color);
    }

    // ---- Buttons and choices --------------------------------------------------------------

    fn paint_button(&mut self, r: Rect, look: Look, hovered: bool, held: bool) -> u32 {
        let white = rgb(255, 255, 255);
        let (fill, edge, ink) = match look {
            Look::Disabled => (Some(theme::SURFACE), None, theme::DIM),
            Look::Primary => (Some(if held || hovered { theme::accent() } else { theme::accent_dark() }), None, white),
            Look::Danger => (Some(if held || hovered { theme::BAD } else { rgb(0xB0, 0x46, 0x4C) }), None, white),
            Look::Normal => {
                let fill = match (held, hovered) {
                    (true, _) => theme::accent_dark(),
                    (false, true) => theme::SURFACE_HOVER,
                    _ => theme::SURFACE,
                };
                (Some(fill), Some(if hovered { theme::accent() } else { theme::BORDER }), theme::TEXT)
            }
            Look::Flat => (hovered.then_some(if held { theme::accent_dark() } else { theme::SURFACE_HOVER }), None, theme::TEXT),
            Look::Chosen => (Some(theme::accent_dark()), None, white),
        };
        if let Some(fill) = fill {
            self.canvas.rounded(r, theme::RADIUS, fill);
        }
        if let Some(edge) = edge {
            self.canvas.outline(r, theme::RADIUS, edge);
        }
        ink
    }

    /// A button of a given size with `text` in the middle, and a picture before it if wanted.
    pub fn button_at(&mut self, r: Rect, icon: Option<Icon>, text: &str, look: Look) -> bool {
        let id = self.id();
        let (hovered, held, clicked) = self.interact_at(id, r);
        let enabled = look != Look::Disabled;
        let ink = self.paint_button(r, look, hovered && enabled, held && enabled);
        let size = if r.h < 28 { theme::FONT_SMALL } else { theme::FONT };
        let picture = if icon.is_some() { 18 } else { 0 };
        let gap = if icon.is_some() && !text.is_empty() { 7 } else { 0 };
        let wide = self.fonts.width(text, Face::Regular, size).min((r.w - picture - gap - 8).max(0));
        let x = r.x + (r.w - wide - picture - gap) / 2;
        if let Some(icon) = icon {
            icons::draw(&mut self.canvas, icon, Rect::new(x, r.y + (r.h - 18) / 2, 18, 18), ink);
        }
        if !text.is_empty() {
            self.text_at(Rect::new(x + picture + gap, r.y, wide + 1, r.h), text, Face::Regular, size, ink);
        }
        clicked && enabled
    }

    /// A square button with a picture.
    pub fn tool_at(&mut self, r: Rect, icon: Icon, enabled: bool) -> bool {
        if enabled {
            return self.button_at(r, Some(icon), "", Look::Flat);
        }
        // Only the picture, faint: a filled box would look like something to press.
        let _ = self.id();
        icons::draw(&mut self.canvas, icon, Rect::new(r.x + (r.w - 18) / 2, r.y + (r.h - 18) / 2, 18, 18), fade(theme::DIM, 120));
        false
    }

    fn button_size(&self, text: &str) -> (i32, i32) {
        (self.fonts.width(text, Face::Regular, theme::FONT) + 28, self.fonts.line_height(Face::Regular, theme::FONT) + 14)
    }

    pub fn button(&mut self, text: &str) -> bool {
        self.styled_button(text, Look::Normal)
    }

    pub fn styled_button(&mut self, text: &str, look: Look) -> bool {
        let (w, h) = self.button_size(text);
        let r = self.place(w, h);
        self.button_at(r, None, text, look)
    }

    /// One of several, side by side; true when the user picked another.
    pub fn segmented(&mut self, names: &[&str], chosen: &mut usize) -> bool {
        let widths: Vec<i32> = names.iter().map(|n| self.fonts.width(n, Face::Regular, theme::FONT) + 28).collect();
        let r = self.place(widths.iter().sum::<i32>() + 4, 32);
        self.canvas.rounded(r, theme::RADIUS, theme::WELL);
        let mut x = r.x + 2;
        let before = *chosen;
        for (i, (name, w)) in names.iter().zip(widths).enumerate() {
            let look = if i == *chosen { Look::Chosen } else { Look::Flat };
            if self.button_at(Rect::new(x, r.y + 2, w, 28), None, name, look) {
                *chosen = i;
            }
            x += w;
        }
        before != *chosen
    }

    /// Tabs across `r`; true when the user picked another.
    pub fn tabs_at(&mut self, r: Rect, names: &[&str], chosen: &mut usize) -> bool {
        self.canvas.fill(r, theme::SIDEBAR);
        self.canvas.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), theme::BORDER);
        let before = *chosen;
        let mut x = r.x + 8;
        for (i, name) in names.iter().enumerate() {
            let w = self.fonts.width(name, Face::Bold, theme::FONT) + 30;
            let tab = Rect::new(x, r.y, w, r.h);
            let id = self.id();
            let (hovered, _, clicked) = self.interact_at(id, tab);
            if clicked {
                *chosen = i;
            }
            let on = i == *chosen;
            if on {
                self.canvas.fill(Rect::new(tab.x + 8, tab.bottom() - 3, tab.w - 16, 3), theme::accent());
            }
            let ink = if on || hovered { theme::TEXT } else { theme::DIM };
            self.text_at(Rect::new(tab.x + 15, tab.y, tab.w - 15, tab.h), name, Face::Bold, theme::FONT, ink);
            x += w;
        }
        before != *chosen
    }

    /// True when the user just toggled it.
    pub fn checkbox(&mut self, text: &str, value: &mut bool) -> bool {
        let id = self.id();
        let h = self.fonts.line_height(Face::Regular, theme::FONT).max(20);
        let w = 28 + self.fonts.width(text, Face::Regular, theme::FONT);
        let r = self.place(w, h);
        let (hovered, _, clicked) = self.interact_at(id, r);
        if clicked {
            *value = !*value;
        }
        let b = Rect::new(r.x, r.y + (h - 18) / 2, 18, 18);
        self.canvas.rounded(b, 5, if *value { theme::accent() } else { theme::SURFACE });
        self.canvas.outline(b, 5, if hovered { theme::accent() } else { theme::BORDER });
        if *value {
            let white = rgb(255, 255, 255);
            let (x, y) = (b.x as f32, b.y as f32);
            self.canvas.line((x + 4.0, y + 9.5), (x + 7.5, y + 13.0), 2.0, white);
            self.canvas.line((x + 7.5, y + 13.0), (x + 14.0, y + 5.5), 2.0, white);
        }
        self.fonts.draw(&mut self.canvas, r.x + 28, r.y + (h - self.fonts.line_height(Face::Regular, theme::FONT)) / 2, text, Face::Regular, theme::FONT, theme::TEXT);
        clicked
    }

    /// A value from 0 to 1; true while the user changes it.
    pub fn slider(&mut self, value: &mut f32) -> bool {
        let id = self.id();
        let r = self.place(self.available_width().min(260), 22);
        let (hovered, held, _) = self.interact_at(id, r);
        let before = *value;
        if held || (self.input.pressed && hovered) {
            *value = ((self.input.x - r.x - 9) as f32 / (r.w - 18).max(1) as f32).clamp(0.0, 1.0);
        }
        let track = Rect::new(r.x, r.y + 8, r.w, 6);
        self.canvas.rounded(track, 3, theme::SURFACE);
        let at = r.x + 9 + (*value * (r.w - 18) as f32) as i32;
        self.canvas.rounded(Rect::new(r.x, r.y + 8, at - r.x, 6), 3, theme::accent());
        self.canvas.circle(at as f32, (r.y + 11) as f32, if held || hovered { 9.0 } else { 8.0 }, theme::TEXT);
        *value != before
    }

    /// A bar filled to `fraction`, with `text` on it.
    pub fn progress(&mut self, fraction: f32, text: &str, color: u32) {
        let h = self.fonts.line_height(Face::Regular, theme::FONT_SMALL) + 8;
        let r = self.place(self.available_width(), h);
        self.meter_at(r, fraction, text, color);
    }

    pub fn meter_at(&mut self, r: Rect, fraction: f32, text: &str, color: u32) {
        self.canvas.rounded(r, 6, theme::SURFACE);
        let filled = (r.w as f32 * fraction.clamp(0.0, 1.0)) as i32;
        if filled > 0 {
            self.canvas.clipped(Rect::new(r.x, r.y, filled, r.h), |c| c.rounded(r, 6, fade(color, 170)));
        }
        self.text_at(Rect::new(r.x + 10, r.y, r.w - 20, r.h), text, Face::Regular, theme::FONT_SMALL, theme::TEXT);
    }

    // ---- Text fields ----------------------------------------------------------------------

    /// The next text field takes the keyboard.
    pub fn grab_keyboard(&mut self) {
        self.memory.grab = true;
    }

    pub fn release_keyboard(&mut self) {
        self.memory.focus = 0;
    }

    /// A one-line text field; true when Enter is pressed in it.
    pub fn text_field(&mut self, value: &mut String, hint: &str) -> bool {
        let h = self.fonts.line_height(Face::Regular, theme::FONT) + 14;
        let r = self.place(self.available_width().min(320), h);
        self.field_at(r, value, hint, false)
    }

    /// The same at a given place; `secret` shows dots, for passwords.
    pub fn field_at(&mut self, r: Rect, value: &mut String, hint: &str, secret: bool) -> bool {
        let id = self.id();
        let (hovered, _, _) = self.interact_at(id, r);
        if self.memory.grab && !self.shield {
            self.memory.grab = false;
            self.memory.focus = id;
            self.memory.cursor = value.chars().count();
        }
        if self.input.pressed && hovered {
            self.memory.focus = id;
            self.memory.cursor = value.chars().count();
        } else if self.input.pressed && !hovered && !self.shield && self.memory.focus == id {
            self.memory.focus = 0;
        }
        let focused = self.memory.focus == id && !self.shield;
        let mut entered = false;
        if focused {
            self.memory.focus_seen = true;
            let mut chars: Vec<char> = value.chars().collect();
            let mut cursor = self.memory.cursor.min(chars.len());
            let insert = |chars: &mut Vec<char>, cursor: &mut usize, c: char| {
                chars.insert(*cursor, c);
                *cursor += 1;
            };
            for (key, mods) in parse_mods(&self.input.keys) {
                match key {
                    Key::Char(c) => insert(&mut chars, &mut cursor, c),
                    Key::Backspace if cursor > 0 => {
                        cursor -= 1;
                        chars.remove(cursor);
                    }
                    Key::Delete if cursor < chars.len() => {
                        chars.remove(cursor);
                    }
                    Key::Left => cursor = cursor.saturating_sub(1),
                    Key::Right => cursor = (cursor + 1).min(chars.len()),
                    Key::Home | Key::Ctrl('a') => cursor = 0,
                    Key::End | Key::Ctrl('e') => cursor = chars.len(),
                    Key::Ctrl('u') => {
                        chars.clear();
                        cursor = 0;
                    }
                    Key::Ctrl('c') if !secret => self.memory.copy = Some(chars.iter().collect()),
                    Key::Ctrl('v') => self.memory.want_paste = true,
                    Key::Insert if mods.shift => self.memory.want_paste = true,
                    Key::Enter => entered = true,
                    Key::Escape => self.memory.focus = 0,
                    _ => {}
                }
            }
            if let Some(text) = &self.input.paste {
                for c in text.chars().take_while(|&c| c != '\n').filter(|c| !c.is_control()) {
                    insert(&mut chars, &mut cursor, c);
                }
            }
            self.memory.cursor = cursor;
            *value = chars.into_iter().collect();
        }
        self.canvas.rounded(r, theme::RADIUS, theme::WELL);
        self.canvas.outline(r, theme::RADIUS, if focused { theme::accent() } else { theme::BORDER });
        let fonts = self.fonts;
        let shown = if secret { "•".repeat(value.chars().count()) } else { value.clone() };
        let (text, color) = if value.is_empty() && !focused { (hint.to_string(), theme::DIM) } else { (shown, theme::TEXT) };
        let cursor = self.memory.cursor;
        let lh = fonts.line_height(Face::Regular, theme::FONT);
        let top = r.y + (r.h - lh) / 2;
        self.canvas.clipped(r.inflate(-4), |c| {
            let before: String = text.chars().take(if focused { cursor } else { 0 }).collect();
            let at = fonts.width(&before, Face::Regular, theme::FONT);
            // Keep the cursor in view.
            let shift = (at - (r.w - 24)).max(0);
            fonts.draw(c, r.x + 10 - shift, top, &text, Face::Regular, theme::FONT, color);
            if focused {
                c.fill(Rect::new(r.x + 10 - shift + at, top + 1, 2, lh - 2), theme::accent());
            }
        });
        self.repaint |= entered;
        entered
    }

    // ---- Scrolling and lists --------------------------------------------------------------

    /// A scrollbar down the right of `r` for `content` pixels of which `r.h` show; also takes
    /// the wheel. Returns the width left of the bar.
    pub fn scrollbar(&mut self, r: Rect, content: i32, scroll: &mut Scroll, step: i32) -> i32 {
        let id = self.id();
        let most = (content - r.h).max(0);
        if self.hovering(r) && self.input.scroll != 0 {
            scroll.offset += self.input.scroll * step * WHEEL;
        }
        scroll.offset = scroll.offset.clamp(0, most);
        if most == 0 {
            return r.w;
        }
        let track = Rect::new(r.right() - SCROLLBAR, r.y, SCROLLBAR, r.h);
        let thumb_h = (i64::from(r.h) * i64::from(r.h) / i64::from(content.max(1))).max(28) as i32;
        let travel = (r.h - thumb_h).max(1);
        let thumb_y = |offset: i32| r.y + (i64::from(offset) * i64::from(travel) / i64::from(most)) as i32;
        let (hovered, held, _) = self.interact_at(id, track);
        if self.input.pressed && hovered {
            let y = thumb_y(scroll.offset);
            // Outside the thumb: it comes to the pointer.
            self.memory.thumb = if (y..y + thumb_h).contains(&self.input.y) { self.input.y - y } else { thumb_h / 2 };
        }
        if held {
            let at = self.input.y - self.memory.thumb - r.y;
            scroll.offset = (i64::from(at) * i64::from(most) / i64::from(travel)).clamp(0, i64::from(most)) as i32;
        }
        let color = if held { theme::accent() } else if hovered { theme::DIM } else { theme::BORDER };
        self.canvas.rounded(Rect::new(track.x + 2, thumb_y(scroll.offset) + 2, SCROLLBAR - 4, thumb_h - 4), 3, color);
        r.w - SCROLLBAR
    }

    /// `count` rows of `height` in `r`, scrolled. `draw` paints one row; `selected` rows are
    /// highlighted.
    pub fn list_at(
        &mut self,
        r: Rect,
        scroll: &mut Scroll,
        count: usize,
        height: i32,
        selected: &dyn Fn(usize) -> bool,
        mut draw: impl FnMut(&mut Ui, Row),
    ) -> ListEvent {
        let mut event = ListEvent::default();
        self.canvas.fill(r, theme::WELL);
        let content = count as i32 * height;
        if let Some(i) = scroll.reveal.take() {
            let top = i as i32 * height;
            if top < scroll.offset {
                scroll.offset = top;
            } else if top + height > scroll.offset + r.h {
                scroll.offset = top + height - r.h;
            }
        }
        let width = self.scrollbar(r, content, scroll, height);
        let body = Rect::new(r.x, r.y, width, r.h);
        let pointed = self.hovering(body).then(|| ((self.input.y - r.y + scroll.offset) / height) as usize);
        let id = self.id();
        let (_, _, clicked) = self.interact_at(id, body);
        if clicked {
            event.clicked = pointed.filter(|&i| i < count);
        }
        if self.input.pressed && self.input.double && self.hovering(body) {
            event.activated = pointed.filter(|&i| i < count);
        }
        if self.right_pressed_in(body) {
            event.context = Some(pointed.filter(|&i| i < count));
        }
        self.repaint |= event.activated.is_some() || event.context.is_some();
        let first = (scroll.offset / height).max(0) as usize;
        let last = (first + (r.h / height) as usize + 2).min(count);
        let old = self.canvas.clip();
        self.canvas.set_clip(old.intersect(&body));
        for i in first..last {
            let rect = Rect::new(r.x, r.y + i as i32 * height - scroll.offset, width, height);
            let hovered = pointed == Some(i);
            if selected(i) {
                self.canvas.fill(rect, fade(theme::accent_dark(), 190));
            } else if hovered {
                self.canvas.fill(rect, rgba(255, 255, 255, 14));
            }
            draw(self, Row { index: i, rect, hovered });
        }
        self.canvas.set_clip(old);
        event
    }

    // ---- Menus and dialogs ----------------------------------------------------------------

    /// Draw an open menu on top of everything and see what was picked.
    pub fn menu(&mut self, menu: &Menu) -> MenuEvent {
        const ITEM: i32 = 30;
        self.shield = false;
        let wide = menu
            .items
            .iter()
            .map(|i| self.fonts.width(&i.text, Face::Regular, theme::FONT) + self.fonts.width(i.hint, Face::Regular, theme::FONT_SMALL))
            .max()
            .unwrap_or(0);
        let (w, h) = ((wide + 76).max(170), menu.items.len() as i32 * ITEM + 12);
        let bounds = self.canvas.bounds();
        let m = Rect::new(menu.x.min(bounds.w - w - 2).max(0), menu.y.min(bounds.h - h - 2).max(0), w, h);
        self.canvas.shadow(m, 10, 16, 4, 130);
        self.canvas.rounded(m, 10, rgb(0x24, 0x29, 0x39));
        self.canvas.outline(m, 10, theme::BORDER);
        let mut event = MenuEvent::Open;
        for (i, item) in menu.items.iter().enumerate() {
            let r = Rect::new(m.x + 6, m.y + 6 + i as i32 * ITEM, m.w - 12, ITEM);
            let id = self.id();
            let (hovered, _, clicked) = self.interact_at(id, r);
            if hovered && item.enabled {
                self.canvas.rounded(r, 6, theme::accent_dark());
            }
            let ink = if item.enabled { theme::TEXT } else { theme::DIM };
            if let Some(icon) = item.icon {
                icons::draw(&mut self.canvas, icon, Rect::new(r.x + 8, r.y + 6, 18, 18), ink);
            }
            self.text_at(Rect::new(r.x + 34, r.y, r.w - 34, r.h), &item.text, Face::Regular, theme::FONT, ink);
            self.text_right(Rect::new(r.x, r.y, r.w - 8, r.h), item.hint, Face::Regular, theme::FONT_SMALL, theme::DIM);
            if clicked && item.enabled {
                event = MenuEvent::Picked(i);
            }
        }
        let outside = self.input.pressed && !m.contains(self.input.x, self.input.y);
        if event == MenuEvent::Open && (outside || self.input.keys == [0x1b]) {
            event = MenuEvent::Closed;
        }
        self.repaint |= event != MenuEvent::Open;
        event
    }

    /// A box in the middle of a dimmed window, `w` by `h` inside its title; the answer is where
    /// to put its contents. Call [`Ui::shield_all`] before drawing what is behind it.
    pub fn dialog(&mut self, title: &str, w: i32, h: i32) -> Rect {
        self.shield = false;
        let bounds = self.canvas.bounds();
        self.canvas.fill(bounds, rgba(0, 0, 0, 120));
        let (w, h) = (w.min(bounds.w - 24), (h + 48).min(bounds.h - 16));
        let d = Rect::new((bounds.w - w - 32).max(0) / 2, (bounds.h - h) / 2, (w + 32).min(bounds.w), h);
        self.canvas.shadow(d, 12, 24, 6, 160);
        self.canvas.rounded(d, 12, theme::WINDOW);
        self.canvas.outline(d, 12, theme::BORDER);
        self.text_at(Rect::new(d.x + 16, d.y + 6, d.w - 32, 34), title, Face::Bold, theme::FONT + 2, theme::TEXT);
        Rect::new(d.x + 16, d.y + 44, d.w - 32, d.h - 56)
    }

    // ---- The rest -------------------------------------------------------------------------

    pub fn separator(&mut self) {
        let r = self.place(self.width, 1);
        self.canvas.fill(r, theme::BORDER);
    }

    pub fn space(&mut self, pixels: i32) {
        match &mut self.row {
            Some((x, _)) => *x += pixels,
            None => self.y += pixels,
        }
    }

    /// A blank region `w` by `h` to draw in; the answer is where it is and whether the pointer
    /// is over it.
    pub fn area(&mut self, w: i32, h: i32) -> (Rect, bool) {
        let r = self.place(w, h);
        (r, self.hovering(r))
    }
}
