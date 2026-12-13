//! `gmon [processes|performance]`: the task manager. What runs, and how hard the processor,
//! memory, graphics, disk and network are working.

mod graph;
mod stats;

use graph::History;
use gui::icons::Icon;
use gui::prefs::{self, Prefs};
use gui::{App, Face, Item, Key, Look, Menu, MenuEvent, Rect, Scroll, Ui, Window, rgb, theme};
use stats::{Process, Processor};
use std::time::{Duration, Instant};

const TABS: i32 = 40;
const SIDE: i32 = 190;
const ROW: i32 = 26;
const VIEWS: [&str; 5] = ["Processor", "Memory", "Graphics", "Disk", "Network"];
const TERM: u32 = 15;
const KILL: u32 = 9;

fn colors(view: usize) -> u32 {
    [rgb(0x4F, 0x9D, 0xFF), theme::PURPLE, theme::GOOD, theme::WARN, rgb(0x5F, 0xD0, 0xD8)][view]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Pid,
    User,
    Cpu,
    Memory,
    Threads,
}

/// A process with its share of the processors since the last reading.
struct Row {
    p: Process,
    user: String,
    cpu: f32,
}

#[derive(Default)]
struct Reading {
    cpustat: String,
    gpustat: String,
    mem: String,
    net: String,
    processors: Vec<Processor>,
    processes: Vec<Process>,
    /// Bytes: received, sent, read, written.
    io: [u64; 4],
    /// Microjoules: package, cores, graphics, memory.
    energy: [Option<u64>; 4],
    gpu_busy_ns: Option<u64>,
    presents: u64,
    vblanks: u64,
}

struct Monitor {
    tab: usize,
    view: usize,
    per_processor: bool,
    prefs: Prefs,
    last: Reading,
    at: Option<Instant>,
    rows: Vec<Row>,
    total_cpu: History,
    each_cpu: Vec<History>,
    memory: History,
    gpu: History,
    gpu_clock: History,
    net: [History; 2],
    disk: [History; 2],
    watts: [Option<f64>; 4],
    package_watts: History,
    presents_per_second: f32,
    refresh_hz: f32,
    sort: Column,
    ascending: bool,
    filter: String,
    selected: Option<u32>,
    scroll: Scroll,
    menu: Option<Menu>,
    /// The process about to be ended, and with what.
    confirm: Option<(u32, String, u32)>,
    units: bool,
    message: String,
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(target_os = "rustos")]
fn signal(pid: u32, sig: u32) -> std::io::Result<()> {
    std::os::rustos::process::signal(i64::from(pid), sig)
}

#[cfg(not(target_os = "rustos"))]
fn signal(_pid: u32, _sig: u32) -> std::io::Result<()> {
    Err(std::io::Error::other("processes can only be ended on rust_os"))
}

#[cfg(target_os = "rustos")]
fn disk_space() -> Option<(u64, u64)> {
    let s = std::os::rustos::fs::statfs("/").ok()?;
    let size = u64::from(s.block_size);
    Some((s.free_blocks * size, s.blocks * size))
}

#[cfg(not(target_os = "rustos"))]
fn disk_space() -> Option<(u64, u64)> {
    None
}

fn take_reading() -> Reading {
    let cpustat = read("/sys/cpustat");
    let gpustat = read("/sys/gpustat");
    let io = read("/sys/iostat");
    let io = ["net_rx_bytes", "net_tx_bytes", "disk_read_bytes", "disk_write_bytes"].map(|k| stats::number(&io, k).unwrap_or(0));
    let energy = ["energy_package_uj", "energy_cores_uj", "energy_graphics_uj", "energy_memory_uj"].map(|k| stats::number(&cpustat, k));
    Reading {
        processors: stats::processors(&cpustat),
        processes: stats::processes(&read("/sys/procstat")),
        io,
        energy,
        gpu_busy_ns: stats::number(&gpustat, "busy_ns"),
        presents: stats::number(&gpustat, "presents").unwrap_or(0),
        vblanks: stats::number(&gpustat, "vblanks").unwrap_or(0),
        mem: read("/sys/mem"),
        net: read("/sys/net"),
        cpustat,
        gpustat,
    }
}

/// (used, total) memory in KiB: the caches count as spare.
fn memory_use(mem: &str) -> (u64, u64) {
    let get = |k| stats::number(mem, k).unwrap_or(0);
    let total = get("total_kib");
    (total.saturating_sub(get("free_kib") + get("page_cache_kib") + get("block_cache_kib")), total)
}

fn duration(seconds: u64) -> String {
    match seconds / 86_400 {
        0 => format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60),
        days => format!("{days} d {}:{:02}", seconds / 3600 % 24, seconds / 60 % 60),
    }
}

