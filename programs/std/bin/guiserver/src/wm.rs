//! Where windows are: stacking order, the frame around each and what a point is on.

use gui::Rect;

/// Height of the title bar above a window's content.
pub const TITLE: i32 = 34;
/// Width and drop of the shadow around a window.
pub const SHADOW: i32 = 22;
pub const DROP: i32 = 6;
/// How far from the right and bottom edges a press resizes.
const GRIP: i32 = 7;
const CORNER: i32 = 18;

pub const MIN_WIDTH: i32 = 200;
pub const MIN_HEIGHT: i32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Close,
    Maximize,
    Minimize,
    Title,
    Resize { right: bool, bottom: bool },
    Content,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub id: u32,
    pub content: Rect,
    pub resizable: bool,
    pub minimized: bool,
    /// Its picture in the title bar and the panel.
    pub icon: gui::Icon,
    /// The content rectangle to go back to while maximized.
    pub restore: Option<Rect>,
    /// While it has the whole screen: the content rectangle to go back to.
    pub fullscreen: Option<Rect>,
}

impl Frame {
    /// The window with its title bar and one pixel of border.
    pub fn outer(&self) -> Rect {
        let c = self.content;
        if self.fullscreen.is_some() {
            return c;
        }
        Rect::new(c.x - 1, c.y - TITLE, c.w + 2, c.h + TITLE + 1)
    }

    /// Everything drawn for it, shadow included.
    pub fn extent(&self) -> Rect {
        let o = self.outer();
        if self.fullscreen.is_some() {
            return o;
        }
        Rect::new(o.x - SHADOW, o.y - SHADOW + DROP, o.w + 2 * SHADOW, o.h + 2 * SHADOW)
    }

    /// The centres of the close, maximize and minimize buttons.
    pub fn buttons(&self) -> [(i32, i32); 3] {
        let (right, y) = (self.content.right(), self.content.y - TITLE / 2);
        [(right - 17, y), (right - 43, y), (right - 69, y)]
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let c = self.content;
        if self.fullscreen.is_some() {
            return c.contains(x, y).then_some(Hit::Content);
        }
        if self.resizable && self.restore.is_none() {
            let near_right = x >= c.right() - 2 && x < c.right() + GRIP;
            let near_bottom = y >= c.bottom() - 2 && y < c.bottom() + GRIP;
            let corner = x >= c.right() - CORNER && x < c.right() + GRIP && y >= c.bottom() - CORNER && y < c.bottom() + GRIP;
            if corner {
                return Some(Hit::Resize { right: true, bottom: true });
            }
            if near_right && y >= c.y && y < c.bottom() {
                return Some(Hit::Resize { right: true, bottom: false });
            }
            if near_bottom && x >= c.x && x < c.right() {
                return Some(Hit::Resize { right: false, bottom: true });
            }
        }
        if !self.outer().contains(x, y) {
            return None;
        }
        if c.contains(x, y) {
            return Some(Hit::Content);
        }
        for ((bx, by), hit) in self.buttons().into_iter().zip([Hit::Close, Hit::Maximize, Hit::Minimize]) {
            if (x - bx).abs() <= 12 && (y - by).abs() <= 12 {
                return Some(hit);
            }
        }
        Some(Hit::Title)
    }
}

/// The windows, bottom first.
#[derive(Default)]
pub struct Stack {
    frames: Vec<Frame>,
}

impl Stack {
    pub fn add(&mut self, frame: Frame) {
        self.frames.push(frame);
    }

    pub fn remove(&mut self, id: u32) -> Option<Frame> {
        let i = self.frames.iter().position(|f| f.id == id)?;
        Some(self.frames.remove(i))
    }

    pub fn raise(&mut self, id: u32) {
        if let Some(f) = self.remove(id) {
            self.frames.push(f);
        }
    }

    pub fn get(&self, id: u32) -> Option<&Frame> {
        self.frames.iter().find(|f| f.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.id == id)
    }

