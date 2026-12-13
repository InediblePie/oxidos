//! `gview [FILE]`: look at pictures (PNG and PPM).

use gui::chooser::{Chooser, Chosen};
use gui::prefs;
use gui::{App, Face, Icon, Key, Look, Rect, Ui, Window, rgb, theme};
use picture::Image;
use std::path::{Path, PathBuf};

const TOOLBAR: i32 = 44;
const STATUS: i32 = 26;
const EXTENSIONS: &[&str] = &["png", "ppm"];

#[derive(Default)]
struct Viewer {
    path: Option<PathBuf>,
    image: Option<Image>,
    error: String,
    /// The other pictures in the folder, by name.
    siblings: Vec<PathBuf>,
    /// Screen pixels for one of the picture's; `None` fits the window.
    zoom: Option<f32>,
    /// How far the middle of the picture is from the middle of the window.
    pan: (i32, i32),
    /// Where the pointer and the pan were when a drag began.
    drag: Option<(i32, i32, i32, i32)>,
    chooser: Option<Chooser>,
    message: String,
    title_changed: bool,
}

fn pictures_in(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| EXTENSIONS.iter().any(|e| x.eq_ignore_ascii_case(e))))
        .collect();
    all.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    all
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".to_string()))
}

/// The largest size with the picture's shape inside `w` by `h`, never larger than it is.
fn fit_scale(image: (usize, usize), w: i32, h: i32) -> f32 {
    (w as f32 / image.0.max(1) as f32).min(h as f32 / image.1.max(1) as f32).min(1.0)
}

impl Viewer {
    fn open(&mut self, path: PathBuf) {
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let read = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|d| picture::decode(&d).map_err(|e| e.to_string()));
        match read {
            Ok(image) => {
                self.image = Some(image);
                self.error.clear();
            }
            Err(e) => {
                self.image = None;
                self.error = e;
            }
        }
        self.siblings = path.parent().map_or_else(Vec::new, pictures_in);
        self.path = Some(path);
        self.zoom = None;
        self.pan = (0, 0);
        self.message.clear();
        self.title_changed = true;
    }

    /// The next or the previous picture in the folder.
    fn step(&mut self, by: isize) {
        let count = self.siblings.len() as isize;
        if count == 0 {
            return;
        }
        let at = self.path.as_ref().and_then(|p| self.siblings.iter().position(|s| s == p)).map_or(0, |i| i as isize);
        self.open(self.siblings[(at + by).rem_euclid(count) as usize].clone());
    }

    fn choose(&mut self) {
        let start = self.path.as_ref().and_then(|p| p.parent()).map_or_else(
            || {
                let pictures = home().join("Pictures");
                if pictures.is_dir() { pictures } else { home() }
            },
            Path::to_path_buf,
        );
        self.chooser = Some(Chooser::new("Open a picture", &start, false, EXTENSIONS));
    }

    fn set_wallpaper(&mut self, ui: &mut Ui) {
        let Some(path) = &self.path else { return };
        let mut p = prefs::current();
        p.wallpaper = path.display().to_string();
        match p.save() {
            Ok(()) => {
                ui.prefs_changed();
                self.message = "Set as the wallpaper".to_string();
            }
            Err(e) => self.message = format!("Cannot save the setting: {e}"),
        }
    }

    fn scaled(&mut self, by: f32, view: Rect) {
        let Some(image) = &self.image else { return };
        let now = self.zoom.unwrap_or_else(|| fit_scale((image.width, image.height), view.w, view.h));
        let next = (now * by).clamp(0.05, 16.0);
        // What is in the middle stays there.
        self.pan = ((self.pan.0 as f32 * next / now) as i32, (self.pan.1 as f32 * next / now) as i32);
        self.zoom = Some(next);
    }

    fn picture(&mut self, ui: &mut Ui, view: Rect) {
        ui.canvas.fill(view, rgb(0x10, 0x12, 0x18));
        let Some(image) = &self.image else {
            let text = if self.error.is_empty() { "Open a picture to look at it".to_string() } else { format!("Cannot show it: {}", self.error) };
            let w = ui.fonts.width(&text, Face::Regular, theme::FONT).min(view.w);
            ui.text_at(Rect::new(view.x + (view.w - w) / 2, view.y + view.h / 2 - 12, w + 1, 24), &text, Face::Regular, theme::FONT, theme::DIM);
            return;
        };
        let scale = self.zoom.unwrap_or_else(|| fit_scale((image.width, image.height), view.w, view.h));
        let (w, h) = (((image.width as f32 * scale) as i32).max(1), ((image.height as f32 * scale) as i32).max(1));
        if ui.pressed_in(view) {
            self.drag = Some((ui.input.x, ui.input.y, self.pan.0, self.pan.1));
        }
        match self.drag {
            Some((x, y, px, py)) if ui.input.down => self.pan = (px + ui.input.x - x, py + ui.input.y - y),
            _ => self.drag = None,
        }
        // Only a picture larger than the window moves, and never out of it.
        let most = (((w - view.w) / 2).max(0), ((h - view.h) / 2).max(0));
        self.pan = (self.pan.0.clamp(-most.0, most.0), self.pan.1.clamp(-most.1, most.1));
        let to = Rect::new(view.x + (view.w - w) / 2 + self.pan.0, view.y + (view.h - h) / 2 + self.pan.1, w, h);
        ui.canvas.clipped(view, |c| c.image(to, &image.pixels, image.width, image.height));
    }
}

