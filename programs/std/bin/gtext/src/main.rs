//! `gtext [FILE]`: edit a text file.

use gui::chooser::{Chooser, Chosen};
use gui::editor;
use gui::textbuf::TextBuf;
use gui::{App, Face, Icon, Key, Look, Rect, Ui, Window, rgb, theme};
use std::path::{Path, PathBuf};
use syntax::{Kind, Language, LexState};

const TOOLBAR: i32 = 44;
const STATUS: i32 = 26;
const FIND: i32 = 42;
/// Larger files are refused: every line is kept in memory twice over.
const MOST: u64 = 8 << 20;

/// What was asked for while there were unsaved changes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Then {
    New,
    Open,
    Quit,
}

enum Dialog {
    None,
    /// Save the changes first?
    Unsaved(Then),
    Open(Chooser),
    /// Save under a new name, then go on.
    SaveAs(Chooser, Option<Then>),
    Error(String),
}

struct Editor {
    buffer: TextBuf,
    view: editor::View,
    path: Option<PathBuf>,
    language: Language,
    /// Where each line starts for the highlighter, and the text those were worked out for.
    states: Vec<LexState>,
    lexed: u64,
    dialog: Dialog,
    finding: bool,
    needle: String,
    not_found: bool,
    message: String,
    quit: bool,
    title: String,
}

fn color(kind: Kind) -> u32 {
    match kind {
        Kind::Normal => theme::TEXT,
        Kind::Keyword => theme::PURPLE,
        Kind::Type => rgb(0x5F, 0xD0, 0xD8),
        Kind::Function | Kind::Macro => rgb(0x7A, 0xB4, 0xFF),
        Kind::String | Kind::Char => theme::GOOD,
        Kind::Number | Kind::Constant => theme::WARN,
        Kind::Comment | Kind::DocComment => rgb(0x6C, 0x75, 0x90),
        Kind::Lifetime => rgb(0xF5, 0xD9, 0x8B),
        Kind::Attribute => rgb(0x9A, 0xC8, 0xC0),
    }
}

/// The text of a file that can be edited.
fn load(path: &Path) -> Result<String, String> {
    let size = match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => return Err("it is not a file".to_string()),
        Ok(m) => m.len(),
        // A new file.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.to_string()),
    };
    if size > MOST {
        return Err("it is too large to edit here".to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Err("it is not a text file".to_string());
    }
    String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())
}

impl Editor {
    fn new() -> Editor {
        Editor {
            buffer: TextBuf::new(""),
            view: editor::View::default(),
            path: None,
            language: Language::Plain,
            states: Vec::new(),
            lexed: 0,
            dialog: Dialog::None,
            finding: false,
            needle: String::new(),
            not_found: false,
            message: String::new(),
            quit: false,
            title: String::new(),
        }
    }

    fn take(&mut self, path: Option<PathBuf>, text: &str) {
        self.buffer = TextBuf::new(text);
        self.view = editor::View::default();
        self.language = path.as_ref().map_or(Language::Plain, |p| Language::from_path(&p.to_string_lossy()));
        self.path = path;
        self.states.clear();
        self.message.clear();
    }

    fn open(&mut self, path: PathBuf) {
        match load(&path) {
            Ok(text) => self.take(Some(path), &text),
            Err(e) => self.dialog = Dialog::Error(format!("Cannot open {}: {e}", path.display())),
        }
    }

    /// Write the file under its name. False if that failed (and says why).
    fn write(&mut self) -> bool {
        let Some(path) = self.path.clone() else { return false };
        match std::fs::write(&path, self.buffer.text()) {
            Ok(()) => {
                self.buffer.mark_saved();
                self.message = "Saved".to_string();
                true
            }
            Err(e) => {
                self.dialog = Dialog::Error(format!("Cannot save {}: {e}", path.display()));
                false
            }
        }
    }

