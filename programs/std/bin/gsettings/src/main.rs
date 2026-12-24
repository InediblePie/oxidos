//! `gsettings [PAGE]`: the desktop's and the machine's settings.

mod net;

use gui::icons::{self, Icon};
use gui::prefs::{self, Prefs};
use gui::{App, Face, Look, Rect, Scroll, Ui, Waker, Window, theme};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const SIDEBAR: i32 = 170;
const PAGES: [(&str, &str, Icon); 8] = [
    ("appearance", "Appearance", Icon::Eye),
    ("time", "Date and time", Icon::Sun),
    ("units", "Units", Icon::Calculator),
    ("display", "Display", Icon::Monitor),
    ("mouse", "Mouse", Icon::Widgets),
    ("network", "Network", Icon::Wired),
    ("services", "Services", Icon::Gear),
    ("about", "About", Icon::Info),
];
const WLAN_CONFIG: &str = "/etc/wlan.conf";
const SERVICE_DIR: &str = "/etc/service.d";

struct Service {
    name: String,
    description: String,
    state: String,
    at_boot: bool,
}

struct Settings {
    page: usize,
    prefs: Prefs,
    /// What the last change or command said.
    message: String,
    /// What the network and service pages show, and when it was read.
    net: String,
    wlan: String,
    services: Vec<Service>,
    read_at: Option<std::time::Instant>,
    scroll: Scroll,
    ssid: String,
    passphrase: String,
    /// What is running, and where its last words will be.
    busy: Option<(String, Arc<Mutex<Option<String>>>)>,
    backlight: u32,
    waker: Option<Waker>,
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(target_os = "rustos")]
fn backlight(percent: u32) -> u32 {
    gui::device::Gpu::open().and_then(|mut g| g.backlight(percent)).unwrap_or(0)
}

#[cfg(not(target_os = "rustos"))]
fn backlight(_percent: u32) -> u32 {
    0
}

#[cfg(target_os = "rustos")]
fn root_free() -> Option<(u64, u64)> {
    let s = std::os::rustos::fs::statfs("/").ok()?;
    let size = u64::from(s.block_size);
    Some((s.free_blocks * size, s.blocks * size))
}

#[cfg(not(target_os = "rustos"))]
fn root_free() -> Option<(u64, u64)> {
    None
}

/// Write the Wi-Fi network to join, readable by root only.
fn save_wlan(config: &wlan::config::Config) -> std::io::Result<()> {
    let temporary = format!("{WLAN_CONFIG}.new");
    let _ = std::fs::remove_file(&temporary);
    std::fs::File::create(&temporary)?;
    only_owner(&temporary)?;
    std::fs::write(&temporary, config.render())?;
    std::fs::rename(&temporary, WLAN_CONFIG)
}

#[cfg(target_os = "rustos")]
fn only_owner(path: &str) -> std::io::Result<()> {
    std::os::rustos::fs::chmod(path, 0o600)
}

#[cfg(not(target_os = "rustos"))]
fn only_owner(_path: &str) -> std::io::Result<()> {
    Ok(())
}

fn services() -> Vec<Service> {
    let enabled = svc::enabled_list(&read(svc::ENABLED));
    let mut all: Vec<Service> = std::fs::read_dir(SERVICE_DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".service").map(String::from))
        .filter(|n| svc::valid_name(n))
        .map(|name| {
            let description = svc::parse_unit(&read(&format!("{SERVICE_DIR}/{name}.service"))).map_or_else(|e| format!("broken: {e}"), |u| u.description);
            let state = std::fs::read_to_string(format!("{}/status/{name}", svc::RUN)).map_or_else(|_| "stopped".into(), |s| s.trim().to_string());
            let at_boot = enabled.contains(&name);
            Service { name, description, state, at_boot }
        })
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

fn heading(ui: &mut Ui, text: &str) {
    ui.space(6);
    ui.colored(text, theme::DIM);
}