    /// Bottom first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Frame> {
        self.frames.iter()
    }

    /// Whether the topmost window shown has the whole screen: the panel is not there then.
    pub fn covers_panel(&self) -> bool {
        self.frames.iter().rev().find(|f| !f.minimized).is_some_and(|f| f.fullscreen.is_some())
    }

    /// The window that has the keyboard: the topmost one shown.
    pub fn focused(&self) -> Option<u32> {
        self.frames.iter().rev().find(|f| !f.minimized).map(|f| f.id)
    }

    /// The window under a point.
    pub fn at(&self, x: i32, y: i32) -> Option<(u32, Hit)> {
        self.frames.iter().rev().filter(|f| !f.minimized).find_map(|f| f.hit(x, y).map(|h| (f.id, h)))
    }

    /// Bring the bottom window shown to the top.
    pub fn cycle(&mut self) {
        if let Some(id) = self.frames.iter().find(|f| !f.minimized).map(|f| f.id) {
            self.raise(id);
        }
    }

    /// Where the next window without a place of its own goes, inside `area`.
    pub fn cascade(&self, area: Rect, w: i32, h: i32) -> (i32, i32) {
        let step = (self.frames.len() as i32 % 8) * 36;
        let x = area.x + 60 + step;
        let y = area.y + TITLE + 40 + step;
        (x.min(area.right() - w).max(area.x), y.min(area.bottom() - h).max(area.y + TITLE))
    }
}

/// Where a window dragged to the edge of the screen goes: halves at the sides, all of it at
/// the top. The answer is for its content.
pub fn snap(area: Rect, x: i32, y: i32) -> Option<Rect> {
    // How near counts: a touchpad rarely reaches the very last pixel.
    const NEAR: i32 = 8;
    let full = Rect::new(area.x, area.y + TITLE, area.w, area.h - TITLE);
    if y < area.y + NEAR / 2 {
        Some(full)
    } else if x < area.x + NEAR {
        Some(Rect::new(full.x, full.y, full.w / 2, full.h))
    } else if x >= area.right() - NEAR {
        Some(Rect::new(full.x + full.w / 2, full.y, full.w - full.w / 2, full.h))
    } else {
        None
    }
}

/// Keep enough of a window's title bar on the screen to get hold of it again.
pub fn keep_reachable(content: Rect, area: Rect) -> Rect {
    let x = content.x.clamp(area.x - content.w + 100, area.right() - 100);
    let y = content.y.clamp(area.y + TITLE, area.bottom().max(area.y + TITLE));
    Rect::new(x, y, content.w, content.h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(id: u32, x: i32, y: i32) -> Frame {
        Frame { id, content: Rect::new(x, y, 300, 200), resizable: true, minimized: false, icon: gui::Icon::Program, restore: None, fullscreen: None }
    }

    #[test]
    fn hits_follow_the_stacking_order() {
        let mut s = Stack::default();
        s.add(frame(1, 100, 100));
        s.add(frame(2, 200, 150));
        assert_eq!(s.at(250, 200), Some((2, Hit::Content)));
        assert_eq!(s.at(150, 110), Some((1, Hit::Content)));
        assert_eq!(s.at(150, 80), Some((1, Hit::Title)));
        let close = s.get(2).unwrap().buttons()[0];
        assert_eq!(s.at(close.0, close.1), Some((2, Hit::Close)));
        assert_eq!(s.at(499, 349), Some((2, Hit::Resize { right: true, bottom: true })));
        assert_eq!(s.at(10, 10), None);
        s.raise(1);
        assert_eq!(s.focused(), Some(1));
        assert_eq!(s.at(250, 200), Some((1, Hit::Content)));
        s.get_mut(1).unwrap().minimized = true;
        assert_eq!(s.focused(), Some(2));
    }

    #[test]
    fn edges_snap() {
        let area = Rect::new(0, 0, 800, 600);
        assert_eq!(snap(area, 400, 300), None);
        assert_eq!(snap(area, 0, 300), Some(Rect::new(0, TITLE, 400, 600 - TITLE)));
        assert_eq!(snap(area, 799, 300), Some(Rect::new(400, TITLE, 400, 600 - TITLE)));
        assert_eq!(snap(area, 300, 0), Some(Rect::new(0, TITLE, 800, 600 - TITLE)));
    }

    #[test]
    fn titles_stay_reachable() {
        let area = Rect::new(0, 0, 800, 600);
        let r = keep_reachable(Rect::new(-1000, -50, 300, 200), area);
        assert_eq!((r.x, r.y), (-200, TITLE));
        let r = keep_reachable(Rect::new(900, 900, 300, 200), area);
        assert_eq!((r.x, r.y), (700, 600));
    }
}
