//! What the server draws itself: the wallpaper, window frames, the panel and its menu.

use crate::wm::{DROP, Frame, SHADOW, TITLE};
use gui::theme;
use gui::{Canvas, Face, Fonts, Rect, rgb, rgba};

pub const PANEL: i32 = 46;
const ITEM: i32 = 36;

pub fn wallpaper(c: &mut Canvas, fonts: &Fonts) {
    let b = c.bounds();
    c.gradient(b, 0, rgb(0x17, 0x1C, 0x3A), rgb(0x3A, 0x1E, 0x4F));
    // Soft discs of colour, as large as the screen is.
    let glow = |c: &mut Canvas, cx: i32, cy: i32, radius: i32, r: u8, g: u8, bl: u8| {
        for step in 0..48 {
            c.circle(cx as f32, cy as f32, (radius * (48 - step) / 48) as f32, rgba(r, g, bl, 3));
        }
    };
    glow(c, b.w * 4 / 5, b.h / 5, b.h * 3 / 5, 0x4F, 0x8B, 0xFF);
    glow(c, b.w / 6, b.h * 4 / 5, b.h / 2, 0xD0, 0x4F, 0xA8);
    glow(c, b.w / 2, b.h, b.h * 2 / 5, 0x3F, 0xD0, 0xB0);
    let name = "rust_os";
    let size = 40;
    let w = fonts.width(name, Face::Bold, size);
    fonts.draw(c, b.w - w - 28, b.h - PANEL - 62, name, Face::Bold, size, rgba(255, 255, 255, 60));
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

    let room = (outer.w - 100).max(0);
    let text = fonts.fit(title, Face::Bold, theme::FONT_SMALL + 1, room);
    let ink = if focused { theme::TEXT } else { theme::DIM };
    let y = outer.y + (TITLE - fonts.line_height(Face::Bold, theme::FONT_SMALL + 1)) / 2;
    fonts.draw(c, outer.x + 14, y, &text, Face::Bold, theme::FONT_SMALL + 1, ink);
}

/// What can be pointed at in the panel and the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Launcher,
    Window(u32),
    Item(usize),
    /// The panel or menu itself.
    Background,
}

pub struct Task {
    pub id: u32,
    pub title: String,
    pub focused: bool,
    pub minimized: bool,
}

/// The panel along the bottom edge and, when open, the launcher's menu.
pub struct Panel {
    pub screen: Rect,
    pub menu_open: bool,
    pub items: &'static [&'static str],
}

impl Panel {
    pub fn area(&self) -> Rect {
        Rect::new(0, self.screen.h - PANEL, self.screen.w, PANEL)
    }

    pub fn menu_area(&self) -> Rect {
        let h = self.items.len() as i32 * ITEM + 16;
        Rect::new(8, self.screen.h - PANEL - h - 8, 230, h)
    }

    fn launcher(&self) -> Rect {
        Rect::new(8, self.screen.h - PANEL + 7, 112, PANEL - 14)
    }

    fn task(&self, i: usize, count: usize) -> Rect {
        let room = self.screen.w - 132 - 260;
        let w = (room / count.max(1) as i32).min(210);
        Rect::new(132 + i as i32 * w, self.screen.h - PANEL + 7, w - 6, PANEL - 14)
    }

    pub fn clock_area(&self) -> Rect {
        Rect::new(self.screen.w - 250, self.screen.h - PANEL, 250, PANEL)
    }

    pub fn at(&self, x: i32, y: i32, tasks: &[Task]) -> Option<Spot> {
        if self.menu_open && self.menu_area().contains(x, y) {
            let i = (y - self.menu_area().y - 8).div_euclid(ITEM);
            return Some(if i >= 0 && (i as usize) < self.items.len() { Spot::Item(i as usize) } else { Spot::Background });
        }
        if !self.area().contains(x, y) {
            return None;
        }
        if self.launcher().contains(x, y) {
            return Some(Spot::Launcher);
        }
        let task = (0..tasks.len()).find(|&i| self.task(i, tasks.len()).contains(x, y));
        Some(task.map_or(Spot::Background, |i| Spot::Window(tasks[i].id)))
    }