impl Monitor {
    fn new(tab: usize) -> Monitor {
        Monitor {
            tab,
            view: 0,
            per_processor: false,
            prefs: prefs::current(),
            last: Reading::default(),
            at: None,
            rows: Vec::new(),
            total_cpu: History::default(),
            each_cpu: Vec::new(),
            memory: History::default(),
            gpu: History::default(),
            gpu_clock: History::default(),
            net: Default::default(),
            disk: Default::default(),
            watts: [None; 4],
            package_watts: History::default(),
            presents_per_second: 0.0,
            refresh_hz: 0.0,
            sort: Column::Cpu,
            ascending: false,
            filter: String::new(),
            selected: None,
            scroll: Scroll::default(),
            menu: None,
            confirm: None,
            units: false,
            message: String::new(),
        }
    }

    fn sample(&mut self) {
        let now = take_reading();
        let seconds = self.at.map_or(0.0, |t| t.elapsed().as_secs_f64());
        self.at = Some(Instant::now());
        let first = seconds == 0.0;
        let passwd = read("/etc/passwd");
        let processors = now.processors.len().max(1);
        let elapsed_ns = seconds * 1e9 * processors as f64;
        self.rows = now
            .processes
            .iter()
            .map(|p| {
                let before = self.last.processes.iter().find(|q| q.pid == p.pid).map(|q| q.cpu_ns);
                let cpu = before.filter(|_| !first).map_or(0.0, |b| (p.cpu_ns.saturating_sub(b) as f64 / elapsed_ns.max(1.0)).min(1.0) as f32);
                Row { user: stats::user_name(&passwd, p.uid), cpu, p: p.clone() }
            })
            .collect();
        self.order();

        let (used, total) = memory_use(&now.mem);
        self.memory.push(used as f32 / total.max(1) as f32);
        if !first {
            self.each_cpu.resize_with(now.processors.len(), History::default);
            let mut sum = 0.0;
            for (i, p) in now.processors.iter().enumerate() {
                let load = stats::load(self.last.processors.get(i).copied().unwrap_or_default(), *p);
                self.each_cpu[i].push(load);
                sum += load;
            }
            self.total_cpu.push(sum / processors as f32);
            let per_second = |now: u64, before: u64| (now.saturating_sub(before) as f64 / seconds) as f32;
            self.net[0].push(per_second(now.io[0], self.last.io[0]));
            self.net[1].push(per_second(now.io[1], self.last.io[1]));
            self.disk[0].push(per_second(now.io[2], self.last.io[2]));
            self.disk[1].push(per_second(now.io[3], self.last.io[3]));
            for i in 0..4 {
                self.watts[i] = match (self.last.energy[i], now.energy[i]) {
                    (Some(a), Some(b)) => stats::watts(a, b, seconds),
                    _ => None,
                };
            }
            if let Some(w) = self.watts[0] {
                self.package_watts.push(w as f32);
            }
            if let (Some(a), Some(b)) = (self.last.gpu_busy_ns, now.gpu_busy_ns) {
                self.gpu.push((b.saturating_sub(a) as f64 / (seconds * 1e9)).min(1.0) as f32);
            }
            self.presents_per_second = per_second(now.presents, self.last.presents);
            self.refresh_hz = per_second(now.vblanks, self.last.vblanks);
            if let Some(mhz) = stats::number(&now.gpustat, "freq_mhz") {
                self.gpu_clock.push(mhz as f32);
            }
        }
        self.last = now;
    }

    fn order(&mut self) {
        let (sort, ascending) = (self.sort, self.ascending);
        self.rows.sort_by(|a, b| {
            let by = match sort {
                Column::Name => a.p.name.to_lowercase().cmp(&b.p.name.to_lowercase()),
                Column::Pid => a.p.pid.cmp(&b.p.pid),
                Column::User => a.user.cmp(&b.user),
                Column::Cpu => a.cpu.total_cmp(&b.cpu),
                Column::Memory => a.p.rss_kib.cmp(&b.p.rss_kib),
                Column::Threads => a.p.threads.cmp(&b.p.threads),
            };
            let by = if ascending { by } else { by.reverse() };
            by.then_with(|| a.p.pid.cmp(&b.p.pid))
        });
    }

    fn end(&mut self, sig: u32) {
        let Some(row) = self.selected.and_then(|pid| self.rows.iter().find(|r| r.p.pid == pid)) else { return };
        self.confirm = Some((row.p.pid, row.p.name.clone(), sig));
    }

