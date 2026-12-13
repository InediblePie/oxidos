//! `gfiles [DIRECTORY]`: look through folders, open what is in them, copy, move and delete.

mod ops;

use gui::icons::{self, Icon};
use gui::prefs;
use gui::{App, Face, Item, Key, Look, Menu, MenuEvent, Rect, Scroll, Ui, Waker, Window, theme};
use ops::{Entry, Order};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const SIDEBAR: i32 = 150;
const TOOLBAR: i32 = 44;
const HEADER: i32 = 24;
const STATUS: i32 = 26;
const ROW: i32 = 28;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Do {
    Open,
    OpenWithEditor,
    TerminalHere,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    NewFolder,
    NewFile,
    Hidden,
    Properties,
}

enum Dialog {
    None,
    Rename { from: PathBuf, name: String },
    New { folder: bool, name: String },
    Delete { path: PathBuf },
    Properties { path: PathBuf, lines: Vec<(&'static str, String)> },
    Error(String),
}

/// A copy, move or delete running beside the window.
struct Job {
    label: String,
    /// The path to show afterwards, or what went wrong.
    result: Arc<Mutex<Option<Result<Option<PathBuf>, String>>>>,
}

struct Files {
    dir: PathBuf,
    /// Folders gone through, and those gone back from.
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    entries: Vec<Entry>,
    /// Why the folder could not be read.
    unreadable: Option<String>,
    selected: Option<usize>,
    scroll: Scroll,
    places: Vec<(Icon, String, PathBuf)>,
    hidden: bool,
    order: Order,
    reverse: bool,
    path: String,
    /// What Paste would put here, and whether it moves.
    held: Option<(PathBuf, bool)>,
    menu: Option<(Menu, Vec<Do>)>,
    dialog: Dialog,
    job: Option<Job>,
    free: String,
    waker: Option<Waker>,
    title_changed: bool,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".to_string()))
}

fn places() -> Vec<(Icon, String, PathBuf)> {
    let home = home();
    let mut all = vec![(Icon::Home, "Home".to_string(), home.clone())];
    all.push((Icon::ImageFile, "Pictures".to_string(), home.join("Pictures")));
    all.push((Icon::Disk, "File system".to_string(), PathBuf::from("/")));
    for (name, path) in [("Temporary", "/tmp"), ("Settings files", "/etc"), ("Logs", "/var/log"), ("Manuals", "/usr/share/doc"), ("Mounted", "/mnt")] {
        all.push((Icon::Folder, name.to_string(), PathBuf::from(path)));
    }
    all.retain(|p| p.2.is_dir() || p.1 == "Pictures");
    all
}

#[cfg(target_os = "rustos")]
fn free_space(dir: &Path) -> String {
    let p = prefs::current();
    std::os::rustos::fs::statfs(dir).map_or_else(|_| String::new(), |s| format!("{} free", p.bytes(s.free_blocks * u64::from(s.block_size))))
}

#[cfg(not(target_os = "rustos"))]
fn free_space(_dir: &Path) -> String {
    String::new()
}

/// Owner, group and permissions, for the properties box.
#[cfg(target_os = "rustos")]
fn ownership(m: &std::fs::Metadata) -> Vec<(&'static str, String)> {
    use std::os::rustos::fs::MetadataExt;
    vec![("Owner", format!("user {}, group {}", m.uid(), m.gid())), ("Permissions", permissions(m.mode()))]
}

#[cfg(not(target_os = "rustos"))]
fn ownership(_m: &std::fs::Metadata) -> Vec<(&'static str, String)> {
    Vec::new()
}

/// Such as `rwxr-xr-x (755)`.
#[cfg_attr(not(target_os = "rustos"), allow(dead_code))]
fn permissions(mode: u32) -> String {
    let letters: String = (0..9).map(|i| if mode & (0o400 >> i) != 0 { b"rwxrwxrwx"[i] as char } else { '-' }).collect();
    format!("{letters} ({:o})", mode & 0o7777)
}

fn date(epoch: i64) -> String {
    if epoch == 0 {
        return String::new();
    }
    let t = prefs::current().local(epoch);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute)
}

impl Files {
    fn new(start: PathBuf) -> Files {
        let mut f = Files {
            dir: start,
            back: Vec::new(),
            forward: Vec::new(),
            entries: Vec::new(),
            unreadable: None,
            selected: None,
            scroll: Scroll::default(),
            places: places(),
            hidden: false,
            order: Order::Name,
            reverse: false,
            path: String::new(),
            held: None,
            menu: None,
            dialog: Dialog::None,
            job: None,
            free: String::new(),
            waker: None,
            title_changed: true,
        };
        f.reload();
        f
    }

