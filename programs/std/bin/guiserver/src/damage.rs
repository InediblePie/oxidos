//! The parts of the screen that have to be composed again.

use gui::Rect;

/// Past this many separate rectangles, one that covers all of them is cheaper.
const MOST: usize = 12;

pub struct Damage {
    screen: Rect,
    rects: Vec<Rect>,
}

impl Damage {
    pub fn new(screen: Rect) -> Damage {
        Damage { screen, rects: Vec::new() }
    }

    pub fn add(&mut self, rect: Rect) {
        let mut rect = rect.intersect(&self.screen);
        if rect.is_empty() {
            return;
        }
        // Merge with what it overlaps: composing a pixel twice is wasted work.
        while let Some(i) = self.rects.iter().position(|r| !r.intersect(&rect).is_empty()) {
            rect = rect.union(&self.rects.swap_remove(i));
        }
        self.rects.push(rect);
        if self.rects.len() > MOST {
            let all = self.rects.drain(..).fold(rect, |a, r| a.union(&r));
            self.rects.push(all);
        }
    }

    pub fn all(&mut self) {
        self.rects = vec![self.screen];
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn take(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.rects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps_merge_and_stay_on_screen() {
        let mut d = Damage::new(Rect::new(0, 0, 100, 100));
        d.add(Rect::new(-10, -10, 20, 20));
        d.add(Rect::new(50, 50, 10, 10));
        d.add(Rect::new(200, 0, 5, 5));
        d.add(Rect::new(5, 5, 10, 10));
        let mut got = d.take();
        got.sort_by_key(|r| r.x);
        assert_eq!(got, [Rect::new(0, 0, 15, 15), Rect::new(50, 50, 10, 10)]);
        assert!(d.is_empty());
        for i in 0..40 {
            d.add(Rect::new(i * 2, 0, 1, 1));
        }
        assert!(d.take().len() <= MOST);
    }
}
