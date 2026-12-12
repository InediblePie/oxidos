//! `gpubench`: check what `/dev/gpu` draws against the same operations done here, and time both.
//! `gpubench present` also takes the screen for a few seconds.
#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

#[cfg(not(target_os = "rustos"))]
fn main() {
    eprintln!("gpubench runs on rust_os");
}

#[cfg(target_os = "rustos")]
fn main() {
    if let Err(e) = bench::run(std::env::args().any(|a| a == "present")) {
        eprintln!("gpubench: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "rustos")]
mod bench {
    use gfxabi::Rect;
    use gfxabi::proto::{Draw, caps};
    use gui::device::{Gpu, Surface};
    use std::io;
    use std::time::Instant;

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: i32) -> i32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as i32
        }
    }

    /// The same operations on plain memory: what the device's result must equal.
    struct Model {
        w: i32,
        h: i32,
        surfaces: Vec<Vec<u32>>,
    }

    impl Model {
        fn apply(&mut self, op: &Draw, ids: &[u32]) {
            let index = |id| ids.iter().position(|&i| i == id).expect("a known surface");
            let bounds = Rect::new(0, 0, self.w, self.h);
            match *op {
                Draw::Fill { dst, rect, color } => {
                    let r = rect.intersect(&bounds);
                    let d = &mut self.surfaces[index(dst)];
                    for y in r.y..r.bottom() {
                        d[(y * self.w + r.x) as usize..][..r.w as usize].fill(color);
                    }
                }
                Draw::Copy { dst, src, rect, sx, sy } => {
                    let from = self.surfaces[index(src)].clone();
                    let d = &mut self.surfaces[index(dst)];
                    for dy in 0..rect.h {
                        for dx in 0..rect.w {
                            let (x, y, u, v) = (rect.x + dx, rect.y + dy, sx + dx, sy + dy);
                            if bounds.contains(x, y) && bounds.contains(u, v) {
                                d[(y * self.w + x) as usize] = from[(v * self.w + u) as usize];
                            }
                        }
                    }
                }
            }
        }
    }

    fn same(s: &Surface, model: &[u32]) -> Option<(usize, usize, u32, u32)> {
        let w = s.map.width as usize;
        s.map.pixels().chunks(s.map.stride).zip(model.chunks(w)).enumerate().find_map(|(y, (row, want))| {
            row[..w].iter().zip(want).position(|(a, b)| a != b).map(|x| (x, y, row[x], want[x]))
        })
    }

    /// Random fills and copies (some reaching outside, some within one surface).
    fn check(gpu: &mut Gpu) -> io::Result<()> {
        let (w, h) = (513, 301);
        let surfaces = [gpu.create(w, h)?, gpu.create(w, h)?, gpu.create(w, h)?];
        let ids: Vec<u32> = surfaces.iter().map(|s| s.id).collect();
        let (w, h) = (w as i32, h as i32);
        let mut model = Model { w, h, surfaces: vec![vec![0; (w * h) as usize]; 3] };
        let mut rnd = Random(0x9E37_79B9_7F4A_7C15);
        for round in 0..40 {
            let ops: Vec<Draw> = (0..25)
                .map(|_| {
                    let rect = Rect::new(rnd.below(w + 100) - 50, rnd.below(h + 100) - 50, 1 + rnd.below(300), 1 + rnd.below(200));
                    let dst = ids[rnd.below(3) as usize];
                    if rnd.below(2) == 0 {
                        Draw::Fill { dst, rect, color: rnd.below(i32::MAX) as u32 | 0xFF00_0000 }
                    } else {
                        Draw::Copy { dst, src: ids[rnd.below(3) as usize], rect, sx: rnd.below(w) - 20, sy: rnd.below(h) - 20 }
                    }
                })
                .collect();
            gpu.draw(&ops)?;
            ops.iter().for_each(|op| model.apply(op, &ids));
            for (i, s) in surfaces.iter().enumerate() {
                if let Some((x, y, got, want)) = same(s, &model.surfaces[i]) {
                    return Err(io::Error::other(format!("round {round}: surface {i} at ({x}, {y}) is {got:#010x}, expected {want:#010x}")));
                }
            }
        }
        for s in surfaces {
            gpu.destroy(s)?;
        }
        println!("check: 1000 random fills and copies match");
        Ok(())
    }

    fn time(label: &str, pixels: u64, rounds: u32, mut f: impl FnMut(u32) -> io::Result<()>) -> io::Result<()> {
        let start = Instant::now();
        for i in 0..rounds {
            f(i)?;
        }
        let secs = start.elapsed().as_secs_f64();
        let gb = (pixels * 4 * u64::from(rounds)) as f64 / 1e9;
        println!("{label:<28} {:8.2} GB/s  {:8.3} ms each", gb / secs, secs * 1000.0 / f64::from(rounds));
        Ok(())
    }

    pub fn run(present: bool) -> io::Result<()> {
        let mut gpu = Gpu::open()?;
        let info = gpu.info;
        println!("{} {}x{} caps {:#x}", info.name(), info.width, info.height, info.caps);
        check(&mut gpu)?;

        let (w, h) = (info.width, info.height);
        let screen = Rect::new(0, 0, w as i32, h as i32);
        let mut a = gpu.create(w, h)?;
        let mut b = gpu.create(w, h)?;
        let (aid, bid) = (a.id, b.id);
        let pixels = u64::from(w) * u64::from(h);
        time("fill screen, device", pixels, 200, |i| gpu.draw(&[Draw::Fill { dst: aid, rect: screen, color: i }]))?;
        time("fill screen, CPU", pixels, 200, |i| {
            a.map.pixels_mut().fill(i);
            std::hint::black_box(a.map.pixels());
            Ok(())
        })?;
        time("copy screen, device", pixels, 200, |_| gpu.draw(&[Draw::Copy { dst: bid, src: aid, rect: screen, sx: 0, sy: 0 }]))?;
        time("copy screen, CPU", pixels, 200, |_| {
            b.map.pixels_mut().copy_from_slice(a.map.pixels());
            std::hint::black_box(b.map.pixels());
            Ok(())
        })?;
        time("fill 64x64, one a request", 64 * 64, 2000, |i| gpu.draw(&[Draw::Fill { dst: aid, rect: Rect::new(0, 0, 64, 64), color: i }]))?;

        if present {
            show(&mut gpu, &mut a, &mut b)?;
        }
        Ok(())
    }

    /// A background with a square bouncing over it: page flips, partial damage and a check that
    /// the screen holds what was presented.
    fn show(gpu: &mut Gpu, frame: &mut Surface, back: &mut Surface) -> io::Result<()> {
        let (w, h) = (gpu.info.width as i32, gpu.info.height as i32);
        let screen = Rect::new(0, 0, w, h);
        let stride = back.map.stride;
        for (i, p) in back.map.pixels_mut().iter_mut().enumerate() {
            let (x, y) = ((i % stride) as u32, (i / stride) as u32);
            *p = 0xFF00_0000 | (x * 255 / w as u32) << 16 | (y * 255 / h as u32) << 8 | 0x60;
        }
        gpu.acquire()?;
        gpu.draw(&[Draw::Copy { dst: frame.id, src: back.id, rect: screen, sx: 0, sy: 0 }])?;
        gpu.present(frame.id, &[screen])?;
        let side = 200;
        let (mut x, mut y, mut dx, mut dy) = (100, 100, 11, 7);
        let frames = 300u32;
        let start = Instant::now();
        for _ in 0..frames {
            let old = Rect::new(x, y, side, side);
            x += dx;
            y += dy;
            if x < 0 || x + side > w {
                dx = -dx;
                x += 2 * dx;
            }
            if y < 0 || y + side > h {
                dy = -dy;
                y += 2 * dy;
            }
            let new = Rect::new(x, y, side, side);
            gpu.draw(&[
                Draw::Copy { dst: frame.id, src: back.id, rect: old, sx: old.x, sy: old.y },
                Draw::Fill { dst: frame.id, rect: new, color: 0xFFF0_F0F0 },
            ])?;
            gpu.present(frame.id, &[old, new])?;
        }
        let secs = start.elapsed().as_secs_f64();
        println!("present: {frames} frames in {secs:.2} s = {:.1} frames/s{}", f64::from(frames) / secs, if gpu.info.caps & caps::FLIP != 0 { " (page flips)" } else { "" });

        let mut shot = gpu.create(w as u32, h as u32)?;
        gpu.capture(shot.id)?;
        let wrong = shot.map.pixels_mut().iter().zip(frame.map.pixels()).filter(|(a, b)| (**a ^ **b) & 0x00FF_FFFF != 0).count();
        println!("capture: {wrong} pixels differ from the frame presented");
        if wrong != 0 {
            return Err(io::Error::other("the screen does not show what was presented"));
        }
        Ok(())
    }
}
