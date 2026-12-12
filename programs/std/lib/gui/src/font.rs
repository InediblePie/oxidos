//! Text: the DejaVu fonts of `/usr/share/fonts`, rasterized with anti-aliasing and cached.

use crate::canvas::Canvas;
use crate::raster::Rasterizer;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::Path;

pub const FONT_DIR: &str = "/usr/share/fonts/dejavu";

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Face {
    Regular,
    Bold,
    Mono,
    MonoBold,
}

const FILES: [&str; 4] = ["DejaVuSans.ttf", "DejaVuSans-Bold.ttf", "DejaVuSansMono.ttf", "DejaVuSansMono-Bold.ttf"];

struct Glyph {
    coverage: Vec<u8>,
    width: i32,
    /// Offset of the bitmap's top left corner from the pen position on the baseline.
    left: i32,
    top: i32,
    advance: f32,
}

/// The faces, loaded when first used, and the glyphs drawn so far. A face is its file kept in
/// memory: a glyph's outline is read and rasterized when it is first wanted.
pub struct Fonts {
    dir: std::path::PathBuf,
    faces: [std::cell::OnceCell<ttf_parser::Face<'static>>; 4],
    glyphs: RefCell<HashMap<(char, Face, u16), std::rc::Rc<Glyph>>>,
}

impl Fonts {
    /// Fails if the regular face cannot be loaded.
    pub fn load() -> io::Result<Fonts> {
        Fonts::from_dir(FONT_DIR)
    }

    pub fn from_dir(dir: impl AsRef<Path>) -> io::Result<Fonts> {
        let fonts = Fonts { dir: dir.as_ref().to_path_buf(), faces: Default::default(), glyphs: Default::default() };
        fonts.load_face(Face::Regular)?;
        Ok(fonts)
    }

    fn load_face(&self, face: Face) -> io::Result<()> {
        let slot = &self.faces[face as usize];
        if slot.get().is_some() {
            return Ok(());
        }
        let path = self.dir.join(FILES[face as usize]);
        let data = std::fs::read(&path).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
        // Kept for as long as the program runs, as a program has one `Fonts`.
        let data: &'static [u8] = data.leak();
        let parsed = ttf_parser::Face::parse(data, 0).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
        let _ = slot.set(parsed);
        Ok(())
    }

    fn face(&self, face: Face) -> &ttf_parser::Face<'static> {
        // A missing face is shown in the regular one.
        let face = if self.load_face(face).is_ok() { face } else { Face::Regular };
        self.faces[face as usize].get().expect("loaded")
    }

    fn glyph(&self, c: char, face: Face, size: u16) -> std::rc::Rc<Glyph> {
        self.glyphs
            .borrow_mut()
            .entry((c, face, size))
            .or_insert_with(|| {
                let f = self.face(face);
                let id = f.glyph_index(c).unwrap_or_default();
                let scale = f32::from(size) / f32::from(f.units_per_em());
                let advance = f32::from(f.glyph_hor_advance(id).unwrap_or(0)) * scale;
                let mut glyph = Glyph { coverage: Vec::new(), width: 0, left: 0, top: 0, advance };
                if let Some(b) = f.glyph_bounding_box(id) {
                    glyph.left = (f32::from(b.x_min) * scale).floor() as i32;
                    glyph.top = (-f32::from(b.y_max) * scale).floor() as i32;
                    glyph.width = (f32::from(b.x_max) * scale).ceil() as i32 - glyph.left + 1;
                    let height = (-f32::from(b.y_min) * scale).ceil() as i32 - glyph.top;
                    let mut raster = Rasterizer::new(glyph.width.max(1) as usize, height.max(1) as usize);
                    let mut pen = Outline { raster: &mut raster, scale, left: glyph.left as f32, top: glyph.top as f32, start: (0.0, 0.0), at: (0.0, 0.0) };
                    f.outline_glyph(id, &mut pen);
                    glyph.coverage = raster.coverage();
                }
                std::rc::Rc::new(glyph)
            })
            .clone()
    }

    /// (above the baseline, height of a line) in pixels.
    pub fn line_metrics(&self, face: Face, size: u16) -> (i32, i32) {
        let f = self.face(face);
        let scale = f32::from(size) / f32::from(f.units_per_em());
        let height = i32::from(f.ascender()) - i32::from(f.descender()) + i32::from(f.line_gap());
        ((f32::from(f.ascender()) * scale).round() as i32, (height as f32 * scale).ceil() as i32)
    }

    pub fn line_height(&self, face: Face, size: u16) -> i32 {
        self.line_metrics(face, size).1
    }

    /// The width of one character cell of a monospaced face.
    pub fn cell_width(&self, face: Face, size: u16) -> i32 {
        self.glyph('M', face, size).advance.round() as i32
    }

    pub fn width(&self, text: &str, face: Face, size: u16) -> i32 {
        text.chars().map(|c| self.glyph(c, face, size).advance).sum::<f32>().ceil() as i32
    }

    /// Draw `text` with the top of its line at `y`; returns the width.
    pub fn draw(&self, canvas: &mut Canvas, x: i32, y: i32, text: &str, face: Face, size: u16, color: u32) -> i32 {
        let baseline = y + self.line_metrics(face, size).0;
        let mut pen = 0.0f32;
        for c in text.chars() {
            let g = self.glyph(c, face, size);
            canvas.mask(x + pen.round() as i32 + g.left, baseline + g.top, g.width, &g.coverage, color);
            pen += g.advance;
        }
        pen.ceil() as i32
    }

    /// One character in a cell of a terminal grid.
    pub fn draw_cell(&self, canvas: &mut Canvas, x: i32, y: i32, c: char, face: Face, size: u16, color: u32) {
        let baseline = y + self.line_metrics(face, size).0;
        let g = self.glyph(c, face, size);
        canvas.mask(x + g.left, baseline + g.top, g.width, &g.coverage, color);
    }

    /// `text` shortened with an ellipsis to fit `width`.
    pub fn fit(&self, text: &str, face: Face, size: u16, width: i32) -> String {
        if self.width(text, face, size) <= width {
            return text.to_string();
        }
        let mut s = text.to_string();
        while !s.is_empty() && self.width(&format!("{s}…"), face, size) > width {
            s.pop();
        }
        format!("{s}…")
    }
}

/// Turns the outline of a glyph (font units, y up) into lines in the bitmap (pixels, y down).
struct Outline<'a> {
    raster: &'a mut Rasterizer,
    scale: f32,
    left: f32,
    top: f32,
    start: (f32, f32),
    at: (f32, f32),
}

impl Outline<'_> {
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.scale - self.left, -y * self.scale - self.top)
    }
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = self.point(x, y);
        self.start = self.at;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.point(x, y);
        self.raster.line(self.at, to);
        self.at = to;
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (c, to) = (self.point(x1, y1), self.point(x, y));
        self.raster.quad(self.at, c, to);
        self.at = to;
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (a, b, to) = (self.point(x1, y1), self.point(x2, y2), self.point(x, y));
        self.raster.cubic(self.at, a, b, to);
        self.at = to;
    }
    fn close(&mut self) {
        self.raster.line(self.at, self.start);
        self.at = self.start;
    }
}
