//! Rectangles and layout.

/// A rectangle of terminal cells: `x`/`y` is the top-left cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Which way [`Rect::split`] cuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Side by side (splits the width).
    Horizontal,
    /// One above the other (splits the height).
    Vertical,
}

/// How much room one part of a split gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// Exactly this many cells (fewer if there is not enough room).
    Length(u16),
    /// This percentage of the whole extent.
    Percentage(u16),
    /// A share of what is left after `Length` and `Percentage`, in proportion to the weight.
    Fill(u16),
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Rect {
        Rect { x, y, width, height }
    }

    pub fn area(self) -> u32 {
        self.width as u32 * self.height as u32
    }

    pub fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// First column right of the rectangle.
    pub fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    /// First row below the rectangle.
    pub fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    pub fn contains(self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Shrink by `margin` cells on every side (empty if nothing is left).
    pub fn inner(self, margin: u16) -> Rect {
        let m2 = margin.saturating_mul(2);
        if self.width <= m2 || self.height <= m2 {
            return Rect::new(self.x, self.y, 0, 0);
        }
        Rect::new(self.x + margin, self.y + margin, self.width - m2, self.height - m2)
    }

    /// A `width` x `height` rectangle in the middle of this one (clamped to fit).
    pub fn centered(self, width: u16, height: u16) -> Rect {
        let (w, h) = (width.min(self.width), height.min(self.height));
        Rect::new(self.x + (self.width - w) / 2, self.y + (self.height - h) / 2, w, h)
    }

    /// Cut into consecutive parts along `dir`, one per constraint. The parts never overlap and
    /// never leave the rectangle.
    pub fn split(self, dir: Direction, constraints: &[Constraint]) -> Vec<Rect> {
        let total = match dir {
            Direction::Horizontal => self.width,
            Direction::Vertical => self.height,
        } as u32;
        let mut sizes = vec![0u32; constraints.len()];
        let mut used = 0u32;
        for (i, c) in constraints.iter().enumerate() {
            let want = match *c {
                Constraint::Length(n) => n as u32,
                Constraint::Percentage(p) => total * p.min(100) as u32 / 100,
                Constraint::Fill(_) => continue,
            };
            sizes[i] = want.min(total - used);
            used += sizes[i];
        }
        let weight: u32 = constraints.iter().map(|c| if let Constraint::Fill(w) = c { *w as u32 } else { 0 }).sum();
        if weight > 0 {
            let left = total - used;
            let mut given = 0;
            let last = constraints.iter().rposition(|c| matches!(c, Constraint::Fill(w) if *w > 0));
            for (i, c) in constraints.iter().enumerate() {
                if let Constraint::Fill(w) = *c {
                    // The last share takes the rounding remainder, so nothing is left over.
                    sizes[i] = if Some(i) == last { left - given } else { left * w as u32 / weight };
                    given += sizes[i];
                }
            }
        }
        let mut pos = 0u32;
        sizes
            .into_iter()
            .map(|s| {
                let r = match dir {
                    Direction::Horizontal => Rect::new(self.x + pos as u16, self.y, s as u16, self.height),
                    Direction::Vertical => Rect::new(self.x, self.y + pos as u16, self.width, s as u16),
                };
                pos += s;
                r
            })
            .collect()
    }

    /// `split(Direction::Vertical, ..)`: rows from top to bottom.
    pub fn rows(self, constraints: &[Constraint]) -> Vec<Rect> {
        self.split(Direction::Vertical, constraints)
    }

    /// `split(Direction::Horizontal, ..)`: columns from left to right.
    pub fn columns(self, constraints: &[Constraint]) -> Vec<Rect> {
        self.split(Direction::Horizontal, constraints)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Constraint::*;

    #[test]
    fn split_fixed_and_fill() {
        let r = Rect::new(0, 0, 80, 24);
        let p = r.rows(&[Length(1), Fill(1), Length(2)]);
        assert_eq!(p, vec![Rect::new(0, 0, 80, 1), Rect::new(0, 1, 80, 21), Rect::new(0, 22, 80, 2)]);
    }

    #[test]
    fn fill_weights_and_remainder() {
        let p = Rect::new(5, 0, 10, 3).columns(&[Fill(1), Fill(2)]);
        assert_eq!(p[0].width + p[1].width, 10);
        assert_eq!(p[0].width, 3);
        assert_eq!(p[1].x, 8);
    }

    #[test]
    fn too_small_is_clamped() {
        let p = Rect::new(0, 0, 10, 4).columns(&[Length(8), Length(8), Fill(1)]);
        assert_eq!(p.iter().map(|r| r.width).collect::<Vec<_>>(), vec![8, 2, 0]);
    }

    #[test]
    fn percentage() {
        let p = Rect::new(0, 0, 50, 10).columns(&[Percentage(20), Fill(1)]);
        assert_eq!((p[0].width, p[1].width), (10, 40));
    }

    #[test]
    fn inner_and_centered() {
        assert_eq!(Rect::new(0, 0, 10, 10).inner(1), Rect::new(1, 1, 8, 8));
        assert!(Rect::new(0, 0, 2, 5).inner(1).is_empty());
        assert_eq!(Rect::new(0, 0, 10, 10).centered(4, 2), Rect::new(3, 4, 4, 2));
        assert_eq!(Rect::new(0, 0, 10, 10).centered(40, 2), Rect::new(0, 4, 10, 2));
    }
}