    fn processes(&mut self, ui: &mut Ui, area: Rect) {
        if !ui.typing() && self.confirm.is_none() {
            for (key, _) in ui.keys() {
                match key {
                    Key::Delete => self.end(TERM),
                    Key::Escape => self.selected = None,
                    _ => {}
                }
            }
        }
        let field = Rect::new(area.x + 10, area.y + 8, (area.w - 260).clamp(80, 300), 30);
        ui.field_at(field, &mut self.filter, "Find a process", false);
        let selected = self.selected.is_some();
        if ui.button_at(Rect::new(area.right() - 200, area.y + 8, 100, 30), None, "End task", if selected { Look::Primary } else { Look::Disabled }) {
            self.end(TERM);
        }
        if ui.button_at(Rect::new(area.right() - 92, area.y + 8, 82, 30), None, "Kill", if selected { Look::Danger } else { Look::Disabled }) {
            self.end(KILL);
        }

        let header = Rect::new(area.x, area.y + 46, area.w, 24);
        // The name takes what the numbers leave; a narrow window drops the last two.
        let wide = area.w >= 560;
        let fixed: &[(Column, &str, i32)] = if wide {
            &[(Column::Pid, "PID", 60), (Column::User, "User", 90), (Column::Cpu, "Processor", 100), (Column::Memory, "Memory", 100), (Column::Threads, "Threads", 76)]
        } else {
            &[(Column::Pid, "PID", 60), (Column::Cpu, "Processor", 90), (Column::Memory, "Memory", 90)]
        };
        let name_w = header.w - 12 - fixed.iter().map(|c| c.2).sum::<i32>();
        let mut x = header.x + 12;
        for &(column, title, w) in [(Column::Name, "Name", name_w)].iter().chain(fixed) {
            let r = Rect::new(x, header.y, w, header.h);
            x += w;
            let id = ui.widget_id();
            let (hovered, _, clicked) = ui.interact_at(id, r);
            let mark = match (self.sort == column, self.ascending) {
                (false, _) => "",
                (true, true) => "  ▲",
                (true, false) => "  ▼",
            };
            let ink = if hovered || self.sort == column { theme::TEXT } else { theme::DIM };
            ui.text_at(r, &format!("{title}{mark}"), Face::Bold, theme::FONT_SMALL, ink);
            if clicked {
                // Numbers start with the largest, words with the first.
                self.ascending = if self.sort == column { !self.ascending } else { matches!(column, Column::Name | Column::User | Column::Pid) };
                self.sort = column;
                self.order();
                ui.repaint();
            }
        }
        ui.canvas.fill(Rect::new(area.x, header.bottom(), area.w, 1), theme::BORDER);

        let needle = self.filter.to_lowercase();
        let shown: Vec<&Row> =
            self.rows.iter().filter(|r| needle.is_empty() || r.p.name.to_lowercase().contains(&needle) || r.p.pid.to_string() == needle || r.user == needle).collect();
        let list = Rect::new(area.x, header.bottom() + 1, area.w, area.bottom() - header.bottom() - 27);
        let chosen = self.selected;
        let p = self.prefs.clone();
        let event = ui.list_at(list, &mut self.scroll, shown.len(), ROW, &|i| chosen == Some(shown[i].p.pid), |ui, row| {
            let r = shown[row.index];
            let mut x = row.rect.x + 12;
            let ink = if r.p.zombie { theme::DIM } else { theme::TEXT };
            let mut cell = |ui: &mut Ui, w: i32, text: &str, color: u32| {
                let text = ui.fonts.fit(text, Face::Regular, theme::FONT_SMALL, w - 8);
                ui.text_at(Rect::new(x, row.rect.y, w - 6, row.rect.h), &text, Face::Regular, theme::FONT_SMALL, color);
                x += w;
            };
            let name = if r.p.zombie { format!("{} (ended)", r.p.name) } else { r.p.name.clone() };
            cell(ui, name_w, &name, ink);
            cell(ui, 60, &r.p.pid.to_string(), theme::DIM);
            if wide {
                cell(ui, 90, &r.user, theme::DIM);
            }
            let busy = if r.cpu >= 0.5 { theme::WARN } else if r.cpu >= 0.001 { ink } else { theme::DIM };
            cell(ui, if wide { 100 } else { 90 }, &format!("{:.1} %", r.cpu * 100.0), busy);
            cell(ui, if wide { 100 } else { 90 }, &p.bytes(r.p.rss_kib * 1024), ink);
            if wide {
                cell(ui, 76, &r.p.threads.to_string(), theme::DIM);
            }
        });
        let pids: Vec<u32> = shown.iter().map(|r| r.p.pid).collect();
        let count = pids.len();
        if let Some(i) = event.clicked {
            self.selected = Some(pids[i]);
            ui.release_keyboard();
            ui.repaint();
        }
        if let Some(Some(i)) = event.context {
            self.selected = Some(pids[i]);
            let items = vec![Item::new("End task").hint("Del"), Item::new("Kill").icon(Icon::Power), Item::new("Copy process ID")];
            self.menu = Some(Menu { x: ui.input.x, y: ui.input.y, items });
        }

        let (used, total) = memory_use(&self.last.mem);
        let summary = format!(
            "{count} processes   Processor {:.0} %   Memory {} of {}",
            self.total_cpu.last() * 100.0,
            self.prefs.bytes(used * 1024),
            self.prefs.bytes(total * 1024)
        );
        let foot = Rect::new(area.x, area.bottom() - 26, area.w, 26);
        ui.canvas.fill(foot, theme::SIDEBAR);
        ui.text_at(Rect::new(foot.x + 10, foot.y, foot.w - 20, foot.h), &summary, Face::Regular, theme::FONT_SMALL, theme::DIM);
        if !self.message.is_empty() {
            let message = ui.fonts.fit(&self.message, Face::Regular, theme::FONT_SMALL, foot.w / 2);
            ui.text_right(Rect::new(foot.x, foot.y, foot.w - 10, foot.h), &message, Face::Regular, theme::FONT_SMALL, theme::BAD);
        }
    }

