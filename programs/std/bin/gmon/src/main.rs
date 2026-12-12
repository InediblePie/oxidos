//! `gmon`: memory, processes and the graphics backend, refreshed every second.

use gui::theme;
use gui::{App, Face, Rect, Ui, Window, rgb};
use std::collections::VecDeque;
use std::time::Duration;

const SAMPLES: usize = 60;

#[derive(Default)]
struct Monitor {
    /// Used memory in KiB, oldest first.
    history: VecDeque<u64>,
    total: u64,
    used: u64,
    processes: Vec<(u32, u64, String)>,
    uptime: u64,
    cpu: String,
    cpus: String,
    graphics: String,
    sampled: Option<std::time::Instant>,
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix([' ', ':'])).unwrap_or("").trim()
}

impl Monitor {
    fn sample(&mut self) {
        let mem = read("/sys/mem");
        let get = |k| field(&mem, k).parse::<u64>().unwrap_or(0);
        self.total = get("total_kib");
        let spare = get("free_kib") + get("page_cache_kib") + get("block_cache_kib");
        self.used = self.total.saturating_sub(spare);
        self.history.push_back(self.used);
        if self.history.len() > SAMPLES {
            self.history.pop_front();
        }
        self.processes = read("/sys/memprocs")
            .lines()
            .skip(1)
            .filter_map(|l| {
                let mut f = l.splitn(4, ' ');
                let pid = f.next()?.parse().ok()?;
                let rss = f.next()?.parse().ok()?;
                f.next()?;
                Some((pid, rss, f.next()?.to_string()))
            })
            .collect();
        self.processes.sort_by_key(|p| std::cmp::Reverse(p.1));
        self.uptime = read("/sys/uptime").trim().split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let cpu = read("/sys/cpu");
        self.cpu = field(&cpu, "brand").to_string();
        self.cpus = field(&cpu, "cpus_online").to_string();
        let gpu = read("/sys/gpu");
        // "backend: NAME caps 0xN": no capabilities means the CPU does all the work.
        let backend = field(&gpu, "backend");
        self.graphics = match backend.split_once(" caps ") {
            Some((name, "0x0")) => format!("{name} (drawn by the CPU)"),
            Some((name, _)) => format!("{name} (accelerated)"),
            None => backend.to_string(),
        };
        self.sampled = Some(std::time::Instant::now());
    }
}

fn size(kib: u64) -> String {
    if kib >= 1 << 20 { format!("{:.1} GiB", kib as f64 / (1 << 20) as f64) } else { format!("{} MiB", kib >> 10) }
}

impl App for Monitor {
    fn refresh(&self) -> Option<Duration> {
        Some(Duration::from_secs(1))
    }

    fn ui(&mut self, ui: &mut Ui) {
        // Other events draw too: sample once a second.
        if self.sampled.is_none_or(|t| t.elapsed() >= Duration::from_millis(900)) {
            self.sample();
        }
        ui.heading("System");
        if !self.cpu.is_empty() {
            ui.label(&ui.fonts.fit(&self.cpu, Face::Regular, theme::FONT, ui.available_width()));
        }
        let up = self.uptime;
        ui.dim(&format!("{} CPUs, up {}:{:02}:{:02}", self.cpus, up / 3600, up / 60 % 60, up % 60));
        if !self.graphics.is_empty() {
            ui.dim(&ui.fonts.fit(&format!("Graphics: {}", self.graphics), Face::Regular, theme::FONT_SMALL, ui.available_width()));
        }

        let fraction = self.used as f32 / self.total.max(1) as f32;
        ui.progress(fraction, &format!("Memory {} of {}", size(self.used), size(self.total)), theme::GOOD);

        // The last minute of memory use, scaled to what was seen so that changes show.
        let (graph, _) = ui.area(ui.available_width(), 40);
        ui.canvas.rounded(graph, 6, theme::SURFACE);
        let (low, high) = (self.history.iter().copied().min().unwrap_or(0), self.history.iter().copied().max().unwrap_or(1));
        let span = (high - low).max(4096) as f32;
        let point = |i: usize, v: u64| {
            let x = graph.x as f32 + 4.0 + (i + SAMPLES - self.history.len()) as f32 * (graph.w - 8) as f32 / (SAMPLES - 1) as f32;
            let y = graph.bottom() as f32 - 8.0 - (v - low) as f32 / span * (graph.h - 16) as f32;
            (x, y)
        };
        for i in 1..self.history.len() {
            ui.canvas.line(point(i - 1, self.history[i - 1]), point(i, self.history[i]), 2.0, rgb(0x5F, 0xD3, 0x8D));
        }

        let row = ui.fonts.line_height(Face::Mono, theme::FONT_SMALL);
        let (table, _) = ui.area(ui.available_width(), ui.available_height().max(row));
        let rows = (table.h / row).max(1) as usize;
        let head = format!("{:>5} {:>8}  {}", "PID", "MEMORY", "PROCESS");
        ui.fonts.draw(&mut ui.canvas, table.x, table.y, &head, Face::MonoBold, theme::FONT_SMALL, theme::DIM);
        for (i, (pid, rss, name)) in self.processes.iter().take(rows - 1).enumerate() {
            let y = table.y + (i as i32 + 1) * row;
            if i % 2 == 0 {
                ui.canvas.fill(Rect::new(table.x - 4, y, table.w + 8, row), theme::SURFACE);
            }
            let line = format!("{pid:>5} {:>7}K  {name}", rss);
            ui.canvas.clipped(table, |c| {
                ui.fonts.draw(c, table.x, y, &line, Face::Mono, theme::FONT_SMALL, theme::TEXT);
            });
        }
    }
}

fn main() {
    let window = Window::new("System monitor", 520, 420);
    if let Err(e) = gui::run(window, Monitor::default()) {
        eprintln!("gmon: {e}");
        std::process::exit(1);
    }
}
