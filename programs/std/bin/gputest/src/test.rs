use gfxabi::pixels::{self, Axis, Matrix};
use gfxabi::proto::{Draw, caps};
use gfxabi::{Frame, Rect};
use gui::device::{Gpu, Surface};
use std::io;
use std::time::Instant;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, n: i32) -> i32 {
        (self.next() % n as u32) as i32
    }
}

/// A picture in ordinary memory, for the expected result.
struct Picture {
    pixels: Vec<u32>,
    width: i32,
    height: i32,
}

impl Picture {
    fn row(&self, y: usize) -> &[u32] {
        &self.pixels[y * self.width as usize..][..self.width as usize]
    }
}

fn blit_expected(dst: &mut Picture, rect: Rect, src: &Picture, from: Rect, over: bool) {
    let (across, down) = pixels::visible(rect, dst.width as u32, dst.height as u32);
    let x_axis = Axis::new(from.x, from.w, rect.w, src.width as u32);
    let y_axis = Axis::new(from.y, from.h, rect.h, src.height as u32);
    for dy in down {
        let (y0, y1, fy) = y_axis.at(dy);
        let (top, bottom) = (src.row(y0), src.row(y1));
        for dx in across.clone() {
            let (x0, x1, fx) = x_axis.at(dx);
            let p = pixels::blend4_argb((top[x0], top[x1]), (bottom[x0], bottom[x1]), fx, fy);
            let at = ((rect.y + dy) * dst.width + rect.x + dx) as usize;
            dst.pixels[at] = if over { pixels::over(p, dst.pixels[at]) } else { p };
        }
    }
}

fn video_expected(dst: &mut Picture, rect: Rect, bytes: &[u8], frame: &Frame, from: Rect) {
    let (across, down) = pixels::visible(rect, dst.width as u32, dst.height as u32);
    let (cw, ch) = frame.chroma_size();
    let x_axis = Axis::new(from.x, from.w, rect.w, frame.width);
    let y_axis = Axis::new(from.y, from.h, rect.h, frame.height);
    let (cx_axis, cy_axis) = (x_axis.halved(cw), y_axis.halved(ch));
    let matrix = Matrix::new(frame.colors);
    let nv12 = frame.layout == pixels::NV12;
    for dy in down {
        let (y0, y1, fy) = y_axis.at(dy);
        let (c0, c1, cf) = cy_axis.at(dy);
        for dx in across.clone() {
            let (x0, x1, fx) = x_axis.at(dx);
            let (a, b, f) = cx_axis.at(dx);
            let luma = |x: usize, y: usize| bytes[frame.y_offset as usize + y * frame.y_stride as usize + x];
            let chroma = |offset: u32, step: usize, at: usize| {
                let p = |x: usize, y: usize| bytes[offset as usize + y * frame.uv_stride as usize + x * step + at];
                pixels::blend4((p(a, c0), p(b, c0)), (p(a, c1), p(b, c1)), f, cf)
            };
            let y = pixels::blend4((luma(x0, y0), luma(x1, y0)), (luma(x0, y1), luma(x1, y1)), fx, fy);
            let (u, v) = if nv12 {
                (chroma(frame.u_offset, 2, 0), chroma(frame.u_offset, 2, 1))
            } else {
                (chroma(frame.u_offset, 1, 0), chroma(frame.v_offset, 1, 0))
            };
            dst.pixels[((rect.y + dy) * dst.width + rect.x + dx) as usize] = matrix.argb(y, u, v);
        }
    }
}

