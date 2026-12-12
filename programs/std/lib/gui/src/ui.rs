//! Widgets, immediate mode: there are no widget objects. Each frame the program calls what it
//! wants to show, in order, and a call answers whether the user just used it.
//!
//! Widgets are laid out top to bottom; inside [`Ui::row`] left to right.

use crate::Rect;
use crate::canvas::{Canvas, fade, rgb};
use crate::font::{Face, Fonts};
use crate::theme;

const PAD: i32 = 16;
const GAP: i32 = 8;
/// Widgets in a row are centred on a line this high (a button's height).
const ROW: i32 = 32;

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
    /// Wheel notches, positive towards the user.
    pub scroll: i32,
    /// Terminal input typed since the last frame.
    pub keys: Vec<u8>,
    pub focused: bool,
}

/// What widgets remember between frames.
#[derive(Default, Debug)]
pub struct Memory {
    /// The widget the button went down on.
    active: u64,
    /// The text field with the keyboard.
    focus: u64,
}

pub struct Ui<'a> {
    pub canvas: Canvas<'a>,
    pub fonts: &'a Fonts,
    pub input: &'a Input,
    memory: &'a mut Memory,
    x: i32,
    y: i32,
    width: i32,
    /// Inside a row: where the next widget goes and the tallest so far.
    row: Option<(i32, i32)>,
    next_id: u64,
    /// Something changed after part of the frame was drawn: draw another.
    pub(crate) repaint: bool,
}

impl<'a> Ui<'a> {
    pub fn new(mut canvas: Canvas<'a>, fonts: &'a Fonts, input: &'a Input, memory: &'a mut Memory) -> Ui<'a> {
        canvas.fill(canvas.bounds(), theme::WINDOW);
        let width = canvas.bounds().w - 2 * PAD;
        Ui { canvas, fonts, input, memory, x: PAD, y: PAD, width, row: None, next_id: 1, repaint: false }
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
        (self.canvas.bounds().h - PAD - self.y).max(0)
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

    /// Track a press that starts on `r`: (hovered, held, clicked).
    fn interact(&mut self, id: u64, r: Rect) -> (bool, bool, bool) {
        let hovered = self.input.inside && r.contains(self.input.x, self.input.y);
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

    pub fn button(&mut self, text: &str) -> bool {
        let id = self.id();
        let w = self.fonts.width(text, Face::Regular, theme::FONT) + 28;
        let h = self.fonts.line_height(Face::Regular, theme::FONT) + 14;
        let r = self.place(w, h);
        let (hovered, held, clicked) = self.interact(id, r);
        let fill = match (held, hovered) {
            (true, _) => theme::ACCENT_DARK,
            (false, true) => theme::SURFACE_HOVER,
            _ => theme::SURFACE,
        };
        self.canvas.rounded(r, theme::RADIUS, fill);
        self.canvas.outline(r, theme::RADIUS, if hovered { theme::ACCENT } else { theme::BORDER });
        self.fonts.draw(&mut self.canvas, r.x + 14, r.y + 7, text, Face::Regular, theme::FONT, theme::TEXT);
        clicked
    }

    /// True when the user just toggled it.
    pub fn checkbox(&mut self, text: &str, value: &mut bool) -> bool {
        let id = self.id();
        let h = self.fonts.line_height(Face::Regular, theme::FONT).max(20);
        let w = 28 + self.fonts.width(text, Face::Regular, theme::FONT);
        let r = self.place(w, h);
        let (hovered, _, clicked) = self.interact(id, r);
        if clicked {
            *value = !*value;
        }
        let b = Rect::new(r.x, r.y + (h - 18) / 2, 18, 18);
        self.canvas.rounded(b, 5, if *value { theme::ACCENT } else { theme::SURFACE });
        self.canvas.outline(b, 5, if hovered { theme::ACCENT } else { theme::BORDER });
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
        let (hovered, held, _) = self.interact(id, r);
        let before = *value;
        if held || (self.input.pressed && hovered) {
            *value = ((self.input.x - r.x - 9) as f32 / (r.w - 18).max(1) as f32).clamp(0.0, 1.0);
        }
        let track = Rect::new(r.x, r.y + 8, r.w, 6);
        self.canvas.rounded(track, 3, theme::SURFACE);
        let at = r.x + 9 + (*value * (r.w - 18) as f32) as i32;
        self.canvas.rounded(Rect::new(r.x, r.y + 8, at - r.x, 6), 3, theme::ACCENT);
        self.canvas.circle(at as f32, (r.y + 11) as f32, if held || hovered { 9.0 } else { 8.0 }, theme::TEXT);
        *value != before
    }

    /// A bar filled to `fraction`, with `text` on it.
    pub fn progress(&mut self, fraction: f32, text: &str, color: u32) {
        let h = self.fonts.line_height(Face::Regular, theme::FONT_SMALL) + 8;
        let r = self.place(self.available_width(), h);
        self.canvas.rounded(r, 6, theme::SURFACE);
        let filled = (r.w as f32 * fraction.clamp(0.0, 1.0)) as i32;
        let fonts = self.fonts;
        if filled > 0 {
            self.canvas.clipped(Rect::new(r.x, r.y, filled, r.h), |c| c.rounded(r, 6, fade(color, 170)));
        }
        fonts.draw(&mut self.canvas, r.x + 10, r.y + 4, text, Face::Regular, theme::FONT_SMALL, theme::TEXT);
    }

    /// A one-line text field; true when Enter is pressed in it.
    pub fn text_field(&mut self, value: &mut String, hint: &str) -> bool {
        let id = self.id();
        let h = self.fonts.line_height(Face::Regular, theme::FONT) + 14;
        let r = self.place(self.available_width().min(320), h);
        let (_, _, clicked) = self.interact(id, r);
        if clicked {
            self.memory.focus = id;
        } else if self.input.pressed && !r.contains(self.input.x, self.input.y) && self.memory.focus == id {
            self.memory.focus = 0;
        }
        let focused = self.memory.focus == id;
        let mut entered = false;
        if focused {
            for key in crate::keys::parse(&self.input.keys) {
                match key {
                    crate::Key::Char(c) => value.push(c),
                    crate::Key::Backspace => {
                        value.pop();
                    }
                    crate::Key::Ctrl('u') => value.clear(),
                    crate::Key::Enter => entered = true,
                    crate::Key::Escape => self.memory.focus = 0,
                    _ => {}
                }
            }
        }
        self.canvas.rounded(r, theme::RADIUS, theme::SURFACE);
        self.canvas.outline(r, theme::RADIUS, if focused { theme::ACCENT } else { theme::BORDER });
        let fonts = self.fonts;
        let (text, color) = if value.is_empty() && !focused { (hint, theme::DIM) } else { (value.as_str(), theme::TEXT) };
        self.canvas.clipped(r.inflate(-4), |c| {
            // Keep the end of a long text in view.
            let shift = (fonts.width(text, Face::Regular, theme::FONT) - (r.w - 24)).max(0);
            let w = fonts.draw(c, r.x + 10 - shift, r.y + 7, text, Face::Regular, theme::FONT, color);
            if focused {
                c.fill(Rect::new(r.x + 11 - shift + if value.is_empty() { 0 } else { w }, r.y + 8, 2, h - 16), theme::ACCENT);
            }
        });
        self.repaint |= entered;
        entered
    }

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
        (r, self.input.inside && r.contains(self.input.x, self.input.y))
    }
}