    /// The list of resources at the left of the performance tab.
    fn side(&mut self, ui: &mut Ui, area: Rect) {
        ui.canvas.fill(area, theme::SIDEBAR);
        ui.canvas.fill(Rect::new(area.right() - 1, area.y, 1, area.h), theme::BORDER);
        let p = self.prefs.clone();
        let height = ((area.h - 8) / VIEWS.len() as i32).min(72);
        for (i, name) in VIEWS.iter().enumerate() {
            let r = Rect::new(area.x + 6, area.y + 6 + i as i32 * height, area.w - 13, height - 4);
            let look = if i == self.view { Look::Chosen } else { Look::Flat };
            if ui.button_at(r, None, "", look) && self.view != i {
                self.view = i;
                ui.repaint();
            }
            let (history, top, now): (&History, f32, String) = match i {
                0 => (&self.total_cpu, 1.0, format!("{:.0} %", self.total_cpu.last() * 100.0)),
                1 => (&self.memory, 1.0, format!("{:.0} %", self.memory.last() * 100.0)),
                2 if self.last.gpu_busy_ns.is_some() => (&self.gpu, 1.0, format!("{:.0} %", self.gpu.last() * 100.0)),
                2 => (&self.gpu, 1.0, "—".to_string()),
                3 => {
                    let total = self.disk[0].last() + self.disk[1].last();
                    (&self.disk[0], self.disk[0].most().max(64e3), format!("{}/s", p.bytes(total as u64)))
                }
                _ => (&self.net[0], self.net[0].most().max(16e3), p.rate(f64::from(self.net[0].last() + self.net[1].last()))),
            };
            graph::draw(ui, Rect::new(r.x + 6, r.y + 6, 56, r.h - 12), &[(history, colors(i))], top);
            ui.text_at(Rect::new(r.x + 70, r.y + r.h / 2 - 21, r.w - 72, 20), name, Face::Bold, theme::FONT, theme::TEXT);
            let now = ui.fonts.fit(&now, Face::Regular, theme::FONT_SMALL, r.w - 72);
            let ink = if i == self.view { theme::TEXT } else { theme::DIM };
            ui.text_at(Rect::new(r.x + 70, r.y + r.h / 2 + 1, r.w - 72, 20), &now, Face::Regular, theme::FONT_SMALL, ink);
        }
    }

    /// Named values in as many columns as fit.
    fn facts(&self, ui: &mut Ui, r: Rect, facts: &[(&str, String)]) {
        let columns = (r.w / 170).clamp(1, 4);
        let wide = r.w / columns;
        for (i, (name, value)) in facts.iter().enumerate() {
            let i = i as i32;
            let at = Rect::new(r.x + (i % columns) * wide, r.y + (i / columns) * 42, wide - 8, 42);
            if at.bottom() > r.bottom() {
                break;
            }
            ui.text_at(Rect::new(at.x, at.y, at.w, 18), name, Face::Regular, theme::FONT_SMALL, theme::DIM);
            let value = ui.fonts.fit(value, Face::Bold, theme::FONT, at.w);
            ui.text_at(Rect::new(at.x, at.y + 18, at.w, 20), &value, Face::Bold, theme::FONT, theme::TEXT);
        }
    }

    fn headline(&self, ui: &mut Ui, r: Rect, title: &str, what: &str) {
        ui.text_at(Rect::new(r.x, r.y, r.w, 28), title, Face::Bold, theme::FONT_HEADING, theme::TEXT);
        let what = ui.fonts.fit(what, Face::Regular, theme::FONT_SMALL, r.w - 180);
        ui.text_right(Rect::new(r.x + 160, r.y, r.w - 160, 28), &what, Face::Regular, theme::FONT_SMALL, theme::DIM);
    }