    fn reload(&mut self) {
        let kept = self.chosen().map(|e| e.name.clone());
        match ops::read(&self.dir, self.hidden) {
            Ok(entries) => {
                self.entries = entries;
                self.unreadable = None;
            }
            Err(e) => {
                self.entries.clear();
                self.unreadable = Some(e.to_string());
            }
        }
        ops::sort(&mut self.entries, self.order, self.reverse);
        self.selected = kept.and_then(|n| self.entries.iter().position(|e| e.name == n));
        self.path = self.dir.display().to_string();
        self.free = free_space(&self.dir);
    }

    fn show(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.selected = None;
        self.scroll = Scroll::default();
        self.title_changed = true;
        self.reload();
    }

    /// Go somewhere new, remembering where we were.
    fn go(&mut self, dir: PathBuf) {
        if dir != self.dir {
            self.back.push(self.dir.clone());
            self.forward.clear();
            self.show(dir);
        }
    }

    fn step(&mut self, back: bool) {
        let (from, to) = if back { (&mut self.back, &mut self.forward) } else { (&mut self.forward, &mut self.back) };
        if let Some(dir) = from.pop() {
            to.push(self.dir.clone());
            self.show(dir);
        }
    }

    fn up(&mut self) {
        let Some(parent) = self.dir.parent().map(Path::to_path_buf) else { return };
        let came_from = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
        self.go(parent);
        // What we came out of stays selected.
        self.selected = came_from.and_then(|n| self.entries.iter().position(|e| e.name == n));
        self.scroll.reveal = self.selected;
    }

    fn chosen(&self) -> Option<&Entry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    fn chosen_path(&self) -> Option<PathBuf> {
        self.chosen().map(|e| self.dir.join(&e.name))
    }

    fn launch(&mut self, program: &str, args: &[&str], dir: Option<&Path>) {
        let mut command = std::process::Command::new(program);
        command.args(args).env_remove("GUI_POSITION").stdin(std::process::Stdio::null());
        if let Some(d) = dir {
            // The terminal starts its shell at HOME unless told otherwise.
            command.current_dir(d).env("GTERM_DIR", d);
        }
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => self.dialog = Dialog::Error(format!("Cannot start {program}: {e}")),
        }
    }

    /// Open the chosen folder, or the chosen file with the program for it.
    fn open(&mut self) {
        let (Some(entry), Some(path)) = (self.chosen().cloned(), self.chosen_path()) else { return };
        if entry.is_dir {
            return self.go(path);
        }
        let shown = path.display().to_string();
        match icons::for_file(&entry.name, false, entry.executable) {
            Icon::ImageFile => self.launch("gview", &[&shown], None),
            // A program runs in a terminal, which stays for what it wrote.
            Icon::Program => self.launch("gterm", &["-e", "/bin/sh", "-c", "\"$1\"; printf '\\n[press Enter]'; read x", "sh", &shown], None),
            _ => self.launch("gtext", &[&shown], None),
        }
    }