/// A frame of `layout` with smooth gradients and some noise, and its bytes.
fn frame(random: &mut Random, width: u32, height: u32, layout: u32, colors: u32) -> (Frame, Vec<u8>) {
    let stride = |w: u32| w.next_multiple_of(pixels::PLANE_ALIGN);
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let y_stride = stride(width);
    let uv_stride = stride(if layout == pixels::NV12 { cw * 2 } else { cw });
    let u_offset = y_stride * height;
    let v_offset = u_offset + uv_stride * ch;
    let frame = Frame { width, height, layout, colors, y_offset: 0, y_stride, u_offset, v_offset, uv_stride };
    let mut bytes = vec![0u8; (v_offset + uv_stride * ch) as usize];
    for (i, b) in bytes.iter_mut().enumerate() {
        let i = i as u32;
        let smooth = if i < u_offset { (i % y_stride + i / y_stride) / 2 } else { (i % uv_stride * 2 + (i - u_offset) / uv_stride) / 2 };
        *b = (smooth % 224 + random.next() % 32) as u8;
    }
    (frame, bytes)
}

fn fill_bytes(s: &mut Surface, bytes: &[u8]) {
    for (word, b) in s.map.pixels_mut().iter_mut().zip(bytes.chunks(4)) {
        let mut w = [0; 4];
        w[..b.len()].copy_from_slice(b);
        *word = u32::from_le_bytes(w);
    }
}

/// Premultiplied noise on gradients; `opaque` or with alpha of its own.
fn picture(random: &mut Random, width: i32, height: i32, opaque: bool) -> Picture {
    let pixels = (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            let alpha = if opaque { 255 } else { ((x * 3 + y) % 256) as u32 };
            let mut channel = |v: i32| (v as u32 % 224 + random.next() % 32) * alpha / 255;
            let (r, g, b) = (channel(x), channel(y), channel(x + y));
            alpha << 24 | r << 16 | g << 8 | b
        })
        .collect();
    Picture { pixels, width, height }
}

fn upload(s: &mut Surface, p: &Picture) {
    let stride = s.map.stride;
    for (y, row) in s.map.pixels_mut().chunks_mut(stride).enumerate().take(p.height as usize) {
        row[..p.width as usize].copy_from_slice(p.row(y));
    }
}

/// (Largest difference of a channel, pixels that differ by more than 3.)
fn compare(s: &Surface, expected: &Picture) -> (u32, usize) {
    let mut worst = 0;
    let mut off = 0;
    for (y, row) in s.map.pixels().chunks(s.map.stride).enumerate().take(expected.height as usize) {
        for (&got, &want) in row.iter().zip(expected.row(y)) {
            let d = (0..4).map(|c| (got >> (c * 8) & 0xFF).abs_diff(want >> (c * 8) & 0xFF)).max().unwrap_or(0);
            worst = worst.max(d);
            off += usize::from(d > 3);
        }
    }
    (worst, off)
}

struct Check {
    failed: u32,
}

impl Check {
    fn result(&mut self, what: &str, s: &Surface, expected: &Picture) {
        let (worst, off) = compare(s, expected);
        // A few pixels where rounding adds up are expected of a sampler; a wrong picture is not.
        let ok = worst <= 8 && off * 1000 <= expected.pixels.len();
        self.failed += u32::from(!ok);
        println!("  {} {what}: largest difference {worst}, {off} pixels over 3", if ok { "ok  " } else { "FAIL" });
    }
}

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;