    fn processor(&mut self, ui: &mut Ui, r: Rect) {
        let text = &self.last.cpustat;
        let p = &self.prefs;
        self.headline(ui, r, "Processor", stats::value(text, "brand").unwrap_or(""));
        let graph_area = Rect::new(r.x, r.y + 66, r.w, (r.h * 2 / 5).max(120));
        if ui.button_at(Rect::new(r.x, r.y + 32, 90, 28), None, "Overall", if self.per_processor { Look::Flat } else { Look::Chosen }) {
            self.per_processor = false;
            ui.repaint();
        }
        if ui.button_at(Rect::new(r.x + 96, r.y + 32, 130, 28), None, "Each processor", if self.per_processor { Look::Chosen } else { Look::Flat }) {
            self.per_processor = true;
            ui.repaint();
        }
        if self.per_processor && !self.each_cpu.is_empty() {
            let count = self.each_cpu.len() as i32;
            let columns = if count > 8 { 4 } else { 2.min(count) };
            let rows = (count + columns - 1) / columns;
            let (w, h) = (graph_area.w / columns, graph_area.h / rows);
            for (i, history) in self.each_cpu.iter().enumerate() {
                let i = i as i32;
                let cell = Rect::new(graph_area.x + (i % columns) * w, graph_area.y + (i / columns) * h, w - 6, h - 6);
                graph::draw(ui, cell, &[(history, colors(0))], 1.0);
                let now = self.last.processors.get(i as usize).copied().unwrap_or_default();
                let mut label = format!("CPU {i}  {:.0} %", history.last() * 100.0);
                if let Some(mhz) = now.mhz {
                    label = format!("{label}  {}", p.frequency(mhz));
                }
                if let Some(t) = now.temp_c {
                    label = format!("{label}  {}", p.temperature(t));
                }
                let label = ui.fonts.fit(&label, Face::Regular, theme::FONT_SMALL, cell.w - 12);
                graph::caption(ui, cell, &label);
            }
        } else {
            graph::draw(ui, graph_area, &[(&self.total_cpu, colors(0))], 1.0);
            graph::caption(ui, graph_area, "Use of all processors, last minute");
        }

        let number = |k| stats::number(text, k);
        let speeds: Vec<u32> = self.last.processors.iter().filter_map(|c| c.mhz).collect();
        let speed = (!speeds.is_empty()).then(|| speeds.iter().sum::<u32>() / speeds.len() as u32);
        let unknown = || "—".to_string();
        let mhz = |k| number(k).filter(|&v| v > 0).map_or_else(unknown, |v| p.frequency(v as u32));
        let kib = |k| number(k).filter(|&v| v > 0).map_or_else(unknown, |v| p.bytes(v * 1024));
        let watts = |w: Option<f64>| w.map_or_else(unknown, |w| format!("{w:.1} W"));
        let threads: u32 = self.last.processes.iter().map(|x| x.threads).sum();
        let uptime = read("/sys/uptime").split(['.', '\n']).next().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let mut facts = vec![
            ("Use", format!("{:.0} %", self.total_cpu.last() * 100.0)),
            ("Speed now", speed.map_or_else(unknown, |v| p.frequency(v))),
            ("Temperature", number("package_temp_c").map_or_else(unknown, |t| p.temperature(t as u32))),
            ("Power", watts(self.watts[0])),
            ("Base speed", mhz("base_mhz")),
            ("Highest speed", mhz("max_mhz")),
            ("Cores", number("cores").map_or_else(unknown, |v| v.to_string())),
            ("Logical processors", number("cpus").map_or_else(unknown, |v| v.to_string())),
            ("Processes", self.last.processes.len().to_string()),
            ("Threads", threads.to_string()),
            ("Running for", duration(uptime)),
            ("Slowed for heat", stats::value(text, "throttling").map_or_else(unknown, |v| if v == "1" { "Yes" } else { "No" }.to_string())),
            ("L1 data cache", kib("l1d_kib")),
            ("L2 cache", kib("l2_kib")),
            ("L3 cache", kib("l3_kib")),
            ("Cores' power", watts(self.watts[1])),
        ];
        if self.watts[3].is_some() {
            facts.push(("Memory's power", watts(self.watts[3])));
        }
        let below = Rect::new(r.x, graph_area.bottom() + 14, r.w, r.bottom() - graph_area.bottom() - 14);
        self.facts(ui, below, &facts);
        let columns = (below.w / 170).clamp(1, 4);
        let y = below.y + (facts.len() as i32 + columns - 1) / columns * 42 + 4;
        if let Some(features) = stats::value(text, "features").filter(|_| y + 20 <= r.bottom()) {
            let features = ui.fonts.fit(&format!("Features: {features}"), Face::Regular, theme::FONT_SMALL, r.w);
            ui.text_at(Rect::new(r.x, y, r.w, 20), &features, Face::Regular, theme::FONT_SMALL, theme::DIM);
        }
    }

