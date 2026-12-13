//! Graphs of the last minute.

use gui::canvas::fade;
use gui::{Face, Rect, Ui, theme};
use std::collections::VecDeque;

pub const SAMPLES: usize = 60;

/// The last [`SAMPLES`] readings of something.
#[derive(Clone, Default)]
pub struct History(pub VecDeque<f32>);

impl History {
    pub fn push(&mut self, v: f32) {
        self.0.push_back(v);
        if self.0.len() > SAMPLES {
            self.0.pop_front();
        }
    }

    pub fn last(&self) -> f32 {
        self.0.back().copied().unwrap_or(0.0)
    }

    pub fn most(&self) -> f32 {
        self.0.iter().copied().fold(0.0, f32::max)
    }
}

/// Lines from 0 at the bottom to `top`, newest at the right. The first series is filled under.
pub fn draw(ui: &mut Ui, r: Rect, series: &[(&History, u32)], top: f32) {
    ui.canvas.rounded(r, 6, theme::WELL);
    // Quarter lines.
    for i in 1..4 {
        ui.canvas.fill(Rect::new(r.x + 2, r.y + r.h * i / 4, r.w - 4, 1), fade(theme::BORDER, 110));
    }
    let top = top.max(f32::EPSILON);
    for (n, &(history, color)) in series.iter().enumerate() {
        let missing = SAMPLES - history.0.len();
        let point = |i: usize, v: f32| {
            let x = r.x as f32 + 2.0 + (i + missing) as f32 * (r.w - 4) as f32 / (SAMPLES - 1) as f32;
            let y = (r.bottom() - 2) as f32 - (v / top).clamp(0.0, 1.0) * (r.h - 4) as f32;
            (x, y)
        };
        for i in 1..history.0.len() {
            let (a, b) = (point(i - 1, history.0[i - 1]), point(i, history.0[i]));
            if n == 0 {
                // The area under the line, a column at a time.
                for x in a.0 as i32..b.0 as i32 {
                    let y = a.1 + (b.1 - a.1) * (x as f32 - a.0) / (b.0 - a.0).max(1.0);
                    ui.canvas.fill(Rect::new(x, y as i32, 1, r.bottom() - 2 - y as i32), fade(color, 45));
                }
            }
            ui.canvas.line(a, b, 1.6, color);
        }
    }
    ui.canvas.outline(r, 6, theme::BORDER);
}

/// A small caption in the graph's upper corner.
pub fn caption(ui: &mut Ui, r: Rect, text: &str) {
    ui.text_at(Rect::new(r.x + 6, r.y + 2, r.w - 12, 18), text, Face::Regular, theme::FONT_SMALL, theme::DIM);
}