pub fn run() -> io::Result<()> {
    let mut gpu = Gpu::open()?;
    let name = String::from_utf8_lossy(&gpu.info.name).trim_end_matches('\0').to_string();
    let c = gpu.info.caps;
    println!("gpu: {name}, scaled copies {}, video {}", if c & caps::SCALE != 0 { "in hardware" } else { "on the CPU" }, if c & caps::VIDEO != 0 { "in hardware" } else { "on the CPU" });
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut target = gpu.create(WIDTH, HEIGHT)?;
    let mut source = gpu.create(WIDTH, HEIGHT)?;
    let mut check = Check { failed: 0 };

    // What the target holds before each draw, so that pixels outside are checked too.
    let background = picture(&mut random, WIDTH as i32, HEIGHT as i32, true);
    let fresh = |target: &mut Surface| {
        upload(target, &background);
        Picture { pixels: background.pixels.clone(), ..background }
    };

    println!("scaled copies:");
    let src = picture(&mut random, WIDTH as i32, HEIGHT as i32, true);
    upload(&mut source, &src);
    let whole = Rect::new(0, 0, WIDTH as i32, HEIGHT as i32);
    let cases = [
        ("unscaled", Rect::new(10, 20, 640, 480), Rect::new(5, 7, 640, 480)),
        ("twice as large", Rect::new(0, 0, 800, 600), Rect::new(100, 100, 400, 300)),
        ("half size", Rect::new(3, 3, 960, 540), whole),
        ("to 1.6 times", Rect::new(200, 100, 1366, 768), Rect::new(0, 0, 854, 480)),
        ("off the top left", Rect::new(-301, -77, 1000, 700), Rect::new(0, 0, 500, 350)),
        ("off the bottom right", Rect::new(1500, 900, 900, 500), Rect::new(1, 1, 450, 250)),
        ("one pixel", Rect::new(50, 50, 1, 1), Rect::new(9, 9, 1, 1)),
        ("a row stretched", Rect::new(0, 500, 1920, 3), Rect::new(0, 10, 1920, 1)),
    ];
    for (what, rect, from) in cases {
        let mut want = fresh(&mut target);
        gpu.draw(&[Draw::Blit { dst: target.id, src: source.id, rect, from, over: false }])?;
        blit_expected(&mut want, rect, &src, from, false);
        check.result(what, &target, &want);
    }
    let translucent = picture(&mut random, WIDTH as i32, HEIGHT as i32, false);
    upload(&mut source, &translucent);
    let (rect, from) = (Rect::new(31, 17, 1200, 700), Rect::new(3, 4, 640, 360));
    let mut want = fresh(&mut target);
    gpu.draw(&[Draw::Blit { dst: target.id, src: source.id, rect, from, over: true }])?;
    blit_expected(&mut want, rect, &translucent, from, true);
    check.result("blended", &target, &want);

    println!("video:");
    let formats = [(pixels::I420, "I420"), (pixels::NV12, "NV12")];
    let colors = [(0, "BT.601"), (pixels::BT709, "BT.709"), (pixels::FULL_RANGE, "BT.601 full"), (pixels::BT709 | pixels::FULL_RANGE, "BT.709 full")];
    for (layout, layout_name) in formats {
        for (colors, color_name) in colors {
            let (f, bytes) = frame(&mut random, 854, 480, layout, colors);
            fill_bytes(&mut source, &bytes);
            let (rect, from) = (Rect::new(40, 30, 1334, 750), Rect::new(0, 0, 854, 480));
            let mut want = fresh(&mut target);
            gpu.draw(&[Draw::Video { dst: target.id, src: source.id, rect, from, frame: f }])?;
            video_expected(&mut want, rect, &bytes, &f, from);
            check.result(&format!("{layout_name} {color_name}"), &target, &want);
        }
        for (w, h, rect, from, what) in [
            (102, 58, Rect::new(-9, 11, 333, 200), Rect::new(0, 0, 102, 58), "small, partly off"),
            (1920, 1080, Rect::new(0, 0, 1280, 720), Rect::new(0, 0, 1920, 1080), "1080p made smaller"),
            (640, 360, Rect::new(5, 5, 640, 360), Rect::new(64, 36, 320, 180), "a part of the frame"),
        ] {
            let (f, bytes) = frame(&mut random, w, h, layout, pixels::BT709);
            fill_bytes(&mut source, &bytes);
            let mut want = fresh(&mut target);
            gpu.draw(&[Draw::Video { dst: target.id, src: source.id, rect, from, frame: f }])?;
            video_expected(&mut want, rect, &bytes, &f, from);
            check.result(&format!("{layout_name} {what}"), &target, &want);
        }
    }

    println!("many draws in one request, and surfaces coming and going:");
    let src = picture(&mut random, WIDTH as i32, HEIGHT as i32, true);
    upload(&mut source, &src);
    for round in 0..40 {
        let mut want = fresh(&mut target);
        let mut draws = Vec::new();
        for _ in 0..16 {
            let rect = Rect::new(random.below(1900) - 40, random.below(1060) - 40, 1 + random.below(200), 1 + random.below(200));
            let from = Rect::new(random.below(1600), random.below(900), 1 + random.below(300), 1 + random.below(160));
            let over = random.next() & 1 == 1;
            blit_expected(&mut want, rect, &src, from, over);
            draws.push(Draw::Blit { dst: target.id, src: source.id, rect, from, over });
        }
        let extra = gpu.create(64 + random.below(512) as u32, 64 + random.below(512) as u32)?;
        draws.push(Draw::Blit { dst: extra.id, src: source.id, rect: extra.bounds(), from: whole, over: false });
        gpu.draw(&draws)?;
        gpu.destroy(extra)?;
        let (worst, off) = compare(&target, &want);
        if worst > 8 || off * 1000 > want.pixels.len() || round == 39 {
            check.result(&format!("round {}", round + 1), &target, &want);
            if worst > 8 {
                break;
            }
        }
    }

    // A surface freed and another made gets the same place in the GPU's address space, often
    // with other memory behind it: the hardware must not keep the old translation. Video comes
    // at 30 frames a second, so the engines also sleep between some of the draws.
    println!("surfaces freed and made again, with pauses:");
    let before = check.failed;
    for round in 0..60 {
        let (w, h) = if round / 3 % 2 == 0 { (1334, 750) } else { (854, 480) };
        let mut out = gpu.create(w, h)?;
        let blank = picture(&mut random, w as i32, h as i32, true);
        upload(&mut out, &blank);
        let mut want = Picture { pixels: blank.pixels.clone(), ..blank };
        let rect = out.bounds();
        gpu.draw(&[Draw::Blit { dst: out.id, src: source.id, rect, from: whole, over: false }])?;
        blit_expected(&mut want, rect, &src, whole, false);
        let (worst, off) = compare(&out, &want);
        if worst > 8 || off * 1000 > want.pixels.len() {
            check.result(&format!("surface {}", round + 1), &out, &want);
            break;
        }
        gpu.destroy(out)?;
        // Take the memory just freed, and see that nothing draws into it.
        let other = vec![0x5A5A_5A5Au32; (w * h) as usize];
        gpu.draw(&[Draw::Blit { dst: target.id, src: source.id, rect: Rect::new(0, 0, w as i32, h as i32), from: whole, over: false }])?;
        if round % 10 == 9 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        } else if round % 2 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if std::hint::black_box(&other).iter().any(|&p| p != 0x5A5A_5A5A) {
            check.failed += 1;
            println!("  FAIL round {}: memory that is no surface was drawn into", round + 1);
            break;
        }
    }
    if check.failed == before {
        println!("  ok   60 surfaces");
    }

    println!("times (mean of 100):");
    let (f, bytes) = frame(&mut random, 854, 480, pixels::I420, pixels::BT709);
    fill_bytes(&mut source, &bytes);
    let video = |w: i32, h: i32| Draw::Video { dst: target.id, src: source.id, rect: Rect::new(0, 0, w, h), from: Rect::new(0, 0, 854, 480), frame: f };
    let timings = [
        ("480p frame to 1334x750", video(1334, 750)),
        ("480p frame to 1920x1080", video(1920, 1080)),
        ("1920x1080 copy to 1280x720", Draw::Blit { dst: target.id, src: source.id, rect: Rect::new(0, 0, 1280, 720), from: whole, over: false }),
        ("1280x720 blended at 1:1", Draw::Blit { dst: target.id, src: source.id, rect: Rect::new(0, 0, 1280, 720), from: Rect::new(0, 0, 1280, 720), over: true }),
    ];
    for (what, draw) in timings {
        let start = Instant::now();
        for _ in 0..100 {
            gpu.draw(&[draw])?;
        }
        println!("  {what}: {:.2} ms", start.elapsed().as_secs_f64() * 10.0);
    }
    if check.failed > 0 {
        return Err(io::Error::other(format!("{} checks failed", check.failed)));
    }
    println!("all checks passed");
    Ok(())
}