impl Settings {
    fn new(page: usize) -> Settings {
        Settings {
            page,
            prefs: prefs::current(),
            message: String::new(),
            net: String::new(),
            wlan: String::new(),
            services: Vec::new(),
            read_at: None,
            scroll: Scroll::default(),
            ssid: wlan::config::Config::parse(&read(WLAN_CONFIG)).map_or_else(String::new, |c| c.ssid),
            passphrase: String::new(),
            busy: None,
            backlight: 0,
            waker: None,
        }
    }

    fn save(&mut self, ui: &mut Ui) {
        match self.prefs.save() {
            Ok(()) => {
                self.message.clear();
                ui.prefs_changed();
            }
            Err(e) => self.message = format!("Cannot save the settings: {e}"),
        }
    }

    /// Run commands one after another beside the window; the last thing said is kept.
    fn run(&mut self, label: &str, commands: &[&[&str]]) {
        if self.busy.is_some() {
            return;
        }
        let commands: Vec<Vec<String>> = commands.iter().map(|c| c.iter().map(|w| w.to_string()).collect()).collect();
        let result = Arc::new(Mutex::new(None));
        let (slot, waker) = (result.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let mut said = String::new();
            for c in commands {
                said = match std::process::Command::new(&c[0]).args(&c[1..]).stdin(std::process::Stdio::null()).output() {
                    Ok(o) if o.status.success() => String::new(),
                    Ok(o) => String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("it failed").to_string(),
                    Err(e) => format!("{}: {e}", c[0]),
                };
                if !said.is_empty() {
                    break;
                }
            }
            if let Ok(mut s) = slot.lock() {
                *s = Some(said);
            }
            if let Some(w) = waker {
                w.wake();
            }
        });
        self.busy = Some((label.to_string(), result));
    }

    fn sample(&mut self) {
        let done = self.busy.as_ref().and_then(|(_, r)| r.lock().ok()?.take());
        if let Some(said) = done {
            self.busy = None;
            self.message = said;
            self.read_at = None;
        }
        if self.read_at.is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) {
            return;
        }
        self.read_at = Some(std::time::Instant::now());
        match PAGES[self.page].0 {
            "network" => (self.net, self.wlan) = (read("/sys/net"), read("/sys/wlan")),
            "services" => self.services = services(),
            "display" => self.backlight = backlight(0),
            _ => {}
        }
    }

    fn appearance(&mut self, ui: &mut Ui) {
        heading(ui, "Accent colour");
        let (row, _) = ui.area(ui.available_width(), 40);
        for (i, (name, color, _)) in theme::ACCENTS.iter().enumerate() {
            let at = Rect::new(row.x + i as i32 * 46, row.y + 2, 36, 36);
            let id = ui.widget_id();
            let (hovered, _, clicked) = ui.interact_at(id, at);
            ui.canvas.circle(at.x as f32 + 18.0, at.y as f32 + 18.0, if hovered { 17.0 } else { 15.0 }, *color);
            if i == self.prefs.accent {
                ui.canvas.circle(at.x as f32 + 18.0, at.y as f32 + 18.0, 6.0, theme::TEXT);
            }
            if hovered {
                ui.text_at(Rect::new(row.x + 6 * 46 + 8, row.y, 90, 40), name, Face::Regular, theme::FONT_SMALL, theme::DIM);
            }
            if clicked {
                self.prefs.accent = i;
                self.save(ui);
            }
        }
        heading(ui, "Wallpaper");
        let width = ui.available_width();
        let columns = ((width + 10) / 140).clamp(1, 6);
        let rows = (theme::WALLPAPERS.len() as i32 + columns - 1) / columns;
        let (area, _) = ui.area(width, rows * 100);
        for (i, (name, top, bottom)) in theme::WALLPAPERS.iter().enumerate() {
            let i = i as i32;
            let at = Rect::new(area.x + (i % columns) * 140, area.y + (i / columns) * 100, 128, 72);
            let id = ui.widget_id();
            let (hovered, _, clicked) = ui.interact_at(id, at);
            ui.canvas.gradient(at, 8, *top, *bottom);
            let chosen = self.prefs.wallpaper == *name;
            if chosen || hovered {
                ui.canvas.outline(at, 8, if chosen { theme::accent() } else { theme::DIM });
                ui.canvas.outline(at.inflate(-1), 7, if chosen { theme::accent() } else { theme::DIM });
            }
            ui.text_at(Rect::new(at.x, at.bottom(), at.w, 22), name, Face::Regular, theme::FONT_SMALL, if chosen { theme::TEXT } else { theme::DIM });
            if clicked {
                self.prefs.wallpaper = name.to_string();
                self.save(ui);
            }
        }
        if self.prefs.wallpaper.starts_with('/') {
            ui.label(&ui.fonts.fit(&format!("Picture: {}", self.prefs.wallpaper), Face::Regular, theme::FONT, ui.available_width()));
        }
        ui.dim("For a picture of your own, open it in the Image Viewer and choose");
        ui.dim("\"Set as wallpaper\".");
    }

    fn time(&mut self, ui: &mut Ui) {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let t = self.prefs.local(now);
        ui.heading(&self.prefs.time_of_day(&t));
        ui.label(&format!("{}, {} {} {}", prefs::WEEKDAYS[t.weekday as usize % 7], t.day, prefs::MONTHS[(t.month as usize + 11) % 12], t.year));
        heading(ui, "Time zone");
        let mut change = 0;
        ui.row(|ui| {
            if ui.button("− 1 h") {
                change = -60;
            }
            if ui.button("− 15 min") {
                change = -15;
            }
            if ui.button("+ 15 min") {
                change = 15;
            }
            if ui.button("+ 1 h") {
                change = 60;
            }
        });
        ui.label(&self.prefs.zone());
        if change != 0 {
            self.prefs.utc_offset = (self.prefs.utc_offset + change).clamp(-12 * 60, 14 * 60);
            self.save(ui);
        }
        ui.dim("Daylight saving time is not applied by itself.");
        heading(ui, "Clock");
        let mut changed = ui.checkbox("24-hour clock", &mut self.prefs.clock_24h);
        changed |= ui.checkbox("Show seconds", &mut self.prefs.seconds);
        if changed {
            self.save(ui);
        }
        ui.dim("The time itself is kept by the sntp service.");
    }

    fn units(&mut self, ui: &mut Ui) {
        let mut changed = false;
        let mut choice = |ui: &mut Ui, title: &str, names: [&str; 2], value: &mut bool, example: String| {
            heading(ui, title);
            let mut i = usize::from(*value);
            if ui.segmented(&names, &mut i) {
                *value = i == 1;
                changed = true;
            }
            ui.dim(&example);
        };
        let p = self.prefs.clone();
        choice(ui, "Temperature", ["Celsius", "Fahrenheit"], &mut self.prefs.fahrenheit, format!("A warm processor: {}", p.temperature(65)));
        choice(ui, "Sizes", ["1024 (GiB)", "1000 (GB)"], &mut self.prefs.decimal_sizes, format!("8,000,000,000 bytes: {}", p.bytes(8_000_000_000)));
        choice(ui, "Clock speeds", ["GHz", "MHz"], &mut self.prefs.mhz, format!("A processor at {}", p.frequency(1900)));
        choice(ui, "Network speeds", ["Bytes", "Bits"], &mut self.prefs.net_bits, format!("A full gigabit link: {}", p.rate(125e6)));
        if changed {
            self.save(ui);
        }
    }

    fn display(&mut self, ui: &mut Ui) {
        let gpu = read("/sys/gpustat");
        heading(ui, "Screen");
        ui.label(&format!("Resolution: {}", net::value(&gpu, "screen").unwrap_or("unknown")));
        let caps = net::value(&gpu, "caps").unwrap_or("0");
        let how = if caps == "0" { "drawn by the processor" } else { "accelerated" };
        ui.label(&format!("Driver: {} ({how})", net::value(&gpu, "backend").unwrap_or("none")));
        heading(ui, "Brightness");
        if self.backlight == 0 {
            ui.dim("This screen's brightness cannot be set here.");
            return;
        }
        // Never quite off: that would leave nothing to turn it up with.
        let mut at = (self.backlight as f32 - 5.0) / 95.0;
        if ui.slider(&mut at) {
            self.backlight = backlight((5.0 + at * 95.0).round() as u32);
        }
        ui.label(&format!("{}%", self.backlight));
    }

    fn mouse(&mut self, ui: &mut Ui) {
        heading(ui, "Pointer speed");
        let mut i = usize::from(self.prefs.pointer_speed.clamp(1, 5) - 1);
        if ui.segmented(&["Slowest", "Slow", "Normal", "Fast", "Fastest"], &mut i) {
            self.prefs.pointer_speed = i as u8 + 1;
            self.save(ui);
        }
        heading(ui, "Touchpad scrolling");
        if ui.checkbox("Natural scrolling: the page follows your fingers", &mut self.prefs.natural_scroll) {
            self.save(ui);
        }
        ui.dim("Scroll by dragging two fingers on the touchpad.");
    }

    fn network(&mut self, ui: &mut Ui) {
        heading(ui, "Connection");
        let wifi = net::value(&self.net, "using").is_some();
        let link = net::value(&self.net, "link").unwrap_or("down");
        let link = match link.strip_prefix("up ") {
            Some(speed) => format!("{} connected, {} Mbit/s", if wifi { "Wi-Fi" } else { "Cable" }, speed.split(' ').next().unwrap_or("?")),
            None => "Not connected".to_string(),
        };
        ui.label(&link);
        let dns: Vec<String> = read("/etc/resolv.conf").lines().filter_map(|l| l.strip_prefix("nameserver ").map(str::to_string)).collect();
        let dns = dns.join(", ");
        for (name, value) in [("Address", net::value(&self.net, "ipv4")), ("Gateway", net::value(&self.net, "gateway")), ("DNS", Some(dns.as_str())), ("Hardware", net::value(&self.net, "mac"))] {
            ui.dim(&format!("{name}: {}", value.filter(|v| !v.is_empty()).unwrap_or("none")));
        }

        heading(ui, "Wi-Fi");
        if self.wlan.starts_with("no supported") || self.wlan.is_empty() {
            ui.dim("This computer has no wireless card that is supported.");
            return;
        }
        ui.dim(&format!("State: {}", net::value(&self.wlan, "state").unwrap_or("unknown")));
        let networks = net::networks(&self.wlan);
        ui.row(|ui| {
            if ui.button("Scan") {
                self.run("Looking for networks", &[&["/bin/wlan", "scan"]]);
            }
            if ui.button("Disconnect") {
                self.run("Disconnecting", &[&["/bin/service", "stop", "wlan"], &["/bin/service", "disable", "wlan"]]);
            }
        });
        let shown = networks.len().min(8) as i32;
        if shown > 0 {
            let (list, _) = ui.area(ui.available_width(), shown * 28);
            let ssid = &self.ssid;
            let event = ui.list_at(list, &mut self.scroll, networks.len(), 28, &|i| networks[i].name == *ssid, |ui, row| {
                let n = &networks[row.index];
                icons::draw(&mut ui.canvas, Icon::Wifi, Rect::new(row.rect.x + 8, row.rect.y + 5, 18, 18), theme::TEXT);
                let name = ui.fonts.fit(&n.name, Face::Regular, theme::FONT, row.rect.w - 170);
                ui.text_at(Rect::new(row.rect.x + 34, row.rect.y, row.rect.w - 170, row.rect.h), &name, Face::Regular, theme::FONT, theme::TEXT);
                let about = format!("{}  {} dBm", n.security, n.signal);
                ui.text_right(Rect::new(row.rect.x, row.rect.y, row.rect.w - 8, row.rect.h), &about, Face::Regular, theme::FONT_SMALL, theme::DIM);
            });
            if let Some(i) = event.clicked {
                self.ssid = networks[i].name.clone();
            }
        }
        let width = ui.available_width().min(320);
        let (field, _) = ui.area(width, 32);
        ui.field_at(field, &mut self.ssid, "Network name", false);
        let (field, _) = ui.area(width, 32);
        let entered = ui.field_at(field, &mut self.passphrase, "Passphrase (WPA2)", true);
        if ui.styled_button("Join", Look::Primary) || entered {
            let config = wlan::config::Config { ssid: self.ssid.clone(), passphrase: self.passphrase.clone() };
            if !config.valid() {
                self.message = "A name has 1 to 32 characters and a passphrase 8 to 63".to_string();
            } else if let Err(e) = save_wlan(&config) {
                self.message = format!("Cannot save it: {e}");
            } else {
                self.passphrase.clear();
                self.run("Joining", &[&["/bin/service", "enable", "wlan"], &["/bin/service", "restart", "wlan"]]);
            }
        }
        ui.dim("The cable is used whenever it is plugged in.");
    }

    fn service_list(&mut self, ui: &mut Ui) {
        let height = ui.available_height().max(60);
        let (list, _) = ui.area(ui.available_width(), height - 4);
        let services = &self.services;
        let mut wanted: Option<(&'static str, String)> = None;
        ui.list_at(list, &mut self.scroll, services.len(), 58, &|_| false, |ui, row| {
            let s = &services[row.index];
            let r = row.rect;
            let running = s.state.starts_with("running");
            let dot = if running { theme::GOOD } else if s.state.starts_with("failed") { theme::BAD } else { theme::BORDER };
            ui.canvas.circle((r.x + 14) as f32, (r.y + 18) as f32, 5.0, dot);
            let wide = (r.w - 230).max(60);
            ui.text_at(Rect::new(r.x + 28, r.y + 6, wide, 24), &s.name, Face::Bold, theme::FONT, theme::TEXT);
            let about = ui.fonts.fit(&format!("{} — {}", s.state, s.description), Face::Regular, theme::FONT_SMALL, wide);
            ui.text_at(Rect::new(r.x + 28, r.y + 30, wide, 20), &about, Face::Regular, theme::FONT_SMALL, theme::DIM);
            let boot = if s.at_boot { Look::Chosen } else { Look::Normal };
            if ui.button_at(Rect::new(r.right() - 196, r.y + 14, 90, 30), None, if s.at_boot { "At boot ✓" } else { "At boot" }, boot) {
                wanted = Some((if s.at_boot { "disable" } else { "enable" }, s.name.clone()));
            }
            let (verb, label, look) = if running { ("stop", "Stop", Look::Danger) } else { ("start", "Start", Look::Primary) };
            if ui.button_at(Rect::new(r.right() - 98, r.y + 14, 90, 30), None, label, look) {
                wanted = Some((verb, s.name.clone()));
            }
            ui.canvas.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), theme::BORDER);
        });
        if let Some((verb, name)) = wanted {
            self.run(&format!("{verb} {name}"), &[&["/bin/service", verb, &name]]);
        }
    }

    fn about(&mut self, ui: &mut Ui) {
        ui.heading("rust_os");
        ui.dim("A small Unix-like system written in Rust.");
        ui.space(8);
        let cpu = read("/sys/cpustat");
        let mem = read("/sys/mem");
        let gpu = read("/sys/gpustat");
        let uptime: u64 = read("/sys/uptime").split(['.', '\n']).next().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let mut lines = vec![
            ("Computer name", read("/etc/hostname").trim().to_string()),
            ("Processor", net::value(&cpu, "brand").unwrap_or("unknown").to_string()),
            ("Processors", net::value(&cpu, "cpus").unwrap_or("?").to_string()),
        ];
        let memory: u64 = mem.lines().find_map(|l| l.strip_prefix("total_kib")?.trim_start_matches([' ', ':']).trim().parse().ok()).unwrap_or(0);
        lines.push(("Memory", self.prefs.bytes(memory * 1024)));
        lines.push(("Graphics", net::value(&gpu, "backend").unwrap_or("none").to_string()));
        if let Some((free, total)) = root_free() {
            lines.push(("Disk", format!("{} free of {}", self.prefs.bytes(free), self.prefs.bytes(total))));
        }
        lines.push(("Running for", format!("{} h {} min", uptime / 3600, uptime / 60 % 60)));
        for (name, value) in lines {
            let (row, _) = ui.area(ui.available_width(), 22);
            ui.text_at(Rect::new(row.x, row.y, 130, row.h), name, Face::Regular, theme::FONT_SMALL, theme::DIM);
            let value = ui.fonts.fit(&value, Face::Regular, theme::FONT, row.w - 134);
            ui.text_at(Rect::new(row.x + 134, row.y, row.w - 134, row.h), &value, Face::Regular, theme::FONT, theme::TEXT);
        }
    }
}