    fn memory_view(&mut self, ui: &mut Ui, r: Rect) {
        let p = &self.prefs;
        let mem = &self.last.mem;
        let (used, total) = memory_use(mem);
        self.headline(ui, r, "Memory", &format!("{} installed", p.bytes(total * 1024)));
        let graph_area = Rect::new(r.x, r.y + 36, r.w, (r.h / 2).max(120));
        graph::draw(ui, graph_area, &[(&self.memory, colors(1))], 1.0);
        graph::caption(ui, graph_area, "Memory in use, last minute");
        ui.meter_at(Rect::new(r.x, graph_area.bottom() + 10, r.w, 22), used as f32 / total.max(1) as f32, &format!("{} of {} in use", p.bytes(used * 1024), p.bytes(total * 1024)), colors(1));
        let get = |k| p.bytes(stats::number(mem, k).unwrap_or(0) * 1024);
        let facts = [
            ("In use", p.bytes(used * 1024)),
            ("Free", get("free_kib")),
            ("Cached files", get("page_cache_kib")),
            ("Cached disk blocks", get("block_cache_kib")),
            ("Waiting to be written", get("block_cache_dirty_kib")),
            ("Temporary files", get("tmpfs_kib")),
            ("Kernel heap", get("heap_used_kib")),
            ("Kernel objects", get("slab_kib")),
            ("Ended for lack of memory", stats::number(mem, "oom_kills").unwrap_or(0).to_string()),
        ];
        self.facts(ui, Rect::new(r.x, graph_area.bottom() + 46, r.w, r.bottom() - graph_area.bottom() - 46), &facts);
    }

    fn graphics(&mut self, ui: &mut Ui, r: Rect) {
        let p = &self.prefs;
        let text = &self.last.gpustat;
        let backend = stats::value(text, "backend").unwrap_or("none");
        let pci = stats::value(text, "pci").unwrap_or("");
        self.headline(ui, r, "Graphics", &if pci.is_empty() { backend.to_string() } else { format!("{backend}  ({pci})") });
        let accelerated = self.last.gpu_busy_ns.is_some();
        let graph_area = Rect::new(r.x, r.y + 36, r.w, (r.h * 2 / 5).max(120));
        let mut below = graph_area.bottom() + 10;
        if accelerated {
            graph::draw(ui, graph_area, &[(&self.gpu, colors(2))], 1.0);
            graph::caption(ui, graph_area, "Time the graphics engine was busy, last minute");
            let most = stats::number(text, "max_mhz").unwrap_or(0) as f32;
            if !self.gpu_clock.0.is_empty() {
                let clock = Rect::new(r.x, below, r.w, 70);
                graph::draw(ui, clock, &[(&self.gpu_clock, colors(3))], most.max(self.gpu_clock.most()));
                graph::caption(ui, clock, "Clock speed");
                below = clock.bottom() + 10;
            }
        } else {
            ui.canvas.rounded(graph_area, 6, theme::WELL);
            for (i, line) in ["This screen is drawn by the processor:", "there is no graphics engine to measure."].iter().enumerate() {
                let w = ui.fonts.width(line, Face::Regular, theme::FONT).min(graph_area.w);
                let at = Rect::new(graph_area.x + (graph_area.w - w) / 2, graph_area.y + graph_area.h / 2 - 22 + i as i32 * 22, w + 1, 22);
                ui.text_at(at, line, Face::Regular, theme::FONT, theme::DIM);
            }
        }
        let number = |k| stats::number(text, k).filter(|&v| v > 0);
        let unknown = || "—".to_string();
        let mhz = |k| number(k).map_or_else(unknown, |v| p.frequency(v as u32));
        let mut facts = vec![("Resolution", stats::value(text, "screen").unwrap_or("—").to_string())];
        if accelerated {
            facts.extend([
                ("Use", format!("{:.0} %", self.gpu.last() * 100.0)),
                ("Speed now", mhz("freq_mhz")),
                ("Speed asked for", mhz("request_mhz")),
                ("Lowest speed", mhz("min_mhz")),
                ("Highest speed", mhz("max_mhz")),
                ("Power", self.watts[2].map_or_else(unknown, |w| format!("{w:.1} W"))),
                ("Frames shown", format!("{:.0} a second", self.presents_per_second)),
                ("Screen refresh", if self.refresh_hz > 0.5 { format!("{:.0} Hz", self.refresh_hz) } else { unknown() }),
                ("Work sent", format!("{} batches", stats::number(text, "batches").unwrap_or(0))),
            ]);
        }
        facts.push(("Pictures held", format!("{}", stats::number(text, "surfaces").unwrap_or(0))));
        facts.push(("Their memory", p.bytes(stats::number(text, "surface_kib").unwrap_or(0) * 1024)));
        self.facts(ui, Rect::new(r.x, below + 4, r.w, r.bottom() - below - 4), &facts);
    }