    /// Run `work` beside the window; it says what to show afterwards.
    fn start(&mut self, label: String, work: impl FnOnce() -> std::io::Result<Option<PathBuf>> + Send + 'static) {
        let result = Arc::new(Mutex::new(None));
        let (slot, waker) = (result.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let done = work().map_err(|e| e.to_string());
            if let Ok(mut s) = slot.lock() {
                *s = Some(done);
            }
            if let Some(w) = waker {
                w.wake();
            }
        });
        self.job = Some(Job { label, result });
    }

    fn finish_job(&mut self) {
        let done = self.job.as_ref().and_then(|j| j.result.lock().ok()?.take());
        let Some(done) = done else { return };
        let label = self.job.take().map(|j| j.label).unwrap_or_default();
        self.reload();
        match done {
            Ok(Some(path)) if path.parent() == Some(self.dir.as_path()) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                self.selected = name.and_then(|n| self.entries.iter().position(|e| e.name == n));
                self.scroll.reveal = self.selected;
            }
            Ok(_) => {}
            Err(e) => self.dialog = Dialog::Error(format!("{label}: {e}")),
        }
    }

    fn run(&mut self, what: Do) {
        if self.job.is_some() && matches!(what, Do::Paste | Do::Delete | Do::Rename) {
            return;
        }
        match what {
            Do::Open => self.open(),
            Do::OpenWithEditor => {
                if let Some(p) = self.chosen_path() {
                    self.launch("gtext", &[&p.display().to_string()], None);
                }
            }
            Do::TerminalHere => {
                let dir = self.chosen().filter(|e| e.is_dir).and_then(|_| self.chosen_path()).unwrap_or_else(|| self.dir.clone());
                self.launch("gterm", &[], Some(&dir));
            }
            Do::Cut => self.held = self.chosen_path().map(|p| (p, true)),
            Do::Copy => self.held = self.chosen_path().map(|p| (p, false)),
            Do::Paste => {
                let Some((from, moving)) = self.held.clone() else { return };
                if moving {
                    self.held = None;
                }
                let dir = self.dir.clone();
                let name = from.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let verb = if moving { "Moving" } else { "Copying" };
                self.start(format!("{verb} {name}"), move || ops::paste(&from, &dir, moving).map(Some));
            }
            Do::Rename => {
                if let Some(e) = self.chosen() {
                    self.dialog = Dialog::Rename { from: self.dir.join(&e.name), name: e.name.clone() };
                }
            }
            Do::Delete => {
                if let Some(path) = self.chosen_path() {
                    self.dialog = Dialog::Delete { path };
                }
            }
            Do::NewFolder => self.dialog = Dialog::New { folder: true, name: String::new() },
            Do::NewFile => self.dialog = Dialog::New { folder: false, name: String::new() },
            Do::Hidden => {
                self.hidden = !self.hidden;
                self.reload();
            }
            Do::Properties => self.properties(),
        }
    }

    fn properties(&mut self) {
        let path = self.chosen_path().unwrap_or_else(|| self.dir.clone());
        let Ok(m) = std::fs::symlink_metadata(&path) else { return };
        let p = prefs::current();
        let kind = if m.file_type().is_symlink() {
            format!("Link to {}", std::fs::read_link(&path).map_or_else(|_| "?".to_string(), |t| t.display().to_string()))
        } else if m.is_dir() {
            "Folder".to_string()
        } else {
            "File".to_string()
        };
        let mut lines = vec![("Kind", kind), ("In", path.parent().map_or_else(|| "/".to_string(), |d| d.display().to_string()))];
        if m.is_dir() {
            lines.push(("Holds", format!("{} items", std::fs::read_dir(&path).map_or(0, Iterator::count))));
        } else {
            lines.push(("Size", format!("{} ({} bytes)", p.bytes(m.len()), m.len())));
        }
        let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        lines.push(("Modified", date(modified)));
        lines.extend(ownership(&m));
        self.dialog = Dialog::Properties { path, lines };
    }

    fn context_menu(&mut self, x: i32, y: i32) {
        let chosen = self.chosen();
        let mut items: Vec<(Item, Do)> = Vec::new();
        if let Some(e) = chosen {
            items.push((Item::new("Open").icon(Icon::Open).hint("Enter"), Do::Open));
            if !e.is_dir {
                items.push((Item::new("Open in editor").icon(Icon::TextFile), Do::OpenWithEditor));
            }
            items.push((Item::new("Cut").hint("Ctrl+X"), Do::Cut));
            items.push((Item::new("Copy").hint("Ctrl+C"), Do::Copy));
        }
        items.push((Item::new("Paste").hint("Ctrl+V").enabled(self.held.is_some()), Do::Paste));
        if chosen.is_some() {
            items.push((Item::new("Rename").hint("Ctrl+R"), Do::Rename));
            items.push((Item::new("Delete").icon(Icon::Trash).hint("Del"), Do::Delete));
        } else {
            items.push((Item::new("New folder").icon(Icon::Folder).hint("Ctrl+N"), Do::NewFolder));
            items.push((Item::new("New file").icon(Icon::File), Do::NewFile));
            items.push((Item::new(if self.hidden { "Hide hidden files" } else { "Show hidden files" }).icon(Icon::Eye).hint("Ctrl+H"), Do::Hidden));
        }
        items.push((Item::new("Terminal here").icon(Icon::Terminal), Do::TerminalHere));
        items.push((Item::new("Properties").icon(Icon::Info), Do::Properties));
        let (items, does) = items.into_iter().unzip();
        self.menu = Some((Menu { x, y, items }, does));
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        for (key, _) in ui.keys() {
            let last = self.entries.len().saturating_sub(1);
            let to = match key {
                Key::Up => Some(self.selected.map_or(last, |i| i.saturating_sub(1))),
                Key::Down => Some(self.selected.map_or(0, |i| (i + 1).min(last))),
                Key::Home => Some(0),
                Key::End => Some(last),
                Key::PageUp => Some(self.selected.unwrap_or(0).saturating_sub(10)),
                Key::PageDown => Some((self.selected.unwrap_or(0) + 10).min(last)),
                // A letter goes to the next name starting with it.
                Key::Char(c) => {
                    let after = self.selected.map_or(0, |i| i + 1);
                    let c = c.to_lowercase().next();
                    (0..self.entries.len())
                        .map(|i| (after + i) % self.entries.len())
                        .find(|&i| self.entries[i].name.chars().next().and_then(|f| f.to_lowercase().next()) == c)
                }
                _ => None,
            };
            if let Some(i) = to.filter(|&i| i < self.entries.len()) {
                self.selected = Some(i);
                self.scroll.reveal = Some(i);
                continue;
            }
            match key {
                Key::Enter => self.run(Do::Open),
                Key::Backspace => self.up(),
                Key::Left => self.step(true),
                Key::Right => self.step(false),
                Key::Delete => self.run(Do::Delete),
                Key::Ctrl('x') => self.run(Do::Cut),
                Key::Ctrl('c') => self.run(Do::Copy),
                Key::Ctrl('v') => self.run(Do::Paste),
                Key::Ctrl('r') => self.run(Do::Rename),
                Key::Ctrl('n') => self.run(Do::NewFolder),
                Key::Ctrl('h') => self.run(Do::Hidden),
                Key::Escape => self.selected = None,
                _ => {}
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, width: i32) {
        ui.canvas.fill(Rect::new(0, 0, width, TOOLBAR), theme::SIDEBAR);
        ui.canvas.fill(Rect::new(0, TOOLBAR - 1, width, 1), theme::BORDER);
        let tool = |i: i32| Rect::new(8 + i * 34, 6, 32, 32);
        if ui.tool_at(tool(0), Icon::Back, !self.back.is_empty()) {
            self.step(true);
        }
        if ui.tool_at(tool(1), Icon::Forward, !self.forward.is_empty()) {
            self.step(false);
        }
        if ui.tool_at(tool(2), Icon::Up, self.dir.parent().is_some()) {
            self.up();
        }
        if ui.tool_at(tool(3), Icon::Refresh, true) {
            self.places = places();
            self.reload();
        }
        let right = width - 8 - 3 * 34;
        if ui.field_at(Rect::new(150, 7, (right - 156).max(60), 30), &mut self.path, "Folder", false) {
            let typed = PathBuf::from(self.path.trim());
            let typed = if typed.is_absolute() { typed } else { self.dir.join(typed) };
            if typed.is_dir() {
                ui.release_keyboard();
                self.go(typed);
            } else {
                self.dialog = Dialog::Error(format!("{}: there is no such folder", typed.display()));
            }
        }
        if ui.tool_at(Rect::new(right, 6, 32, 32), Icon::Plus, true) {
            self.run(Do::NewFolder);
        }
        if ui.button_at(Rect::new(right + 34, 6, 32, 32), Some(Icon::Eye), "", if self.hidden { Look::Chosen } else { Look::Flat }) {
            self.run(Do::Hidden);
        }
        if ui.tool_at(Rect::new(right + 68, 6, 32, 32), Icon::Terminal, true) {
            self.launch("gterm", &[], Some(&self.dir.clone()));
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, height: i32) {
        ui.canvas.fill(Rect::new(0, TOOLBAR, SIDEBAR, height - TOOLBAR), theme::SIDEBAR);
        ui.canvas.fill(Rect::new(SIDEBAR - 1, TOOLBAR, 1, height - TOOLBAR), theme::BORDER);
        let mut go = None;
        for (i, (icon, name, path)) in self.places.iter().enumerate() {
            let r = Rect::new(8, TOOLBAR + 8 + i as i32 * 32, SIDEBAR - 17, 30);
            let look = if *path == self.dir { Look::Chosen } else { Look::Flat };
            if ui.button_at(r, None, "", look) {
                go = Some(path.clone());
            }
            icons::draw(&mut ui.canvas, *icon, Rect::new(r.x + 8, r.y + 6, 18, 18), theme::TEXT);
            ui.text_at(Rect::new(r.x + 34, r.y, r.w - 36, r.h), name, Face::Regular, theme::FONT, theme::TEXT);
        }
        if let Some(dir) = go {
            // The pictures folder is made when it is first wanted.
            if dir == home().join("Pictures") {
                let _ = std::fs::create_dir_all(&dir);
            }
            self.go(dir);
        }
    }

    /// The column titles; a click sorts by one.
    fn header(&mut self, ui: &mut Ui, r: Rect, columns: &[(Order, &str, Rect)]) {
        ui.canvas.fill(r, theme::WINDOW);
        ui.canvas.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), theme::BORDER);
        for &(order, name, column) in columns {
            let id = ui.widget_id();
            let (hovered, _, clicked) = ui.interact_at(id, column);
            let mark = match (self.order == order, self.reverse) {
                (false, _) => "",
                (true, false) => "  ▲",
                (true, true) => "  ▼",
            };
            let ink = if hovered || self.order == order { theme::TEXT } else { theme::DIM };
            ui.text_at(column, &format!("{name}{mark}"), Face::Bold, theme::FONT_SMALL, ink);
            if clicked {
                self.reverse = self.order == order && !self.reverse;
                self.order = order;
                self.reload();
            }
        }
    }

    fn listing(&mut self, ui: &mut Ui, area: Rect) {
        // Names get what the other columns leave; a narrow window drops the dates.
        let dated = area.w > 420;
        let size_w = 90;
        let date_w = if dated { 150 } else { 0 };
        let name_w = area.w - size_w - date_w - 12;
        let columns = [
            (Order::Name, "Name", Rect::new(area.x + 36, area.y, name_w - 36, HEADER)),
            (Order::Size, "Size", Rect::new(area.x + name_w, area.y, size_w, HEADER)),
            (Order::Modified, "Modified", Rect::new(area.x + name_w + size_w, area.y, date_w, HEADER)),
        ];
        self.header(ui, Rect::new(area.x, area.y, area.w, HEADER), &columns[..if dated { 3 } else { 2 }]);
        let list = Rect::new(area.x, area.y + HEADER, area.w, (area.h - HEADER).max(ROW));
        let p = prefs::current();
        let (entries, selected, held) = (&self.entries, self.selected, &self.held);
        let dir = &self.dir;
        let event = ui.list_at(list, &mut self.scroll, entries.len(), ROW, &|i| selected == Some(i), |ui, row| {
            let e = &entries[row.index];
            let (r, fonts) = (row.rect, ui.fonts);
            let cut = held.as_ref().is_some_and(|(path, moving)| *moving && *path == dir.join(&e.name));
            let ink = if cut || e.name.starts_with('.') { theme::DIM } else { theme::TEXT };
            let icon = icons::for_file(&e.name, e.is_dir, e.executable);
            let tint = if e.is_dir { theme::accent() } else { ink };
            icons::draw(&mut ui.canvas, icon, Rect::new(r.x + 10, r.y + 4, 20, 20), tint);
            let name = if e.is_link { format!("{} →", e.name) } else { e.name.clone() };
            let name = fonts.fit(&name, Face::Regular, theme::FONT, name_w - 44);
            ui.text_at(Rect::new(r.x + 36, r.y, name_w - 36, r.h), &name, Face::Regular, theme::FONT, ink);
            if !e.is_dir {
                ui.text_at(Rect::new(r.x + name_w, r.y, size_w, r.h), &p.bytes(e.size), Face::Regular, theme::FONT_SMALL, theme::DIM);
            }
            if dated {
                ui.text_at(Rect::new(r.x + name_w + size_w, r.y, date_w, r.h), &date(e.modified), Face::Regular, theme::FONT_SMALL, theme::DIM);
            }
        });
        if let Some(why) = &self.unreadable {
            ui.text_at(Rect::new(list.x + 16, list.y + 8, list.w - 32, 24), why, Face::Regular, theme::FONT, theme::BAD);
        } else if self.entries.is_empty() {
            ui.text_at(Rect::new(list.x + 16, list.y + 8, list.w - 32, 24), "This folder is empty", Face::Regular, theme::FONT, theme::DIM);
        }
        if let Some(i) = event.clicked {
            self.selected = Some(i);
            ui.release_keyboard();
            ui.repaint();
        }
        if let Some(i) = event.activated {
            self.selected = Some(i);
            self.open();
        }
        if let Some(row) = event.context {
            self.selected = row;
            self.context_menu(ui.input.x, ui.input.y);
        }
    }

    /// The box that is open, if one is. False closes it.
    fn dialog(&mut self, ui: &mut Ui) {
        // Not `ui.keys()`: everything behind the box is shielded from them.
        let keys = gui::keys::parse(&ui.input.keys);
        let (escape, enter) = (keys.contains(&Key::Escape), keys.contains(&Key::Enter));
        let mut close = escape;
        let buttons = |body: Rect, ui: &mut Ui, verb: &str, look: Look| {
            let y = body.bottom() - 30;
            let done = ui.button_at(Rect::new(body.right() - 100, y, 100, 30), None, verb, look);
            let cancel = ui.button_at(Rect::new(body.right() - 208, y, 100, 30), None, "Cancel", Look::Normal);
            (done, cancel)
        };
        let mut next = None;
        let mut job: Option<Box<dyn FnOnce(&mut Files)>> = None;
        match &mut self.dialog {
            Dialog::None => return,
            Dialog::Rename { from, name } => {
                let body = ui.dialog("Rename", 360, 90);
                let entered = ui.field_at(Rect::new(body.x, body.y, body.w, 32), name, "New name", false);
                let (done, cancel) = buttons(body, ui, "Rename", Look::Primary);
                close |= cancel;
                if done || entered {
                    let to = from.with_file_name(name.trim());
                    close = true;
                    if name.trim().is_empty() || name.contains('/') {
                        next = Some("That is not a file name".to_string());
                    } else if to != *from && std::fs::symlink_metadata(&to).is_ok() {
                        next = Some(format!("{} already exists", name.trim()));
                    } else if let Err(e) = std::fs::rename(&from, &to) {
                        next = Some(format!("Cannot rename: {e}"));
                    }
                }
            }
            Dialog::New { folder, name } => {
                let title = if *folder { "New folder" } else { "New file" };
                let body = ui.dialog(title, 360, 90);
                let entered = ui.field_at(Rect::new(body.x, body.y, body.w, 32), name, "Name", false);
                let (done, cancel) = buttons(body, ui, "Create", Look::Primary);
                close |= cancel;
                if done || entered {
                    let at = self.dir.join(name.trim());
                    close = true;
                    let made = if name.trim().is_empty() || name.contains('/') {
                        Err(std::io::Error::other("that is not a file name"))
                    } else if *folder {
                        std::fs::create_dir(&at)
                    } else {
                        std::fs::File::create_new(&at).map(|_| ())
                    };
                    if let Err(e) = made {
                        next = Some(format!("Cannot create: {e}"));
                    }
                }
            }
            Dialog::Delete { path } => {
                let body = ui.dialog("Delete", 380, 96);
                let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let what = if path.is_dir() { "Delete this folder and all it holds?" } else { "Delete this file?" };
                ui.text_at(Rect::new(body.x, body.y, body.w, 22), what, Face::Regular, theme::FONT, theme::TEXT);
                let name_fit = ui.fonts.fit(&name, Face::Bold, theme::FONT, body.w);
                ui.text_at(Rect::new(body.x, body.y + 24, body.w, 22), &name_fit, Face::Bold, theme::FONT, theme::TEXT);
                let (done, cancel) = buttons(body, ui, "Delete", Look::Danger);
                close |= cancel;
                if done || enter {
                    close = true;
                    let path = path.clone();
                    job = Some(Box::new(move |f: &mut Files| f.start(format!("Deleting {name}"), move || ops::remove(&path).map(|()| None))));
                }
            }
            Dialog::Properties { path, lines } => {
                let name = path.file_name().map_or_else(|| "/".to_string(), |n| n.to_string_lossy().into_owned());
                let body = ui.dialog(&ui.fonts.fit(&name, Face::Bold, theme::FONT + 2, 380), 420, lines.len() as i32 * 24 + 44);
                for (i, (key, value)) in lines.iter().enumerate() {
                    let y = body.y + i as i32 * 24;
                    ui.text_at(Rect::new(body.x, y, 100, 24), key, Face::Regular, theme::FONT_SMALL, theme::DIM);
                    let value = ui.fonts.fit(value, Face::Regular, theme::FONT, body.w - 104);
                    ui.text_at(Rect::new(body.x + 104, y, body.w - 104, 24), &value, Face::Regular, theme::FONT, theme::TEXT);
                }
                close |= enter || ui.button_at(Rect::new(body.right() - 100, body.bottom() - 30, 100, 30), None, "Close", Look::Primary);
            }
            Dialog::Error(text) => {
                let body = ui.dialog("Something went wrong", 420, 100);
                for (i, line) in wrap(ui, text, body.w).iter().take(2).enumerate() {
                    ui.text_at(Rect::new(body.x, body.y + i as i32 * 22, body.w, 22), line, Face::Regular, theme::FONT, theme::TEXT);
                }
                close |= enter || ui.button_at(Rect::new(body.right() - 100, body.bottom() - 30, 100, 30), None, "OK", Look::Primary);
            }
        }
        if close {
            self.dialog = Dialog::None;
            ui.release_keyboard();
            ui.repaint();
            self.reload();
        }
        if let Some(text) = next {
            self.dialog = Dialog::Error(text);
        }
        if let Some(job) = job {
            job(self);
        }
    }
}

