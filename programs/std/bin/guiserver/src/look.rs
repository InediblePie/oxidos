//! The wallpaper and the frames around windows.

use crate::wm::{DROP, Frame, SHADOW, TITLE};
use gui::theme;
use gui::{Canvas, Face, Fonts, Rect, icons, rgb, rgba};

/// The built-in wallpapers: name, colours from top to bottom, and the soft discs on it as
/// (x and y in hundredths of the screen, radius in hundredths of its height, colour).
type Glow = (i32, i32, i32, (u8, u8, u8));
/// The soft lights of each of [`theme::WALLPAPERS`], in the same order: place and size in
/// hundredths of the screen, and colour.
const GLOWS: [[Glow; 3]; 6] = [
    [(80, 20, 60, (0x4F, 0x8B, 0xFF)), (16, 80, 50, (0xD0, 0x4F, 0xA8)), (50, 100, 40, (0x3F, 0xD0, 0xB0))],
    [(75, 30, 55, (0x30, 0x60, 0xC0)), (20, 75, 45, (0x20, 0x80, 0x90)), (55, 95, 35, (0x50, 0x40, 0xB0))],
    [(78, 75, 60, (0xF0, 0x7A, 0x30)), (18, 25, 45, (0xC0, 0x30, 0x60)), (55, 45, 30, (0xF0, 0xB0, 0x40))],
    [(70, 25, 55, (0x40, 0xB0, 0x70)), (15, 70, 50, (0x20, 0x90, 0x90)), (60, 100, 40, (0x90, 0xC0, 0x40))],
    [(75, 20, 50, (0x70, 0x80, 0xA0)), (25, 80, 50, (0x50, 0x60, 0x80)), (50, 110, 30, (0x90, 0x90, 0xB0))],
    [(0, 0, 0, (0, 0, 0)), (0, 0, 0, (0, 0, 0)), (0, 0, 0, (0, 0, 0))],
];

/// Draw the built-in wallpaper `name` (the first if there is none of that name). `bottom` is
/// the room to leave for the panel under the system's name.
pub fn wallpaper(c: &mut Canvas, fonts: &Fonts, name: &str, bottom: i32) {
    let b = c.bounds();
    let index = theme::WALLPAPERS.iter().position(|w| w.0 == name).unwrap_or(0);
    let (_, top_color, bottom_color) = theme::WALLPAPERS[index];
    c.gradient(b, 0, top_color, bottom_color);
    for &(x, y, radius, (r, g, bl)) in &GLOWS[index] {
        if radius == 0 {
            continue;
        }
        let (cx, cy, radius) = (b.w * x / 100, b.h * y / 100, b.h * radius / 100);
        for step in 0..48 {
            c.circle(cx as f32, cy as f32, (radius * (48 - step) / 48) as f32, rgba(r, g, bl, 3));
        }
    }
    signature(c, fonts, bottom);
}

fn signature(c: &mut Canvas, fonts: &Fonts, bottom: i32) {
    let b = c.bounds();
    let name = "rust_os";
    let size = 40;
    let w = fonts.width(name, Face::Bold, size);
    fonts.draw(c, b.w - w - 28, b.h - bottom - 62, name, Face::Bold, size, rgba(255, 255, 255, 60));
}

/// An image as wallpaper: scaled to cover the screen, its middle shown.
pub fn picture(c: &mut Canvas, width: usize, height: usize, pixels: &[u32]) {
    let b = c.bounds();
    let (w, h) = (width as i64, height as i64);
    // The larger of the two scales, so that no side is left bare.
    let (to_w, to_h) = if i64::from(b.w) * h > i64::from(b.h) * w {
        (b.w, (h * i64::from(b.w) / w) as i32)
    } else {
        ((w * i64::from(b.h) / h) as i32, b.h)
    };
    c.fill(b, rgb(0, 0, 0));
    c.image(Rect::new((b.w - to_w) / 2, (b.h - to_h) / 2, to_w, to_h), pixels, width, height);
}

/// Shadow, border and title bar; the content is copied in separately.
pub fn frame(c: &mut Canvas, fonts: &Fonts, f: &Frame, title: &str, focused: bool, hover: Option<usize>) {
    let outer = f.outer();
    c.shadow(outer, theme::RADIUS + 2, SHADOW, DROP, if focused { 130 } else { 70 });
    let bar = Rect::new(outer.x, outer.y, outer.w, TITLE);
    c.rounded_top(bar, theme::RADIUS + 2, if focused { theme::TITLE_ACTIVE } else { theme::TITLE_INACTIVE });
    let edge = if focused { rgb(0x4B, 0x56, 0x76) } else { theme::BORDER };
    c.fill(Rect::new(outer.x, outer.y + TITLE - 1, outer.w, 1), edge);
    c.fill(Rect::new(outer.x, outer.y + TITLE, 1, outer.h - TITLE), edge);
    c.fill(Rect::new(outer.right() - 1, outer.y + TITLE, 1, outer.h - TITLE), edge);
    c.fill(Rect::new(outer.x, outer.bottom() - 1, outer.w, 1), edge);

    let colors = [theme::BAD, theme::GOOD, theme::WARN];
    for (i, (x, y)) in f.buttons().into_iter().enumerate() {
        let lit = hover == Some(i);
        let color = if focused || lit { colors[i] } else { theme::BORDER };
        c.circle(x as f32, y as f32, 8.0, color);
        if lit {
            let ink = rgba(0, 0, 0, 170);
            let (x, y) = (x as f32, y as f32);
            match i {
                0 => {
                    c.line((x - 3.0, y - 3.0), (x + 3.0, y + 3.0), 1.6, ink);
                    c.line((x - 3.0, y + 3.0), (x + 3.0, y - 3.0), 1.6, ink);
                }
                1 => {
                    c.line((x - 3.5, y), (x + 3.5, y), 1.6, ink);
                    c.line((x, y - 3.5), (x, y + 3.5), 1.6, ink);
                }
                _ => c.line((x - 3.5, y), (x + 3.5, y), 1.6, ink),
            }
        }
    }

    icons::draw(c, f.icon, Rect::new(outer.x + 11, outer.y + (TITLE - 18) / 2, 18, 18), if focused { theme::TEXT } else { theme::DIM });
    let room = (outer.w - 126).max(0);
    let text = fonts.fit(title, Face::Bold, theme::FONT_SMALL + 1, room);
    let ink = if focused { theme::TEXT } else { theme::DIM };
    let y = outer.y + (TITLE - fonts.line_height(Face::Bold, theme::FONT_SMALL + 1)) / 2;
    fonts.draw(c, outer.x + 37, y, &text, Face::Bold, theme::FONT_SMALL + 1, ink);
}