    pub fn draw(&self, c: &mut Canvas, fonts: &Fonts, tasks: &[Task], hover: Option<Spot>, clock: &str, info: &str) {
        let area = self.area();
        c.fill(area, theme::PANEL);
        c.fill(Rect::new(0, area.y, area.w, 1), rgba(255, 255, 255, 28));
        let text_y = |r: Rect, face, size| r.y + (r.h - fonts.line_height(face, size)) / 2;

        let b = self.launcher();
        let lit = self.menu_open || hover == Some(Spot::Launcher);
        c.rounded(b, theme::RADIUS, if lit { theme::ACCENT } else { theme::ACCENT_DARK });
        // Four squares, then the word.
        for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
            c.rounded(Rect::new(b.x + 14 + dx, b.y + b.h / 2 - 7 + dy, 6, 6), 2, rgb(255, 255, 255));
        }
        fonts.draw(c, b.x + 40, text_y(b, Face::Bold, theme::FONT), "Start", Face::Bold, theme::FONT, rgb(255, 255, 255));

        for (i, t) in tasks.iter().enumerate() {
            let r = self.task(i, tasks.len());
            let lit = hover == Some(Spot::Window(t.id));
            let fill = match (t.focused, lit) {
                (true, _) => rgba(255, 255, 255, 38),
                (false, true) => rgba(255, 255, 255, 24),
                _ => rgba(255, 255, 255, 12),
            };
            c.rounded(r, theme::RADIUS, fill);
            if t.focused {
                c.rounded(Rect::new(r.x + r.w / 2 - 12, r.bottom() - 3, 24, 3), 1, theme::ACCENT);
            }
            let ink = if t.minimized { theme::DIM } else { theme::TEXT };
            let text = fonts.fit(&t.title, Face::Regular, theme::FONT_SMALL, r.w - 20);
            fonts.draw(c, r.x + 10, text_y(r, Face::Regular, theme::FONT_SMALL), &text, Face::Regular, theme::FONT_SMALL, ink);
        }

        let w = fonts.width(clock, Face::Bold, theme::FONT);
        fonts.draw(c, area.w - w - 16, area.y + 6, clock, Face::Bold, theme::FONT, theme::TEXT);
        let w = fonts.width(info, Face::Regular, 11);
        fonts.draw(c, area.w - w - 16, area.y + 26, info, Face::Regular, 11, theme::DIM);
    }

    pub fn draw_menu(&self, c: &mut Canvas, fonts: &Fonts, hover: Option<Spot>) {
        let m = self.menu_area();
        c.shadow(m, 10, 18, 4, 120);
        c.rounded(m, 10, rgb(0x22, 0x27, 0x36));
        c.outline(m, 10, theme::BORDER);
        for (i, item) in self.items.iter().enumerate() {
            let r = Rect::new(m.x + 8, m.y + 8 + i as i32 * ITEM, m.w - 16, ITEM);
            if hover == Some(Spot::Item(i)) {
                c.rounded(r, 6, theme::ACCENT_DARK);
            }
            let y = r.y + (r.h - fonts.line_height(Face::Regular, theme::FONT)) / 2;
            fonts.draw(c, r.x + 12, y, item, Face::Regular, theme::FONT, theme::TEXT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_spots() {
        let mut p = Panel { screen: Rect::new(0, 0, 1280, 800), menu_open: false, items: &["a", "b"] };
        let tasks = [Task { id: 7, title: "t".into(), focused: true, minimized: false }];
        assert_eq!(p.at(20, 780, &tasks), Some(Spot::Launcher));
        assert_eq!(p.at(150, 780, &tasks), Some(Spot::Window(7)));
        assert_eq!(p.at(900, 780, &tasks), Some(Spot::Background));
        assert_eq!(p.at(20, 400, &tasks), None);
        p.menu_open = true;
        let m = p.menu_area();
        assert_eq!(p.at(m.x + 20, m.y + 8 + ITEM + 2, &tasks), Some(Spot::Item(1)));
    }
}
