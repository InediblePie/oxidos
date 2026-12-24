//! The desktop's own furniture: icons on the wallpaper, the panel with its tray, the Start menu,
//! the calendar, the desktop's right-click menu and notifications.

use gui::prefs::{DateTime, MONTHS, Prefs, days_from_date};
use gui::theme;
use gui::{Canvas, Face, Fonts, Icon, Rect, icons, rgb, rgba};
use std::collections::VecDeque;
use std::sync::LazyLock;

pub const PANEL: i32 = 46;
const ITEM: i32 = 34;
const MENU_W: i32 = 270;
const START_W: i32 = 112;
const PIN_W: i32 = 36;
const ICON_W: i32 = 96;
const ICON_H: i32 = 88;
const DAY: i32 = 34;
/// Readings of the processors' load the panel keeps.
pub const HISTORY: usize = 24;

/// What the panel, the menus and the desktop can start or do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Run(&'static str),
    Screenshot,
    LogOut,
    Restart,
    ShutDown,
}

/// (name, command, picture)
pub type Entry = (&'static str, Command, Icon);

/// The web browser, which not every system has (docs/BROWSER.md).
const BROWSER: Entry = ("Web Browser", Command::Run("browser"), Icon::Web);

fn has_browser() -> bool {
    static HAS: LazyLock<bool> = LazyLock::new(|| std::path::Path::new("/bin/browser").exists());
    *HAS
}

/// `list`, with the browser before it if there is one.
fn with_browser(list: &[Entry]) -> Vec<Entry> {
    has_browser().then_some(BROWSER).into_iter().chain(list.iter().copied()).collect()
}

/// The programs, as the Start menu lists them.
pub static APPS: LazyLock<Vec<Entry>> = LazyLock::new(|| with_browser(INSTALLED));

const INSTALLED: &[Entry] = &[
    ("Files", Command::Run("gfiles"), Icon::Folder),
    ("Text Editor", Command::Run("gtext"), Icon::TextFile),
    ("Terminal", Command::Run("gterm"), Icon::Terminal),
    ("Image Viewer", Command::Run("gview"), Icon::ImageFile),
    ("Calculator", Command::Run("gcalc"), Icon::Calculator),
    ("Task Manager", Command::Run("gmon"), Icon::Monitor),
    ("Settings", Command::Run("gsettings"), Icon::Gear),
];

const SESSION: &[Entry] = &[
    ("Take screenshot", Command::Screenshot, Icon::Camera),
    ("Log out to console", Command::LogOut, Icon::Logout),
    ("Restart", Command::Restart, Icon::Restart),
    ("Shut down", Command::ShutDown, Icon::Power),
];

/// Beside the Start button.
static PINNED: LazyLock<Vec<Entry>> = LazyLock::new(|| with_browser(&INSTALLED[..3]));

/// On the wallpaper.
static DESKTOP: LazyLock<Vec<Entry>> = LazyLock::new(|| with_browser(&[INSTALLED[0], INSTALLED[2], INSTALLED[1], INSTALLED[6], INSTALLED[5]]));

/// The menu of the right button on the wallpaper.
pub const CONTEXT: &[Entry] = &[
    ("Open terminal", Command::Run("gterm"), Icon::Terminal),
    ("Open files", Command::Run("gfiles"), Icon::Folder),
    ("New text file", Command::Run("gtext"), Icon::TextFile),
    ("Take screenshot", Command::Screenshot, Icon::Camera),
    ("Change wallpaper", Command::Run("gsettings appearance"), Icon::ImageFile),
    ("Settings", Command::Run("gsettings"), Icon::Gear),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    None,
    /// The Start menu; the entry of [`SESSION`] that is waiting for a second click.
    Start(Option<usize>),
    /// The calendar, this many months from now.
    Calendar(i32),
    Context(i32, i32),
    /// The volume slider above the tray.
    Volume,
}

/// What can be pointed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Launcher,
    Pinned(usize),
    Window(u32),
    Cpu,
    Network,
    /// The speaker in the tray.
    Volume,
    /// In the volume popup: the speaker (mutes) and the slider.
    VolumeMute,
    VolumeSlider,
    Clock,
    /// In the Start menu: a program, or a session action.
    App(usize),
    Session(usize),
    Context(usize),
    CalendarTurn(i32),
    /// The panel or a popup itself.
    Background,
}

