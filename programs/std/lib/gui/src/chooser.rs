//! The dialog that asks for a file to open or a name to save under.

use crate::Rect;
use crate::font::Face;
use crate::icons::{self, Icon};
use crate::keys::Key;
use crate::theme;
use crate::ui::{Look, Scroll, Ui};
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Chosen {
    /// Still open.
    Waiting,
    Cancelled,
    Picked(PathBuf),
}

/// Show it every frame while it is wanted: [`Ui::shield_all`] first, this last.
pub struct Chooser {
    title: String,
    dir: PathBuf,
    name: String,
    save: bool,
    /// Only files with these extensions are listed (all if empty).
    extensions: &'static [&'static str],
    /// (name, is a directory), directories first.
    entries: Vec<(String, bool)>,
    scroll: Scroll,
    selected: Option<usize>,
    started: bool,
}

/// What is in `dir`, directories first, each half by name.
fn read(dir: &Path, extensions: &[&str]) -> Vec<(String, bool)> {
    let mut entries: Vec<(String, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let is_dir = std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir());
            (e.file_name().to_string_lossy().into_owned(), is_dir)
        })
        .filter(|(name, is_dir)| {
            !name.starts_with('.')
                && (*is_dir || extensions.is_empty() || name.rsplit_once('.').is_some_and(|(_, x)| extensions.iter().any(|e| x.eq_ignore_ascii_case(e))))
        })
        .collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    entries
}

impl Chooser {
    /// `start` is a file or directory to begin at.
    pub fn new(title: &str, start: &Path, save: bool, extensions: &'static [&'static str]) -> Chooser {
        let (dir, name) = if start.is_dir() {
            (start.to_path_buf(), String::new())
        } else {
            let dir = start.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("/root"));
            (dir.to_path_buf(), start.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
        };
        let entries = read(&dir, extensions);
        Chooser { title: title.to_string(), dir, name, save, extensions, entries, scroll: Scroll::default(), selected: None, started: false }
    }

    fn enter(&mut self, dir: PathBuf) {
        self.entries = read(&dir, self.extensions);
        self.dir = dir;
        self.scroll = Scroll::default();
        self.selected = None;
    }

    fn accept(&mut self) -> Chosen {
        if self.name.is_empty() {
            return Chosen::Waiting;
        }
        // A whole path may have been typed.
        let path = self.dir.join(&self.name);
        if path.is_dir() {
            self.name.clear();
            self.enter(path);
            return Chosen::Waiting;
        }
        if !self.save && !path.exists() {
            return Chosen::Waiting;
        }
        Chosen::Picked(path)
    }

    pub fn show(&mut self, ui: &mut Ui) -> Chosen {
        if !self.started {
            self.started = true;
            ui.grab_keyboard();
        }
        let body = ui.dialog(&self.title, 460, 420);
        let mut result = Chosen::Waiting;
        let up = Rect::new(body.x, body.y, 30, 28);
        if ui.tool_at(up, Icon::Up, self.dir.parent().is_some())
            && let Some(parent) = self.dir.parent()
        {
            self.enter(parent.to_path_buf());
        }
        ui.text_at(Rect::new(body.x + 38, body.y, body.w - 38, 28), &self.dir.display().to_string(), Face::Mono, theme::FONT_SMALL, theme::DIM);
        let list = Rect::new(body.x, body.y + 34, body.w, (body.h - 34 - 88).max(56));
        let (entries, selected) = (&self.entries, self.selected);
        let event = ui.list_at(list, &mut self.scroll, entries.len(), 26, &|i| selected == Some(i), |ui, row| {
            let (name, is_dir) = &entries[row.index];
            let icon = icons::for_file(name, *is_dir, false);
            icons::draw(&mut ui.canvas, icon, Rect::new(row.rect.x + 6, row.rect.y + 3, 20, 20), theme::TEXT);
            ui.text_at(Rect::new(row.rect.x + 34, row.rect.y, row.rect.w - 40, row.rect.h), name, Face::Regular, theme::FONT, theme::TEXT);
        });
        if let Some(i) = event.clicked {
            self.selected = Some(i);
            if !self.entries[i].1 {
                self.name = self.entries[i].0.clone();
            }
        }
        if let Some(i) = event.activated {
            if self.entries[i].1 {
                let next = self.dir.join(&self.entries[i].0);
                self.enter(next);
            } else {
                self.name = self.entries[i].0.clone();
                result = self.accept();
            }
        }
        let field = Rect::new(body.x, list.bottom() + 10, body.w, 32);
        let hint = if self.save { "File name" } else { "File name, or pick one" };
        if ui.field_at(field, &mut self.name, hint, false) {
            result = self.accept();
        }
        let y = field.bottom() + 10;
        let verb = if self.save { "Save" } else { "Open" };
        if ui.button_at(Rect::new(body.right() - 92, y, 92, 30), None, verb, Look::Primary) {
            result = self.accept();
        }
        if ui.button_at(Rect::new(body.right() - 192, y, 92, 30), None, "Cancel", Look::Normal) || ui.keys().iter().any(|k| k.0 == Key::Escape) {
            result = Chosen::Cancelled;
        }
        result
    }
}
