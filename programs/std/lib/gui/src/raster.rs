//! Anti-aliased filling of outlines. Every edge adds the signed area it covers to the cells it
//! passes through; a running sum along the rows then gives how much of each pixel is inside.

type Point = (f32, f32);

pub struct Rasterizer {
    width: usize,
    height: usize,
    /// `width * height` cells, and room for what an edge on the right border adds past the end.
    cells: Vec<f32>,
}

impl Rasterizer {
    pub fn new(width: usize, height: usize) -> Rasterizer {
        Rasterizer { width, height, cells: vec![0.0; width * height + 4] }
    }

    fn clamp(&self, (x, y): Point) -> Point {
        (x.clamp(0.0, self.width as f32 - 1.0), y.clamp(0.0, self.height as f32))
    }

    /// One edge of a closed outline. Points are kept inside the bitmap.
    pub fn line(&mut self, from: Point, to: Point) {
        let (from, to) = (self.clamp(from), self.clamp(to));
        if (from.1 - to.1).abs() <= f32::EPSILON {
            return;
        }
        let (dir, top, bottom) = if from.1 < to.1 { (1.0, from, to) } else { (-1.0, to, from) };
        let dxdy = (bottom.0 - top.0) / (bottom.1 - top.1);
        let mut x = top.0;
        for y in top.1 as usize..self.height.min(bottom.1.ceil() as usize) {
            let row = y * self.width;
            let dy = ((y + 1) as f32).min(bottom.1) - (y as f32).max(top.1);
            let next = x + dxdy * dy;
            let d = dy * dir;
            let (x0, x1) = if x < next { (x, next) } else { (next, x) };
            let x0 = x0.max(0.0);
            let (first, last) = (x0.floor(), x1.ceil());
            let (i, j) = (first as usize, last as usize);
            if j <= i + 1 {
                // Within one column.
                let mid = 0.5 * (x + next) - first;
                self.cells[row + i] += d * (1.0 - mid);
                self.cells[row + i + 1] += d * mid;
            } else {
                let s = 1.0 / (x1 - x0);
                let head = 1.0 - (x0 - first);
                let tail = x1 - last + 1.0;
                let a0 = 0.5 * s * head * head;
                let am = 0.5 * s * tail * tail;
                self.cells[row + i] += d * a0;
                if j == i + 2 {
                    self.cells[row + i + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - (x0 - first));
                    self.cells[row + i + 1] += d * (a1 - a0);
                    for k in i + 2..j - 1 {
                        self.cells[row + k] += d * s;
                    }
                    let a2 = a1 + (j - i - 3) as f32 * s;
                    self.cells[row + j - 1] += d * (1.0 - a2 - am);
                }
                self.cells[row + j] += d * am;
            }
            x = next;
        }
    }

    /// A quadratic curve, as as many straight pieces as its bend calls for.
    pub fn quad(&mut self, from: Point, control: Point, to: Point) {
        let bend = (from.0 - 2.0 * control.0 + to.0).hypot(from.1 - 2.0 * control.1 + to.1);
        let n = 1 + (3.0 * bend * bend).sqrt().sqrt() as usize;
        let mut last = from;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let p = (u * u * from.0 + 2.0 * u * t * control.0 + t * t * to.0, u * u * from.1 + 2.0 * u * t * control.1 + t * t * to.1);
            self.line(last, p);
            last = p;
        }
    }

    pub fn cubic(&mut self, from: Point, a: Point, b: Point, to: Point) {
        let bend = (from.0 - 2.0 * a.0 + b.0).hypot(from.1 - 2.0 * a.1 + b.1).max((a.0 - 2.0 * b.0 + to.0).hypot(a.1 - 2.0 * b.1 + to.1));
        let n = 1 + (6.0 * bend * bend).sqrt().sqrt() as usize;
        let mut last = from;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (c0, c1, c2, c3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            let p = (c0 * from.0 + c1 * a.0 + c2 * b.0 + c3 * to.0, c0 * from.1 + c1 * a.1 + c2 * b.1 + c3 * to.1);
            self.line(last, p);
            last = p;
        }
    }

    /// How much of each pixel is inside, 0 to 255.
    pub fn coverage(&self) -> Vec<u8> {
        let mut sum = 0.0f32;
        self.cells[..self.width * self.height]
            .iter()
            .map(|&c| {
                sum += c;
                (sum.abs().min(1.0) * 255.0 + 0.5) as u8
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn polygon(points: &[Point], width: usize, height: usize) -> Vec<u8> {
        let mut r = Rasterizer::new(width, height);
        for (i, &p) in points.iter().enumerate() {
            r.line(p, points[(i + 1) % points.len()]);
        }
        r.coverage()
    }

    #[test]
    fn a_rectangle_on_half_pixels() {
        let c = polygon(&[(0.5, 0.0), (2.5, 0.0), (2.5, 2.0), (0.5, 2.0)], 4, 2);
        assert_eq!(c, [128, 255, 128, 0, 128, 255, 128, 0]);
    }

    #[test]
    fn a_triangle_covers_its_area() {
        // Either winding, and edges that cross several columns in one row.
        for points in [[(0.0, 0.0), (8.0, 0.0), (0.0, 2.0)], [(0.0, 2.0), (8.0, 0.0), (0.0, 0.0)]] {
            let area: f32 = polygon(&points, 10, 2).iter().map(|&v| f32::from(v) / 255.0).sum();
            assert!((area - 8.0).abs() < 0.1, "{area}");
        }
    }

    #[test]
    fn curves_stay_inside() {
        let mut r = Rasterizer::new(12, 12);
        r.quad((1.0, 10.0), (6.0, -8.0), (11.0, 10.0));
        r.line((11.0, 10.0), (1.0, 10.0));
        let c = r.coverage();
        assert_eq!(c[0], 0);
        assert_eq!(c[9 * 12 + 6], 255);
    }
}