pub struct Task {
    pub id: u32,
    pub title: String,
    pub icon: Icon,
    pub focused: bool,
    pub minimized: bool,
}

/// How the machine is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Network {
    #[default]
    Down,
    Wired,
    Wifi,
}

/// What `/sys/net` says.
pub fn network(report: &str) -> Network {
    let connected = report.lines().any(|l| l.starts_with("ipv4 ") && l != "ipv4 none");
    match () {
        () if !connected => Network::Down,
        () if report.lines().any(|l| l.starts_with("using wifi")) => Network::Wifi,
        () => Network::Wired,
    }
}

/// What `/dev/audioctl` says: the volume and whether it is muted.
pub fn audio_settings(report: &str) -> (u32, bool) {
    let mut volume = 70;
    let mut muted = false;
    for line in report.lines() {
        let mut words = line.split_whitespace();
        match (words.next(), words.next()) {
            (Some("volume"), Some(n)) => volume = n.parse().unwrap_or(volume).min(100),
            (Some("mute"), Some(m)) => muted = m == "on",
            _ => {}
        }
    }
    (volume, muted)
}

pub struct Shell {
    pub screen: Rect,
    pub popup: Popup,
    pub selected_icon: Option<usize>,
    /// The processors' load, 0 to 1, oldest first.
    pub load: VecDeque<f32>,
    pub network: Network,
    /// The master volume, 0 to 100, and whether it is muted.
    pub volume: u32,
    pub muted: bool,
    /// A notification and nothing else: its text.
    pub toast: Option<String>,
    pub now: i64,
    pub prefs: Prefs,
    pub info: String,
}

impl Shell {
    pub fn new(screen: Rect, prefs: Prefs, info: String) -> Shell {
        Shell { screen, popup: Popup::None, selected_icon: None, load: VecDeque::new(), network: Network::Down, volume: 70, muted: false, toast: None, now: 0, prefs, info }
    }

    // ---- Where things are -----------------------------------------------------------------

    pub fn panel(&self) -> Rect {
        Rect::new(0, self.screen.h - PANEL, self.screen.w, PANEL)
    }

    fn button(&self, x: i32, w: i32) -> Rect {
        Rect::new(x, self.screen.h - PANEL + 7, w, PANEL - 14)
    }

    fn launcher(&self) -> Rect {
        self.button(8, START_W)
    }

    fn pin(&self, i: usize) -> Rect {
        self.button(START_W + 16 + i as i32 * PIN_W, PIN_W - 4)
    }

    fn clock(&self) -> Rect {
        Rect::new(self.screen.w - 124, self.screen.h - PANEL + 4, 118, PANEL - 8)
    }

    fn net_button(&self) -> Rect {
        self.button(self.clock().x - 40, 34)
    }

    fn volume_button(&self) -> Rect {
        self.button(self.net_button().x - 40, 34)
    }

    fn cpu(&self) -> Rect {
        self.button(self.volume_button().x - 66, 60)
    }

    pub fn volume_area(&self) -> Rect {
        let (w, h) = (280, 64);
        let b = self.volume_button();
        Rect::new((b.x + b.w / 2 - w / 2).min(self.screen.w - w - 8), self.screen.h - PANEL - h - 8, w, h)
    }

    fn volume_mute(&self) -> Rect {
        let a = self.volume_area();
        Rect::new(a.x + 10, a.y + (a.h - 40) / 2, 40, 40)
    }

    /// The groove the slider's knob runs in.
    fn volume_track(&self) -> Rect {
        let a = self.volume_area();
        Rect::new(a.x + 62, a.y + a.h / 2 - 3, a.w - 62 - 56, 6)
    }