impl App for Viewer {
    fn title(&mut self) -> Option<String> {
        std::mem::take(&mut self.title_changed).then(|| {
            let name = self.path.as_ref().and_then(|p| p.file_name()).map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            format!("{name} - Image Viewer")
        })
    }

    fn ui(&mut self, ui: &mut Ui) {
        let bounds = ui.canvas.bounds();
        let view = Rect::new(0, TOOLBAR, bounds.w, bounds.h - TOOLBAR - STATUS);
        if self.chooser.is_some() {
            ui.shield_all();
        } else {
            for (key, _) in ui.keys() {
                match key {
                    Key::Left | Key::PageUp | Key::Backspace => self.step(-1),
                    Key::Right | Key::PageDown | Key::Char(' ') => self.step(1),
                    Key::Char('+' | '=') => self.scaled(1.25, view),
                    Key::Char('-') => self.scaled(0.8, view),
                    Key::Char('0') => (self.zoom, self.pan) = (None, (0, 0)),
                    Key::Char('1') => self.zoom = Some(1.0),
                    Key::Ctrl('o') => self.choose(),
                    _ => {}
                }
            }
            if ui.hovering(view) && ui.input.scroll != 0 {
                self.scaled(if ui.input.scroll < 0 { 1.25 } else { 0.8 }, view);
            }
        }

        self.picture(ui, view);

        ui.canvas.fill(Rect::new(0, 0, bounds.w, TOOLBAR), theme::SIDEBAR);
        ui.canvas.fill(Rect::new(0, TOOLBAR - 1, bounds.w, 1), theme::BORDER);
        let tool = |i: i32| Rect::new(8 + i * 34, 6, 32, 32);
        if ui.tool_at(tool(0), Icon::Open, true) {
            self.choose();
        }
        let several = self.siblings.len() > 1;
        if ui.tool_at(tool(1), Icon::Back, several) {
            self.step(-1);
        }
        if ui.tool_at(tool(2), Icon::Forward, several) {
            self.step(1);
        }
        let shown = self.image.is_some();
        if ui.tool_at(tool(3), Icon::Minus, shown) {
            self.scaled(0.8, view);
        }
        if ui.tool_at(tool(4), Icon::Plus, shown) {
            self.scaled(1.25, view);
        }
        let look = if !shown { Look::Disabled } else if self.zoom.is_none() { Look::Chosen } else { Look::Flat };
        if ui.button_at(Rect::new(184, 7, 44, 30), None, "Fit", look) {
            (self.zoom, self.pan) = (None, (0, 0));
        }
        if ui.button_at(Rect::new(232, 7, 44, 30), None, "1:1", if shown { Look::Flat } else { Look::Disabled }) {
            self.zoom = Some(1.0);
        }
        if bounds.w >= 450 && ui.button_at(Rect::new(bounds.w - 158, 7, 150, 30), None, "Set as wallpaper", if shown { Look::Normal } else { Look::Disabled }) {
            self.set_wallpaper(ui);
        }

        let status = Rect::new(0, bounds.h - STATUS, bounds.w, STATUS);
        ui.canvas.fill(status, theme::SIDEBAR);
        if let Some(image) = &self.image {
            let scale = self.zoom.unwrap_or_else(|| fit_scale((image.width, image.height), view.w, view.h));
            let mut left = format!("{} × {}   {:.0}%", image.width, image.height, scale * 100.0);
            if !self.message.is_empty() {
                left = format!("{left}   {}", self.message);
            }
            ui.text_at(Rect::new(10, status.y, bounds.w - 90, STATUS), &left, Face::Regular, theme::FONT_SMALL, theme::DIM);
        }
        if let Some(i) = self.path.as_ref().and_then(|p| self.siblings.iter().position(|s| s == p)) {
            let text = format!("{} of {}", i + 1, self.siblings.len());
            ui.text_right(Rect::new(0, status.y, bounds.w - 10, STATUS), &text, Face::Regular, theme::FONT_SMALL, theme::DIM);
        }

        if let Some(mut chooser) = self.chooser.take() {
            match chooser.show(ui) {
                Chosen::Waiting => self.chooser = Some(chooser),
                Chosen::Cancelled => ui.repaint(),
                Chosen::Picked(path) => {
                    self.open(path);
                    ui.repaint();
                }
            }
        }
    }
}

fn main() {
    let mut app = Viewer::default();
    if let Some(arg) = std::env::args().nth(1) {
        app.open(PathBuf::from(arg));
    }
    let window = Window::new("Image Viewer", 720, 520).icon(Icon::ImageFile);
    if let Err(e) = gui::run(window, app) {
        eprintln!("gview: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn small_pictures_are_not_enlarged_to_fit() {
        assert_eq!(super::fit_scale((10, 10), 500, 500), 1.0);
        assert_eq!(super::fit_scale((1000, 500), 500, 500), 0.5);
    }
}
