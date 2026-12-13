//! `gdemo`: the toolkit's widgets and some things that move.

use gui::theme;
use gui::{App, Ui, Window, rgb, rgba};
use std::time::Instant;

struct Ball {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    color: u32,
}

struct Demo {
    clicks: u32,
    animate: bool,
    speed: f32,
    name: String,
    greeting: String,
    balls: Vec<Ball>,
    phase: f32,
    last: Instant,
    /// Frames since `counted`, and the rate that was.
    frames: u32,
    counted: Instant,
    rate: f32,
}

impl Demo {
    fn new() -> Demo {
        let colors = [rgb(0x6C, 0x9B, 0xFF), rgb(0xF0, 0x6B, 0xA8), rgb(0x5F, 0xD3, 0x8D), rgb(0xF2, 0xC1, 0x4E), rgb(0xB9, 0x8C, 0xFF)];
        let balls = colors
            .into_iter()
            .enumerate()
            .map(|(i, color)| {
                let t = i as f32;
                Ball { x: 40.0 + 60.0 * t, y: 30.0 + 17.0 * t, vx: 90.0 + 23.0 * t, vy: 70.0 + 31.0 * (4.0 - t), color }
            })
            .collect();
        Demo {
            clicks: 0,
            animate: true,
            speed: 0.4,
            name: String::new(),
            greeting: String::new(),
            balls,
            phase: 0.0,
            last: Instant::now(),
            frames: 0,
            counted: Instant::now(),
            rate: 0.0,
        }
    }

    fn step(&mut self, w: f32, h: f32) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f32().min(0.05);
        self.last = now;
        self.frames += 1;
        let span = now.duration_since(self.counted).as_secs_f32();
        if span >= 1.0 {
            self.rate = self.frames as f32 / span;
            (self.frames, self.counted) = (0, now);
        }
        if !self.animate {
            return;
        }
        let dt = elapsed * (0.2 + 2.5 * self.speed);
        self.phase = (self.phase + dt * 0.25).fract();
        for b in &mut self.balls {
            b.x += b.vx * dt;
            b.y += b.vy * dt;
            for (at, v, max) in [(&mut b.x, &mut b.vx, w), (&mut b.y, &mut b.vy, h)] {
                if *at < 11.0 {
                    (*at, *v) = (11.0, v.abs());
                } else if *at > max - 11.0 {
                    (*at, *v) = ((max - 11.0).max(11.0), -v.abs());
                }
            }
        }
    }
}

impl App for Demo {
    fn animating(&self) -> bool {
        self.animate
    }

    fn ui(&mut self, ui: &mut Ui) {
        ui.heading("Widgets");
        ui.dim("Drawn by this program, put on the screen by the GPU");
        ui.space(4);
        let mut reset = false;
        ui.row(|ui| {
            if ui.button("Click me") {
                self.clicks += 1;
            }
            reset = ui.button("Reset");
            let times = if self.clicks == 1 { "time" } else { "times" };
            ui.space(8);
            ui.label(&format!("clicked {} {times}", self.clicks));
        });
        if reset {
            self.clicks = 0;
        }
        let entered = ui.text_field(&mut self.name, "Type your name and press Enter");
        if entered {
            self.greeting = if self.name.is_empty() { String::new() } else { format!("Hello, {}!", self.name) };
        }
        if !self.greeting.is_empty() {
            ui.colored(&self.greeting, theme::GOOD);
        }
        ui.row(|ui| {
            ui.checkbox("Animate", &mut self.animate);
            ui.space(16);
            ui.label("Speed");
            ui.slider(&mut self.speed);
        });
        let rate = if self.animate { format!("{:.0} frames a second", self.rate) } else { "paused".to_string() };
        ui.progress(self.phase, &rate, theme::accent());

        let (w, h) = (ui.available_width(), ui.available_height().max(60));
        let (area, hovered) = ui.area(w, h);
        self.step(area.w as f32, area.h as f32);
        ui.canvas.gradient(area, theme::RADIUS, rgb(0x12, 0x15, 0x22), rgb(0x1B, 0x17, 0x2E));
        ui.canvas.outline(area, theme::RADIUS, theme::BORDER);
        let (px, py) = (ui.input.x, ui.input.y);
        ui.canvas.clipped(area.inflate(-1), |c| {
            let center = |b: &Ball| (area.x as f32 + b.x, area.y as f32 + b.y);
            // Lines between balls that are near each other.
            for (i, a) in self.balls.iter().enumerate() {
                for b in &self.balls[i + 1..] {
                    let near = 1.0 - ((a.x - b.x).hypot(a.y - b.y) / 200.0).min(1.0);
                    if near > 0.0 {
                        c.line(center(a), center(b), 1.5, rgba(200, 210, 255, (near * 150.0) as u8));
                    }
                }
                if hovered {
                    c.line(center(a), (px as f32, py as f32), 1.0, rgba(255, 255, 255, 40));
                }
            }
            for b in &self.balls {
                let (x, y) = center(b);
                c.circle(x, y, 17.0, gui::canvas::fade(b.color, 45));
                c.circle(x, y, 10.0, b.color);
                c.circle(x - 3.0, y - 3.0, 3.0, rgba(255, 255, 255, 150));
            }
        });
    }
}

fn main() {
    let window = Window::new("Widgets", 520, 560).icon(gui::Icon::Widgets);
    if let Err(e) = gui::run(window, Demo::new()) {
        eprintln!("gdemo: {e}");
        std::process::exit(1);
    }
}