    /// Where the slider can be grabbed: the groove and room around it.
    fn volume_grip(&self) -> Rect {
        let t = self.volume_track();
        Rect::new(t.x - 10, self.volume_area().y + 8, t.w + 20, self.volume_area().h - 16)
    }

    /// The volume that the slider shows with the pointer at `x`.
    pub fn volume_at(&self, x: i32) -> u32 {
        let t = self.volume_track();
        ((i64::from(x - t.x) * 100 + i64::from(t.w) / 2) / i64::from(t.w)).clamp(0, 100) as u32
    }

    fn task(&self, i: usize, count: usize) -> Rect {
        let left = self.pin(PINNED.len()).x + 8;
        let room = self.cpu().x - left - 8;
        let w = (room / count.max(1) as i32).min(200);
        self.button(left + i as i32 * w, w - 6)
    }

    pub fn menu_area(&self) -> Rect {
        let h = (APPS.len() + SESSION.len()) as i32 * ITEM + 16 + 11;
        Rect::new(8, self.screen.h - PANEL - h - 8, MENU_W, h)
    }

    fn app_row(&self, i: usize) -> Rect {
        let m = self.menu_area();
        Rect::new(m.x + 8, m.y + 8 + i as i32 * ITEM, m.w - 16, ITEM)
    }

    fn session_row(&self, i: usize) -> Rect {
        self.app_row(APPS.len() + i).translate(0, 11)
    }

    fn calendar_area(&self) -> Rect {
        let (w, h) = (7 * DAY + 24, 8 * DAY + 28);
        Rect::new(self.screen.w - w - 8, self.screen.h - PANEL - h - 8, w, h)
    }

    fn turn(&self, forward: bool) -> Rect {
        let c = self.calendar_area();
        Rect::new(if forward { c.right() - 40 } else { c.x + 10 }, c.y + 10, 30, 28)
    }

    fn context_area(&self, x: i32, y: i32) -> Rect {
        let (w, h) = (210, CONTEXT.len() as i32 * ITEM + 12);
        Rect::new(x.min(self.screen.w - w - 4), y.min(self.screen.h - PANEL - h - 4), w, h)
    }

    fn context_row(&self, x: i32, y: i32, i: usize) -> Rect {
        let a = self.context_area(x, y);
        Rect::new(a.x + 6, a.y + 6 + i as i32 * ITEM, a.w - 12, ITEM)
    }

    /// Everything the open popup covers, shadow included.
    pub fn popup_area(&self) -> Rect {
        match self.popup {
            Popup::None => Rect::default(),
            Popup::Start(_) => self.menu_area().inflate(24),
            Popup::Calendar(_) => self.calendar_area().inflate(24),
            Popup::Context(x, y) => self.context_area(x, y).inflate(24),
            Popup::Volume => self.volume_area().inflate(24),
        }
    }

    pub fn toast_area(&self) -> Rect {
        Rect::new(self.screen.w - 380, self.screen.h - PANEL - 76, 368, 60)
    }

    fn icon_cell(&self, i: usize) -> Rect {
        let per_column = ((self.screen.h - PANEL - 24) / ICON_H).max(1) as usize;
        Rect::new(16 + (i / per_column) as i32 * ICON_W, 16 + (i % per_column) as i32 * ICON_H, ICON_W - 8, ICON_H - 6)
    }