    fn save_as(&mut self, then: Option<Then>) {
        let start = self.path.clone().unwrap_or_else(|| home().join("untitled.txt"));
        self.dialog = Dialog::SaveAs(Chooser::new("Save as", &start, true, &[]), then);
    }

    fn save(&mut self) {
        if self.path.is_none() {
            self.save_as(None);
        } else {
            self.write();
        }
    }

    /// Do `what`, asking about unsaved changes first.
    fn ask(&mut self, what: Then) {
        if self.buffer.modified() {
            self.dialog = Dialog::Unsaved(what);
        } else {
            self.proceed(what);
        }
    }

    fn proceed(&mut self, what: Then) {
        match what {
            Then::New => self.take(None, ""),
            Then::Open => {
                let start = self.path.as_ref().and_then(|p| p.parent()).map_or_else(home, Path::to_path_buf);
                self.dialog = Dialog::Open(Chooser::new("Open a file", &start, false, &[]));
            }
            Then::Quit => self.quit = true,
        }
    }

    fn find(&mut self) {
        self.not_found = !self.buffer.find(&self.needle);
        self.view.follow();
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        for (key, _) in ui.keys() {
            match key {
                Key::Ctrl('s') => self.save(),
                Key::Ctrl('o') => self.ask(Then::Open),
                Key::Ctrl('n') => self.ask(Then::New),
                Key::Ctrl('q') => self.ask(Then::Quit),
                Key::Ctrl('f') => {
                    let selected = self.buffer.selected_text();
                    if !selected.is_empty() && !selected.contains('\n') {
                        self.needle = selected;
                    }
                    self.finding = true;
                    ui.grab_keyboard();
                }
                // The next match, with or without the bar.
                Key::Ctrl('g') => self.find(),
                Key::Escape => self.finding = false,
                _ => {}
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, width: i32) {
        ui.canvas.fill(Rect::new(0, 0, width, TOOLBAR), theme::SIDEBAR);
        ui.canvas.fill(Rect::new(0, TOOLBAR - 1, width, 1), theme::BORDER);
        let mut x = 8;
        let mut button = |ui: &mut Ui, icon, text, w, look| {
            let r = Rect::new(x, 7, w, 30);
            x += w + 4;
            ui.button_at(r, Some(icon), text, look)
        };
        if button(ui, Icon::File, "New", 72, Look::Flat) {
            self.ask(Then::New);
        }
        if button(ui, Icon::Open, "Open", 78, Look::Flat) {
            self.ask(Then::Open);
        }
        let saveable = if self.buffer.modified() || self.path.is_none() { Look::Flat } else { Look::Disabled };
        if button(ui, Icon::Save, "Save", 74, saveable) {
            self.save();
        }
        if button(ui, Icon::Save, "Save as", 94, Look::Flat) {
            self.save_as(None);
        }
        if button(ui, Icon::Search, "Find", 72, if self.finding { Look::Chosen } else { Look::Flat }) {
            self.finding = !self.finding;
            if self.finding {
                ui.grab_keyboard();
            }
        }
        if width >= 560 {
            if ui.button_at(Rect::new(width - 154, 7, 72, 30), Some(Icon::Back), "Undo", Look::Flat) {
                self.buffer.undo();
                self.view.follow();
            }
            if ui.button_at(Rect::new(width - 80, 7, 72, 30), Some(Icon::Forward), "Redo", Look::Flat) {
                self.buffer.redo();
                self.view.follow();
            }
        }
    }

    fn find_bar(&mut self, ui: &mut Ui, r: Rect) {
        ui.canvas.fill(r, theme::SIDEBAR);
        ui.canvas.fill(Rect::new(r.x, r.y, r.w, 1), theme::BORDER);
        let before = self.needle.clone();
        let field = Rect::new(8, r.y + 6, (r.w - 220).max(80), 30);
        if ui.field_at(field, &mut self.needle, "Find in this file", false) {
            self.find();
        }
        if self.needle != before {
            self.not_found = false;
        }
        if ui.button_at(Rect::new(field.right() + 8, r.y + 6, 80, 30), None, "Next", Look::Primary) {
            self.find();
        }
        if ui.button_at(Rect::new(field.right() + 92, r.y + 6, 30, 30), None, "×", Look::Flat) || gui::keys::parse(&ui.input.keys).contains(&Key::Escape) {
            self.finding = false;
            ui.release_keyboard();
            ui.repaint();
        }
        if self.not_found {
            ui.text_at(Rect::new(field.right() + 130, r.y + 6, 90, 30), "Not found", Face::Regular, theme::FONT_SMALL, theme::BAD);
        }
    }

    fn text(&mut self, ui: &mut Ui, area: Rect) {
        let (states, lexed, language) = (&mut self.states, &mut self.lexed, self.language);
        let mut kinds = Vec::new();
        editor::edit(ui, area, &mut self.buffer, &mut self.view, &mut |buffer, line, ink| {
            if language == Language::Plain {
                ink.fill(theme::TEXT);
                return;
            }
            if *lexed != buffer.version {
                states.clear();
                *lexed = buffer.version;
            }
            // Lex up to this line from the last one already known.
            if states.is_empty() {
                states.push(LexState::Normal);
            }
            while states.len() <= line {
                let mut state = states[states.len() - 1];
                language.highlight_line(buffer.line(states.len() - 1), &mut state, &mut kinds);
                states.push(state);
            }
            let mut state = states[line];
            language.highlight_line(buffer.line(line), &mut state, &mut kinds);
            ink.clear();
            ink.extend(kinds.iter().map(|&k| color(k)));
        });
    }

    fn dialog(&mut self, ui: &mut Ui) {
        // Not `ui.keys()`: everything behind the box is shielded from them.
        let keys = gui::keys::parse(&ui.input.keys);
        let (escape, enter) = (keys.contains(&Key::Escape), keys.contains(&Key::Enter));
        let mut dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let mut keep = true;
        match &mut dialog {
            Dialog::None => return,
            Dialog::Unsaved(then) => {
                let body = ui.dialog("Unsaved changes", 400, 96);
                let name = self.name();
                let question = ui.fonts.fit(&format!("Save the changes to {name}?"), Face::Regular, theme::FONT, body.w);
                ui.text_at(Rect::new(body.x, body.y, body.w, 24), &question, Face::Regular, theme::FONT, theme::TEXT);
                let y = body.bottom() - 30;
                let save = ui.button_at(Rect::new(body.right() - 100, y, 100, 30), None, "Save", Look::Primary);
                let discard = ui.button_at(Rect::new(body.right() - 208, y, 100, 30), None, "Discard", Look::Danger);
                let cancel = ui.button_at(Rect::new(body.x, y, 100, 30), None, "Cancel", Look::Normal);
                let then = then.clone();
                if save || enter {
                    keep = false;
                    if self.path.is_none() {
                        self.save_as(Some(then));
                    } else if self.write() {
                        self.proceed(then);
                    }
                } else if discard {
                    keep = false;
                    self.proceed(then);
                } else if cancel || escape {
                    keep = false;
                }
            }
            Dialog::Open(chooser) => match chooser.show(ui) {
                Chosen::Waiting => {}
                Chosen::Cancelled => keep = false,
                Chosen::Picked(path) => {
                    keep = false;
                    self.open(path);
                }
            },
            Dialog::SaveAs(chooser, then) => match chooser.show(ui) {
                Chosen::Waiting => {}
                Chosen::Cancelled => keep = false,
                Chosen::Picked(path) => {
                    keep = false;
                    let before = self.path.replace(path);
                    let then = then.clone();
                    if self.write() {
                        self.language = self.path.as_ref().map_or(Language::Plain, |p| Language::from_path(&p.to_string_lossy()));
                        self.states.clear();
                        if let Some(then) = then {
                            self.proceed(then);
                        }
                    } else {
                        self.path = before;
                    }
                }
            },
            Dialog::Error(text) => {
                let body = ui.dialog("Something went wrong", 440, 96);
                let line = ui.fonts.fit(text, Face::Regular, theme::FONT, body.w);
                ui.text_at(Rect::new(body.x, body.y, body.w, 24), &line, Face::Regular, theme::FONT, theme::TEXT);
                if ui.button_at(Rect::new(body.right() - 100, body.bottom() - 30, 100, 30), None, "OK", Look::Primary) || enter || escape {
                    keep = false;
                }
            }
        }
        if keep {
            self.dialog = dialog;
        } else {
            ui.release_keyboard();
            ui.repaint();
        }
    }

    fn name(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled".to_string(), |n| n.to_string_lossy().into_owned())
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".to_string()))
}

impl App for Editor {
    fn running(&self) -> bool {
        !self.quit
    }

    fn close_requested(&mut self) -> bool {
        if !self.buffer.modified() {
            return true;
        }
        self.dialog = Dialog::Unsaved(Then::Quit);
        false
    }

    fn title(&mut self) -> Option<String> {
        let mark = if self.buffer.modified() { "• " } else { "" };
        let title = format!("{mark}{} - Text Editor", self.name());
        (title != self.title).then(|| {
            self.title = title.clone();
            title
        })
    }

    fn ui(&mut self, ui: &mut Ui) {
        let bounds = ui.canvas.bounds();
        let modal = !matches!(self.dialog, Dialog::None);
        if modal {
            ui.shield_all();
        } else {
            self.keyboard(ui);
        }
        self.toolbar(ui, bounds.w);
        let find = if self.finding { FIND } else { 0 };
        let area = Rect::new(0, TOOLBAR, bounds.w, bounds.h - TOOLBAR - STATUS - find);
        self.text(ui, area);
        if self.finding {
            self.find_bar(ui, Rect::new(0, area.bottom(), bounds.w, FIND));
        }

        let status = Rect::new(0, bounds.h - STATUS, bounds.w, STATUS);
        ui.canvas.fill(status, theme::SIDEBAR);
        ui.canvas.fill(Rect::new(0, status.y, bounds.w, 1), theme::BORDER);
        let at = self.buffer.cursor;
        let mut left = format!("Line {}, column {}", at.line + 1, at.col + 1);
        if !self.message.is_empty() && !self.buffer.modified() {
            left = format!("{left} — {}", self.message);
        }
        ui.text_at(Rect::new(10, status.y, bounds.w / 2, STATUS), &left, Face::Regular, theme::FONT_SMALL, theme::DIM);
        let right = format!("{} lines   {}", self.buffer.line_count(), self.language.name());
        ui.text_right(Rect::new(0, status.y, bounds.w - 10, STATUS), &right, Face::Regular, theme::FONT_SMALL, theme::DIM);

        // A box opened just now is drawn from the next frame.
        if modal {
            self.dialog(ui);
        } else if !matches!(self.dialog, Dialog::None) {
            ui.release_keyboard();
            ui.repaint();
        }
    }
}

fn main() {
    let mut app = Editor::new();
    if let Some(arg) = std::env::args().nth(1) {
        app.open(PathBuf::from(arg));
    }
    let window = Window::new("Text Editor", 720, 500).icon(Icon::TextFile);
    if let Err(e) = gui::run(window, app) {
        eprintln!("gtext: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_is_opened() {
        let dir = std::env::temp_dir().join(format!("gtext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f");
        assert_eq!(load(&file), Ok(String::new()));
        std::fs::write(&file, "one\n").unwrap();
        assert_eq!(load(&file), Ok("one\n".to_string()));
        std::fs::write(&file, b"a\0b").unwrap();
        assert!(load(&file).is_err());
        assert!(load(&dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