/// `text` broken at spaces into lines no wider than `width`.
fn wrap(ui: &Ui, text: &str, width: i32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(last) if ui.fonts.width(&format!("{last} {word}"), Face::Regular, theme::FONT) <= width => {
                last.push(' ');
                last.push_str(word);
            }
            _ => lines.push(ui.fonts.fit(word, Face::Regular, theme::FONT, width)),
        }
    }
    lines
}

impl App for Files {
    fn started(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    fn title(&mut self) -> Option<String> {
        std::mem::take(&mut self.title_changed).then(|| {
            let name = self.dir.file_name().map_or_else(|| "/".to_string(), |n| n.to_string_lossy().into_owned());
            format!("{name} - Files")
        })
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.finish_job();
        let bounds = ui.canvas.bounds();
        let modal = !matches!(self.dialog, Dialog::None);
        if modal || self.menu.is_some() {
            ui.shield_all();
        } else if !ui.typing() {
            self.keyboard(ui);
        }
        self.toolbar(ui, bounds.w);
        self.sidebar(ui, bounds.h);
        let area = Rect::new(SIDEBAR, TOOLBAR, bounds.w - SIDEBAR, bounds.h - TOOLBAR - STATUS);
        self.listing(ui, area);

        let status = Rect::new(SIDEBAR, bounds.h - STATUS, bounds.w - SIDEBAR, STATUS);
        ui.canvas.fill(status, theme::SIDEBAR);
        let mut left = match &self.job {
            Some(j) => format!("{}…", j.label),
            None => format!("{} item{}", self.entries.len(), if self.entries.len() == 1 { "" } else { "s" }),
        };
        if let Some(e) = self.chosen().filter(|_| self.job.is_none()) {
            let size = if e.is_dir { String::new() } else { format!(", {}", prefs::current().bytes(e.size)) };
            left = format!("{left} — {} selected{size}", e.name);
        }
        let room = status.w - 150;
        let left = ui.fonts.fit(&left, Face::Regular, theme::FONT_SMALL, room);
        ui.text_at(Rect::new(status.x + 10, status.y, room, status.h), &left, Face::Regular, theme::FONT_SMALL, theme::DIM);
        ui.text_right(Rect::new(status.x, status.y, status.w - 10, status.h), &self.free, Face::Regular, theme::FONT_SMALL, theme::DIM);

        if let Some((menu, does)) = self.menu.take() {
            match ui.menu(&menu) {
                MenuEvent::Open => self.menu = Some((menu, does)),
                MenuEvent::Closed => {}
                MenuEvent::Picked(i) => self.run(does[i]),
            }
        }
        // A box opened by a key or the menu just now is drawn from the next frame.
        if modal {
            self.dialog(ui);
        } else if !matches!(self.dialog, Dialog::None) {
            if matches!(self.dialog, Dialog::Rename { .. } | Dialog::New { .. }) {
                ui.grab_keyboard();
            }
            ui.repaint();
        }
    }
}

fn main() {
    let start = std::env::args().nth(1).map_or_else(home, PathBuf::from);
    let start = std::fs::canonicalize(&start).unwrap_or(start);
    let window = Window::new("Files", 760, 500).icon(Icon::Folder);
    if let Err(e) = gui::run(window, Files::new(start)) {
        eprintln!("gfiles: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn modes_read_like_ls() {
        assert_eq!(super::permissions(0o755), "rwxr-xr-x (755)");
        assert_eq!(super::permissions(0o600), "rw------- (600)");
    }
}