    /// What is at a point of the panel or a popup; `None` elsewhere.
    pub fn at(&self, x: i32, y: i32, tasks: &[Task]) -> Option<Spot> {
        match self.popup {
            Popup::Start(_) if self.menu_area().contains(x, y) => {
                let app = (0..APPS.len()).find(|&i| self.app_row(i).contains(x, y)).map(Spot::App);
                let session = (0..SESSION.len()).find(|&i| self.session_row(i).contains(x, y)).map(Spot::Session);
                return Some(app.or(session).unwrap_or(Spot::Background));
            }
            Popup::Calendar(_) if self.calendar_area().contains(x, y) => {
                let turn = [(-1, false), (1, true)].into_iter().find(|t| self.turn(t.1).contains(x, y));
                return Some(turn.map_or(Spot::Background, |t| Spot::CalendarTurn(t.0)));
            }
            Popup::Volume if self.volume_area().contains(x, y) => {
                return Some(if self.volume_mute().contains(x, y) {
                    Spot::VolumeMute
                } else if self.volume_grip().contains(x, y) {
                    Spot::VolumeSlider
                } else {
                    Spot::Background
                });
            }
            Popup::Context(cx, cy) if self.context_area(cx, cy).contains(x, y) => {
                let row = (0..CONTEXT.len()).find(|&i| self.context_row(cx, cy, i).contains(x, y));
                return Some(row.map_or(Spot::Background, Spot::Context));
            }
            _ => {}
        }
        if !self.panel().contains(x, y) {
            return None;
        }
        let spot = if self.launcher().contains(x, y) {
            Spot::Launcher
        } else if let Some(i) = (0..PINNED.len()).find(|&i| self.pin(i).contains(x, y)) {
            Spot::Pinned(i)
        } else if self.clock().contains(x, y) {
            Spot::Clock
        } else if self.net_button().contains(x, y) {
            Spot::Network
        } else if self.volume_button().contains(x, y) {
            Spot::Volume
        } else if self.cpu().contains(x, y) {
            Spot::Cpu
        } else {
            (0..tasks.len()).find(|&i| self.task(i, tasks.len()).contains(x, y)).map_or(Spot::Background, |i| Spot::Window(tasks[i].id))
        };
        Some(spot)
    }