    /// Two rates on one graph, with the totals.
    fn traffic(&self, ui: &mut Ui, r: Rect, view: usize, histories: &[History; 2], names: [&str; 2], least: f32, rate: &dyn Fn(f32) -> String) -> Rect {
        let graph_area = Rect::new(r.x, r.y + 36, r.w, (r.h / 2).max(120));
        let top = histories[0].most().max(histories[1].most()).max(least);
        let second = rgb(0xF0, 0x7A, 0x9E);
        graph::draw(ui, graph_area, &[(&histories[0], colors(view)), (&histories[1], second)], top);
        graph::caption(ui, graph_area, &format!("Top of the graph: {}", rate(top)));
        for (i, color) in [colors(view), second].into_iter().enumerate() {
            let x = r.x + i as i32 * (r.w / 2);
            ui.canvas.circle((x + 6) as f32, (graph_area.bottom() + 18) as f32, 5.0, color);
            ui.text_at(Rect::new(x + 18, graph_area.bottom() + 8, r.w / 2 - 20, 20), &format!("{}: {}", names[i], rate(histories[i].last())), Face::Bold, theme::FONT, theme::TEXT);
        }
        Rect::new(r.x, graph_area.bottom() + 40, r.w, (r.bottom() - graph_area.bottom() - 40).max(0))
    }

    fn disk_view(&mut self, ui: &mut Ui, r: Rect) {
        let p = &self.prefs;
        self.headline(ui, r, "Disk", "Root volume and other disks");
        let below = self.traffic(ui, r, 3, &self.disk, ["Read", "Written"], 64e3, &|v| format!("{}/s", p.bytes(v as u64)));
        let mut facts = vec![("Read since start", p.bytes(self.last.io[2])), ("Written since start", p.bytes(self.last.io[3]))];
        if let Some((free, total)) = disk_space() {
            facts.extend([("Size", p.bytes(total)), ("Free", p.bytes(free)), ("Used", format!("{:.0} %", (total - free) as f64 * 100.0 / total.max(1) as f64))]);
        }
        self.facts(ui, below, &facts);
    }

    fn network_view(&mut self, ui: &mut Ui, r: Rect) {
        let p = &self.prefs;
        let net = &self.last.net;
        let wifi = stats::value(net, "using").is_some();
        self.headline(ui, r, "Network", if wifi { "Wi-Fi" } else { "Ethernet" });
        let below = self.traffic(ui, r, 4, &self.net, ["Received", "Sent"], 16e3, &|v| p.rate(f64::from(v)));
        let link = stats::value(net, "link").unwrap_or("down");
        let speed = link.strip_prefix("up ").and_then(|s| s.split(' ').next()).map_or_else(|| "Not connected".to_string(), |s| format!("{s} Mbit/s"));
        let facts = [
            ("Link", speed),
            ("Address", stats::value(net, "ipv4").unwrap_or("none").to_string()),
            ("Gateway", stats::value(net, "gateway").unwrap_or("none").to_string()),
            ("Received since start", p.bytes(self.last.io[0])),
            ("Sent since start", p.bytes(self.last.io[1])),
        ];
        self.facts(ui, below, &facts);
    }

    fn units_dialog(&mut self, ui: &mut Ui) {
        let body = ui.dialog("Units", 320, 270);
        let mut changed = false;
        let mut y = body.y;
        let p = &mut self.prefs;
        for (title, names, value) in [
            ("Temperature", ["Celsius", "Fahrenheit"], &mut p.fahrenheit),
            ("Sizes", ["1024 (GiB)", "1000 (GB)"], &mut p.decimal_sizes),
            ("Clock speeds", ["GHz", "MHz"], &mut p.mhz),
            ("Network speeds", ["Bytes", "Bits"], &mut p.net_bits),
        ] {
            ui.text_at(Rect::new(body.x, y, 130, 30), title, Face::Regular, theme::FONT, theme::TEXT);
            let w = (body.w - 130) / 2;
            for (i, name) in names.iter().enumerate() {
                let on = usize::from(*value) == i;
                if ui.button_at(Rect::new(body.x + 130 + i as i32 * w, y, w - 4, 30), None, name, if on { Look::Chosen } else { Look::Normal }) {
                    *value = i == 1;
                    changed = true;
                }
            }
            y += 40;
        }
        if changed {
            match self.prefs.save() {
                Ok(()) => ui.prefs_changed(),
                Err(e) => self.message = format!("Cannot save the settings: {e}"),
            }
        }
        let done = ui.button_at(Rect::new(body.right() - 100, body.bottom() - 30, 100, 30), None, "Done", Look::Primary);
        if done || gui::keys::parse(&ui.input.keys).contains(&Key::Escape) {
            self.units = false;
            ui.repaint();
        }
    }