impl App for Settings {
    fn started(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    fn refresh(&self) -> Option<Duration> {
        matches!(PAGES[self.page].0, "time" | "network" | "services" | "display").then(|| Duration::from_secs(1))
    }

    fn ui(&mut self, ui: &mut Ui) {
        // Another window may have changed them.
        self.prefs = prefs::current();
        self.sample();
        let bounds = ui.canvas.bounds();
        ui.canvas.fill(Rect::new(0, 0, SIDEBAR, bounds.h), theme::SIDEBAR);
        ui.canvas.fill(Rect::new(SIDEBAR - 1, 0, 1, bounds.h), theme::BORDER);
        for (i, (_, title, icon)) in PAGES.iter().enumerate() {
            let r = Rect::new(8, 10 + i as i32 * 36, SIDEBAR - 17, 34);
            let look = if i == self.page { Look::Chosen } else { Look::Flat };
            if ui.button_at(r, None, "", look) && self.page != i {
                self.page = i;
                self.read_at = None;
                self.message.clear();
                self.scroll = Scroll::default();
                ui.release_keyboard();
                ui.repaint();
            }
            icons::draw(&mut ui.canvas, *icon, Rect::new(r.x + 10, r.y + 8, 18, 18), theme::TEXT);
            ui.text_at(Rect::new(r.x + 38, r.y, r.w - 38, r.h), title, Face::Regular, theme::FONT, theme::TEXT);
        }
        let content = Rect::new(SIDEBAR + 20, 14, bounds.w - SIDEBAR - 40, bounds.h - 48);
        let page = PAGES[self.page];
        ui.at(content, |ui| {
            ui.heading(page.1);
            match page.0 {
                "appearance" => self.appearance(ui),
                "time" => self.time(ui),
                "units" => self.units(ui),
                "display" => self.display(ui),
                "mouse" => self.mouse(ui),
                "network" => self.network(ui),
                "services" => self.service_list(ui),
                _ => self.about(ui),
            }
        });
        let said = match &self.busy {
            Some((label, _)) => format!("{label}…"),
            None => self.message.clone(),
        };
        if !said.is_empty() {
            let color = if self.busy.is_some() { theme::DIM } else { theme::WARN };
            let said = ui.fonts.fit(&said, Face::Regular, theme::FONT_SMALL, content.w);
            ui.text_at(Rect::new(content.x, bounds.h - 28, content.w, 22), &said, Face::Regular, theme::FONT_SMALL, color);
        }
    }
}

fn main() {
    let wanted = std::env::args().nth(1).unwrap_or_default();
    let page = PAGES.iter().position(|p| p.0 == wanted).unwrap_or(0);
    prefs::reload();
    let window = Window::new("Settings", 740, 540).icon(Icon::Gear);
    if let Err(e) = gui::run(window, Settings::new(page)) {
        eprintln!("gsettings: {e}");
        std::process::exit(1);
    }
}