    /// The desktop icon at a point.
    pub fn icon_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..DESKTOP.len()).find(|&i| self.icon_cell(i).contains(x, y))
    }

    /// What clicking `spot` asks for. A session action that ends things asks twice.
    pub fn choose(&mut self, spot: Spot) -> Option<Command> {
        match spot {
            Spot::Pinned(i) => Some(PINNED[i].1),
            Spot::App(i) => Some(APPS[i].1),
            Spot::Context(i) => Some(CONTEXT[i].1),
            Spot::Session(i) => {
                let command = SESSION[i].1;
                let final_act = matches!(command, Command::Restart | Command::ShutDown);
                if final_act && self.popup != Popup::Start(Some(i)) {
                    self.popup = Popup::Start(Some(i));
                    None
                } else {
                    Some(command)
                }
            }
            _ => None,
        }
    }

    pub fn icon_command(&self, i: usize) -> Command {
        DESKTOP[i].1
    }

    /// The parts of the panel that change by themselves.
    pub fn tray_area(&self) -> Rect {
        let cpu = self.cpu();
        Rect::new(cpu.x, self.screen.h - PANEL, self.screen.w - cpu.x, PANEL)
    }

    // ---- Drawing --------------------------------------------------------------------------

    /// The icons, on a canvas of the whole screen with the wallpaper on it.
    pub fn draw_icons(&self, c: &mut Canvas, fonts: &Fonts) {
        for (i, &(name, _, icon)) in DESKTOP.iter().enumerate() {
            let cell = self.icon_cell(i);
            if self.selected_icon == Some(i) {
                c.rounded(cell, theme::RADIUS, rgba(255, 255, 255, 30));
                c.outline(cell, theme::RADIUS, rgba(255, 255, 255, 70));
            }
            icons::draw(c, icon, Rect::new(cell.x + (cell.w - 46) / 2, cell.y + 8, 46, 46), rgb(255, 255, 255));
            let w = fonts.width(name, Face::Regular, theme::FONT_SMALL);
            let (x, y) = (cell.x + (cell.w - w) / 2, cell.y + 58);
            // A shadow under the name keeps it readable on any picture.
            fonts.draw(c, x + 1, y + 1, name, Face::Regular, theme::FONT_SMALL, rgba(0, 0, 0, 180));
            fonts.draw(c, x, y, name, Face::Regular, theme::FONT_SMALL, theme::TEXT);
        }
    }

    pub fn draw_panel(&self, c: &mut Canvas, fonts: &Fonts, tasks: &[Task], hover: Option<Spot>) {
        let area = self.panel();
        c.fill(area, theme::PANEL);
        c.fill(Rect::new(0, area.y, area.w, 1), rgba(255, 255, 255, 28));
        let text_y = |r: Rect, face, size| r.y + (r.h - fonts.line_height(face, size)) / 2;
        let white = rgb(255, 255, 255);
        let glow = |c: &mut Canvas, r: Rect, lit: bool| {
            if lit {
                c.rounded(r, theme::RADIUS, rgba(255, 255, 255, 28));
            }
        };

        let b = self.launcher();
        let lit = matches!(self.popup, Popup::Start(_)) || hover == Some(Spot::Launcher);
        c.rounded(b, theme::RADIUS, if lit { theme::accent() } else { theme::accent_dark() });
        // Four squares, then the word.
        for (dx, dy) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
            c.rounded(Rect::new(b.x + 14 + dx, b.y + b.h / 2 - 7 + dy, 6, 6), 2, white);
        }
        fonts.draw(c, b.x + 40, text_y(b, Face::Bold, theme::FONT), "Start", Face::Bold, theme::FONT, white);

        for (i, &(_, _, icon)) in PINNED.iter().enumerate() {
            let r = self.pin(i);
            glow(c, r, hover == Some(Spot::Pinned(i)));
            icons::draw(c, icon, Rect::new(r.x + (r.w - 24) / 2, r.y + (r.h - 24) / 2, 24, 24), theme::TEXT);
        }

        for (i, t) in tasks.iter().enumerate() {
            let r = self.task(i, tasks.len());
            let lit = hover == Some(Spot::Window(t.id));
            let fill = match (t.focused, lit) {
                (true, _) => rgba(255, 255, 255, 38),
                (false, true) => rgba(255, 255, 255, 24),
                _ => rgba(255, 255, 255, 12),
            };
            c.rounded(r, theme::RADIUS, fill);
            if t.focused {
                c.rounded(Rect::new(r.x + r.w / 2 - 12, r.bottom() - 3, 24, 3), 1, theme::accent());
            }
            let ink = if t.minimized { theme::DIM } else { theme::TEXT };
            if r.w > 34 {
                icons::draw(c, t.icon, Rect::new(r.x + 8, r.y + (r.h - 18) / 2, 18, 18), ink);
            }
            let text = fonts.fit(&t.title, Face::Regular, theme::FONT_SMALL, (r.w - 38).max(0));
            if r.w > 60 {
                fonts.draw(c, r.x + 32, text_y(r, Face::Regular, theme::FONT_SMALL), &text, Face::Regular, theme::FONT_SMALL, ink);
            }
        }

        // The processors' load as bars.
        let r = self.cpu();
        glow(c, r, hover == Some(Spot::Cpu));
        let inner = Rect::new(r.x + 6, r.y + 5, HISTORY as i32 * 2, r.h - 10);
        c.fill(Rect::new(inner.x, inner.bottom(), inner.w, 1), rgba(255, 255, 255, 40));
        for (i, &v) in self.load.iter().enumerate() {
            let x = inner.x + (HISTORY - self.load.len() + i) as i32 * 2;
            let h = ((v.clamp(0.0, 1.0) * inner.h as f32) as i32).max(1);
            let color = if v > 0.85 { theme::BAD } else if v > 0.6 { theme::WARN } else { theme::accent() };
            c.fill(Rect::new(x, inner.bottom() - h, 2, h), color);
        }

        let r = self.net_button();
        glow(c, r, hover == Some(Spot::Network));
        let at = Rect::new(r.x + (r.w - 20) / 2, r.y + (r.h - 20) / 2, 20, 20);
        match self.network {
            Network::Wifi => icons::draw(c, Icon::Wifi, at, theme::TEXT),
            Network::Wired => icons::draw(c, Icon::Wired, at, theme::TEXT),
            Network::Down => {
                icons::draw(c, Icon::Wired, at, theme::DIM);
                c.line((at.x as f32, at.bottom() as f32), (at.right() as f32, at.y as f32), 2.0, theme::BAD);
            }
        }

        let r = self.volume_button();
        glow(c, r, self.popup == Popup::Volume || hover == Some(Spot::Volume));
        let at = Rect::new(r.x + (r.w - 20) / 2, r.y + (r.h - 20) / 2, 20, 20);
        icons::draw(c, self.speaker(), at, theme::TEXT);

        let r = self.clock();
        glow(c, r, matches!(self.popup, Popup::Calendar(_)) || hover == Some(Spot::Clock));
        let t = self.prefs.local(self.now);
        let time = self.prefs.time_of_day(&t);
        let date = format!("{} {} {}", &gui::prefs::WEEKDAYS[t.weekday as usize][..3], t.day, &MONTHS[t.month as usize - 1][..3]);
        let w = fonts.width(&time, Face::Bold, theme::FONT);
        fonts.draw(c, r.right() - w - 8, r.y + 2, &time, Face::Bold, theme::FONT, theme::TEXT);
        let w = fonts.width(&date, Face::Regular, 11);
        fonts.draw(c, r.right() - w - 8, r.y + 22, &date, Face::Regular, 11, theme::DIM);
    }

    /// The speaker as it looks now: crossed out when nothing can be heard.
    fn speaker(&self) -> Icon {
        if self.muted || self.volume == 0 { Icon::SpeakerMuted } else { Icon::Speaker }
    }

    pub fn draw_popup(&self, c: &mut Canvas, fonts: &Fonts, hover: Option<Spot>) {
        let card = |c: &mut Canvas, m: Rect| {
            c.shadow(m, 10, 18, 4, 120);
            c.rounded(m, 10, rgb(0x22, 0x27, 0x36));
            c.outline(m, 10, theme::BORDER);
        };
        let row = |c: &mut Canvas, r: Rect, icon: Icon, text: &str, lit: bool, fill: u32| {
            if lit {
                c.rounded(r, 6, fill);
            }
            icons::draw(c, icon, Rect::new(r.x + 8, r.y + (r.h - 22) / 2, 22, 22), theme::TEXT);
            let y = r.y + (r.h - fonts.line_height(Face::Regular, theme::FONT)) / 2;
            fonts.draw(c, r.x + 40, y, text, Face::Regular, theme::FONT, theme::TEXT);
        };
        match self.popup {
            Popup::None => {}
            Popup::Start(armed) => {
                let m = self.menu_area();
                card(c, m);
                for (i, &(name, _, icon)) in APPS.iter().enumerate() {
                    row(c, self.app_row(i), icon, name, hover == Some(Spot::App(i)), theme::accent_dark());
                }
                c.fill(Rect::new(m.x + 14, self.app_row(APPS.len()).y + 5, m.w - 28, 1), theme::BORDER);
                for (i, &(name, _, icon)) in SESSION.iter().enumerate() {
                    let waiting = armed == Some(i);
                    let text = if waiting { format!("Click again: {}", name.to_lowercase()) } else { name.to_string() };
                    let fill = if waiting { rgb(0x9A, 0x3A, 0x42) } else { theme::accent_dark() };
                    row(c, self.session_row(i), icon, &text, waiting || hover == Some(Spot::Session(i)), fill);
                }
            }
            Popup::Context(x, y) => {
                card(c, self.context_area(x, y));
                for (i, &(name, _, icon)) in CONTEXT.iter().enumerate() {
                    row(c, self.context_row(x, y, i), icon, name, hover == Some(Spot::Context(i)), theme::accent_dark());
                }
            }
            Popup::Volume => {
                let m = self.volume_area();
                card(c, m);
                let mute = self.volume_mute();
                if hover == Some(Spot::VolumeMute) {
                    c.rounded(mute, 8, theme::SURFACE_HOVER);
                }
                icons::draw(c, self.speaker(), Rect::new(mute.x + 8, mute.y + 8, 24, 24), theme::TEXT);
                let t = self.volume_track();
                let silent = self.muted || self.volume == 0;
                c.rounded(t, 3, rgba(255, 255, 255, 40));
                let filled = t.w * self.volume as i32 / 100;
                if filled > 0 {
                    c.rounded(Rect::new(t.x, t.y, filled.max(6), t.h), 3, if silent { theme::DIM } else { theme::accent() });
                }
                let knob = (t.x + filled) as f32;
                let lit = hover == Some(Spot::VolumeSlider);
                c.circle(knob, (t.y + t.h / 2) as f32, if lit { 9.0 } else { 8.0 }, if silent { rgb(0xC8, 0xCC, 0xDA) } else { rgb(255, 255, 255) });
                let text = if self.muted { "muted".to_string() } else { format!("{}%", self.volume) };
                let w = fonts.width(&text, Face::Bold, theme::FONT);
                let y = m.y + (m.h - fonts.line_height(Face::Bold, theme::FONT)) / 2;
                fonts.draw(c, m.right() - 14 - w, y, &text, Face::Bold, theme::FONT, theme::TEXT);
            }
            Popup::Calendar(offset) => {
                let m = self.calendar_area();
                card(c, m);
                let today: DateTime = self.prefs.local(self.now);
                let month0 = i64::from(today.month) - 1 + i64::from(offset);
                let (year, month) = (today.year + month0.div_euclid(12), month0.rem_euclid(12) as u32 + 1);
                let title = format!("{} {year}", MONTHS[month as usize - 1]);
                let w = fonts.width(&title, Face::Bold, theme::FONT);
                fonts.draw(c, m.x + (m.w - w) / 2, m.y + 14, &title, Face::Bold, theme::FONT, theme::TEXT);
                for (forward, icon, turn) in [(false, Icon::Back, -1), (true, Icon::Forward, 1)] {
                    let r = self.turn(forward);
                    if hover == Some(Spot::CalendarTurn(turn)) {
                        c.rounded(r, 6, theme::SURFACE_HOVER);
                    }
                    icons::draw(c, icon, Rect::new(r.x + 6, r.y + 5, 18, 18), theme::TEXT);
                }
                let cell = |i: i32| Rect::new(m.x + 12 + i % 7 * DAY, m.y + 46 + i / 7 * DAY, DAY, DAY);
                let centred = |c: &mut Canvas, r: Rect, text: &str, face, color| {
                    let w = fonts.width(text, face, theme::FONT_SMALL);
                    fonts.draw(c, r.x + (r.w - w) / 2, r.y + 8, text, face, theme::FONT_SMALL, color);
                };
                for (i, name) in gui::prefs::WEEKDAYS.iter().enumerate() {
                    centred(c, cell(i as i32), &name[..2], Face::Bold, theme::DIM);
                }
                let first = days_from_date(year, month, 1);
                let next = days_from_date(year + i64::from(month == 12), month % 12 + 1, 1);
                let lead = (first + 3).rem_euclid(7) as i32;
                for day in 1..=(next - first) as i32 {
                    let r = cell(7 + lead + day - 1);
                    let now = offset == 0 && day as u32 == today.day;
                    if now {
                        c.circle((r.x + DAY / 2) as f32, (r.y + DAY / 2) as f32, 14.0, theme::accent_dark());
                    }
                    centred(c, r, &day.to_string(), if now { Face::Bold } else { Face::Regular }, theme::TEXT);
                }
                let footer = format!("{}  ·  {}", self.prefs.zone(), self.info);
                let footer = fonts.fit(&footer, Face::Regular, 11, m.w - 24);
                let w = fonts.width(&footer, Face::Regular, 11);
                fonts.draw(c, m.x + (m.w - w) / 2, m.bottom() - 20, &footer, Face::Regular, 11, theme::DIM);
            }
        }
    }

    pub fn draw_toast(&self, c: &mut Canvas, fonts: &Fonts) {
        let Some(text) = &self.toast else { return };
        let t = self.toast_area();
        c.shadow(t, 10, 16, 4, 120);
        c.rounded(t, 10, rgb(0x24, 0x29, 0x39));
        c.outline(t, 10, theme::accent());
        icons::draw(c, Icon::Info, Rect::new(t.x + 14, t.y + (t.h - 24) / 2, 24, 24), theme::accent());
        let text = fonts.fit(text, Face::Regular, theme::FONT_SMALL, t.w - 58);
        fonts.draw(c, t.x + 48, t.y + (t.h - fonts.line_height(Face::Regular, theme::FONT_SMALL)) / 2, &text, Face::Regular, theme::FONT_SMALL, theme::TEXT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Shell {
        Shell::new(Rect::new(0, 0, 1280, 800), Prefs::default(), "test".into())
    }

    #[test]
    fn panel_spots() {
        let mut s = shell();
        let tasks = [Task { id: 7, title: "t".into(), icon: Icon::File, focused: true, minimized: false }];
        assert_eq!(s.at(20, 780, &tasks), Some(Spot::Launcher));
        assert_eq!(s.at(140, 780, &tasks), Some(Spot::Pinned(0)));
        assert_eq!(s.at(260, 780, &tasks), Some(Spot::Window(7)));
        assert_eq!(s.at(700, 780, &tasks), Some(Spot::Background));
        assert_eq!(s.at(1200, 780, &tasks), Some(Spot::Clock));
        assert_eq!(s.at(20, 400, &tasks), None);
        s.popup = Popup::Start(None);
        let r = s.app_row(1);
        assert_eq!(s.at(r.x + 4, r.y + 4, &tasks), Some(Spot::App(1)));
        let r = s.session_row(3);
        assert_eq!(s.at(r.x + 4, r.y + 4, &tasks), Some(Spot::Session(3)));
        assert!(s.menu_area().y >= 0);
    }

    #[test]
    fn volume_slider() {
        let mut s = shell();
        let b = s.volume_button();
        assert_eq!(s.at(b.x + 4, b.y + 4, &[]), Some(Spot::Volume));
        // The speaker sits between the processor graph and the network.
        assert!(s.cpu().right() < b.x && b.right() < s.net_button().x);
        s.popup = Popup::Volume;
        let t = s.volume_track();
        assert_eq!(s.at(t.x + t.w / 2, t.y + 2, &[]), Some(Spot::VolumeSlider));
        let m = s.volume_mute();
        assert_eq!(s.at(m.x + 4, m.y + 4, &[]), Some(Spot::VolumeMute));
        assert_eq!(s.volume_at(t.x), 0);
        assert_eq!(s.volume_at(t.x - 50), 0);
        assert_eq!(s.volume_at(t.right()), 100);
        assert_eq!(s.volume_at(t.right() + 50), 100);
        assert_eq!(s.volume_at(t.x + t.w / 2), 50);
        assert!(s.volume_area().right() <= s.screen.w && s.volume_area().x >= 0);
    }

    #[test]
    fn audio_report() {
        assert_eq!(audio_settings("volume 35\nmute on\n"), (35, true));
        assert_eq!(audio_settings("volume 500\nmute off\n"), (100, false));
        assert_eq!(audio_settings(""), (70, false));
    }

    #[test]
    fn shutting_down_takes_two_clicks() {
        let mut s = shell();
        s.popup = Popup::Start(None);
        assert_eq!(s.choose(Spot::Session(3)), None);
        assert_eq!(s.popup, Popup::Start(Some(3)));
        assert_eq!(s.choose(Spot::Session(3)), Some(Command::ShutDown));
        // Another one asks again.
        assert_eq!(s.choose(Spot::Session(2)), None);
        assert_eq!(s.choose(Spot::Session(1)), Some(Command::LogOut));
    }

    #[test]
    fn network_states() {
        assert_eq!(network("link down\nipv4 none\n"), Network::Down);
        assert_eq!(network("link up 1000 full\nipv4 10.0.2.15/24\n"), Network::Wired);
        assert_eq!(network("using wifi mac aa\nipv4 10.0.0.2/24\n"), Network::Wifi);
    }
}