    fn confirm_dialog(&mut self, ui: &mut Ui) {
        let Some((pid, name, sig)) = self.confirm.clone() else { return };
        let keys = gui::keys::parse(&ui.input.keys);
        let title = if sig == KILL { "Kill process" } else { "End task" };
        let body = ui.dialog(title, 400, 100);
        let question = ui.fonts.fit(&format!("{title}: {name} (process {pid})?"), Face::Bold, theme::FONT, body.w);
        ui.text_at(Rect::new(body.x, body.y, body.w, 22), &question, Face::Bold, theme::FONT, theme::TEXT);
        // The session and the system depend on these.
        let vital = pid == 1 || matches!(name.as_str(), "serviced" | "startgui" | "guiserver");
        let warning = if vital { "The system or this desktop will not work without it." } else { "Unsaved work in it is lost." };
        ui.text_at(Rect::new(body.x, body.y + 24, body.w, 22), warning, Face::Regular, theme::FONT_SMALL, if vital { theme::BAD } else { theme::DIM });
        let y = body.bottom() - 30;
        let yes = ui.button_at(Rect::new(body.right() - 100, y, 100, 30), None, if sig == KILL { "Kill" } else { "End" }, Look::Danger);
        let no = ui.button_at(Rect::new(body.right() - 208, y, 100, 30), None, "Cancel", Look::Normal);
        if yes || keys.contains(&Key::Enter) {
            self.message = signal(pid, sig).err().map_or_else(String::new, |e| format!("Cannot end {name}: {e}"));
            // Have a look at once.
            self.at = self.at.map(|t| t.checked_sub(Duration::from_secs(1)).unwrap_or(t));
        }
        if yes || no || keys.iter().any(|k| matches!(k, Key::Enter | Key::Escape)) {
            self.confirm = None;
            ui.repaint();
        }
    }
}

impl App for Monitor {
    fn refresh(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.prefs = prefs::current();
        // Other events draw too: sample once a second.
        if self.at.is_none_or(|t| t.elapsed() >= Duration::from_millis(950)) {
            self.sample();
        }
        let bounds = ui.canvas.bounds();
        let modal = self.units || self.confirm.is_some();
        if modal || self.menu.is_some() {
            ui.shield_all();
        }
        if ui.tabs_at(Rect::new(0, 0, bounds.w, TABS), &["Processes", "Performance"], &mut self.tab) {
            ui.release_keyboard();
            ui.repaint();
        }
        if ui.button_at(Rect::new(bounds.w - 86, 5, 78, 30), Some(Icon::Gear), "Units", Look::Flat) {
            self.units = true;
            ui.repaint();
        }
        let area = Rect::new(0, TABS, bounds.w, bounds.h - TABS);
        if self.tab == 0 {
            self.processes(ui, area);
        } else {
            self.side(ui, Rect::new(0, TABS, SIDE, area.h));
            let r = Rect::new(SIDE + 16, TABS + 12, bounds.w - SIDE - 30, area.h - 22);
            match self.view {
                0 => self.processor(ui, r),
                1 => self.memory_view(ui, r),
                2 => self.graphics(ui, r),
                3 => self.disk_view(ui, r),
                _ => self.network_view(ui, r),
            }
        }
        if let Some(menu) = self.menu.take() {
            match ui.menu(&menu) {
                MenuEvent::Open => self.menu = Some(menu),
                MenuEvent::Closed => {}
                MenuEvent::Picked(0) => self.end(TERM),
                MenuEvent::Picked(1) => self.end(KILL),
                MenuEvent::Picked(_) => {
                    if let Some(pid) = self.selected {
                        ui.copy(pid.to_string());
                    }
                }
            }
        }
        // A box opened just now is drawn from the next frame.
        if modal {
            if self.units {
                self.units_dialog(ui);
            } else {
                self.confirm_dialog(ui);
            }
        } else if self.units || self.confirm.is_some() {
            ui.repaint();
        }
    }
}

fn main() {
    let tab = match std::env::args().nth(1).as_deref() {
        Some("performance") => 1,
        _ => 0,
    };
    prefs::reload();
    let window = Window::new("Task Manager", 760, 560).icon(Icon::Monitor);
    if let Err(e) = gui::run(window, Monitor::new(tab)) {
        eprintln!("gmon: {e}");
        std::process::exit(1);
    }
}
