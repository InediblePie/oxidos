//! The window around the screen: a pseudo-terminal, a thread that reads it, and drawing.

use crate::vt::{Color, Screen, Style, palette};
use gui::theme;
use gui::{App, Face, Key, Rect, Ui, Waker, Window, rgb};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::rustos::io::openpty;
use std::os::rustos::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, sync_channel};

const PAD: i32 = 6;
const BACKGROUND: u32 = rgb(0x11, 0x13, 0x1C);
const WHEEL_LINES: i32 = 3;

struct Terminal {
    screen: Screen,
    master: File,
    child: Child,
    output: Receiver<Vec<u8>>,
    /// Handed to the reader thread once the window exists.
    reader: Option<Box<dyn FnOnce(Waker) + Send>>,
    /// Lines scrolled back.
    back: usize,
    title: Option<String>,
    done: bool,
}

fn rgb_of(color: Color, default: u32) -> u32 {
    match color {
        Color::Default => default,
        Color::Index(i) => {
            let (r, g, b) = palette(i);
            rgb(r, g, b)
        }
        Color::Rgb(r, g, b) => rgb(r, g, b),
    }
}

/// The colours a cell is drawn in: (ink, paper).
fn colors(style: Style) -> (u32, u32) {
    let mut fg = style.fg;
    // Bold brightens the eight basic colours, as terminals have always done.
    if style.bold
        && let Color::Index(i @ 0..8) = fg
    {
        fg = Color::Index(i + 8);
    }
    let mut ink = rgb_of(fg, theme::TEXT);
    let mut paper = rgb_of(style.bg, BACKGROUND);
    if style.inverse {
        std::mem::swap(&mut ink, &mut paper);
    }
    if style.dim {
        ink = gui::canvas::mix(ink, paper, 100);
    }
    (ink, paper)
}

impl Terminal {
    fn write(&mut self, bytes: &[u8]) {
        if self.master.write_all(bytes).is_err() {
            self.done = true;
        }
    }
}

impl App for Terminal {
    fn started(&mut self, waker: Waker) {
        if let Some(read) = self.reader.take() {
            std::thread::spawn(move || read(waker));
        }
    }

    fn woken(&mut self) -> bool {
        let mut any = false;
        for chunk in self.output.try_iter().take(64) {
            // An empty chunk: the terminal is closed.
            self.done |= chunk.is_empty();
            self.screen.feed(&chunk);
            any = true;
        }
        let replies = std::mem::take(&mut self.screen.replies);
        if !replies.is_empty() {
            self.write(&replies);
        }
        if let Some(t) = self.screen.take_title() {
            self.title = Some(if t.is_empty() { "Terminal".to_string() } else { t });
        }
        any
    }

    fn title(&mut self) -> Option<String> {
        self.title.take()
    }

    fn running(&self) -> bool {
        !self.done
    }

    fn ui(&mut self, ui: &mut Ui) {
        let bounds = ui.canvas.bounds();
        let (cw, ch) = (ui.fonts.cell_width(Face::Mono, theme::MONO), ui.fonts.line_height(Face::Mono, theme::MONO));
        let (cols, rows) = (((bounds.w - 2 * PAD) / cw).max(2) as usize, ((bounds.h - 2 * PAD) / ch).max(2) as usize);
        if (cols, rows) != self.screen.size() {
            self.screen.resize(cols, rows);
            let _ = std::os::rustos::tty::set_window_size(&self.master, cols as u16, rows as u16);
        }

        if ui.input.scroll != 0 {
            let back = self.back as i32 - ui.input.scroll * WHEEL_LINES;
            self.back = back.clamp(0, self.screen.history_len() as i32) as usize;
        }
        if !ui.input.keys.is_empty() {
            let mut keys = ui.input.keys.clone();
            // Shift is not known to terminals here: Page Up and Down scroll the history while
            // it is in view.
            if self.back > 0 {
                for key in gui::keys::parse(&keys) {
                    match key {
                        Key::PageUp => self.back = (self.back + rows / 2).min(self.screen.history_len()),
                        Key::PageDown => self.back = self.back.saturating_sub(rows / 2),
                        _ => self.back = 0,
                    }
                }
                if self.back > 0 {
                    keys.clear();
                }
            }
            self.write(&keys);
        }

        ui.canvas.fill(bounds, BACKGROUND);
        let (cx, cy) = self.screen.cursor();
        for y in 0..rows {
            let line = self.screen.view(y, self.back);
            let top = PAD + y as i32 * ch;
            for (x, cell) in line.iter().enumerate().take(cols) {
                let left = PAD + x as i32 * cw;
                let (mut ink, mut paper) = colors(cell.style);
                let at_cursor = self.screen.cursor_visible && self.back == 0 && (x, y) == (cx, cy);
                if at_cursor && ui.input.focused {
                    (ink, paper) = (BACKGROUND, theme::accent());
                }
                if paper != BACKGROUND {
                    ui.canvas.fill(Rect::new(left, top, cw, ch), paper);
                }
                if at_cursor && !ui.input.focused {
                    ui.canvas.outline(Rect::new(left, top, cw, ch), 0, theme::accent());
                }
                if cell.style.underline {
                    ui.canvas.fill(Rect::new(left, top + ch - 2, cw, 1), ink);
                }
                if cell.c != ' ' {
                    let face = if cell.style.bold { Face::MonoBold } else { Face::Mono };
                    ui.fonts.draw_cell(&mut ui.canvas, left, top, cell.c, face, theme::MONO, ink);
                }
            }
        }
        if self.back > 0 {
            let history = self.screen.history_len().max(1) as i32;
            let h = bounds.h * rows as i32 / (history + rows as i32);
            let at = (bounds.h - h) * (history - self.back as i32) / history;
            ui.canvas.rounded(Rect::new(bounds.w - 6, at, 4, h.max(16)), 2, theme::DIM);
        }
    }
}

pub fn run(args: Vec<String>) -> io::Result<()> {
    let (program, rest) = match args.split_first() {
        Some((e, rest)) if e == "-e" => rest.split_first().ok_or_else(|| io::Error::other("-e needs a program"))?,
        Some(_) => return Err(io::Error::other("usage: gterm [-e PROGRAM ARGS...]")),
        None => (&std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()), [].as_slice()),
    };
    let (master, slave) = openpty()?;
    std::os::rustos::tty::set_window_size(&master, 80, 24)?;
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
    let child = Command::new(program)
        .args(rest)
        .env("TERM", "xterm")
        .env("HOME", &home)
        .env_remove("GTERM_DIR")
        // Whoever started the terminal may want it somewhere else ("Terminal here").
        .current_dir({
            let wanted = std::env::var("GTERM_DIR").unwrap_or_else(|_| home.clone());
            if std::path::Path::new(&wanted).is_dir() { wanted } else { "/".to_string() }
        })
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .process_group(0)
        .foreground()
        .spawn()?;

    // The channel is bounded: a program that prints faster than it is drawn waits.
    let (tx, output) = sync_channel::<Vec<u8>>(32);
    let mut from = master.try_clone()?;
    let reader = move |waker: Waker| {
        let mut buf = [0u8; 4096];
        loop {
            let n = from.read(&mut buf).unwrap_or(0);
            if tx.send(buf[..n].to_vec()).is_err() || !waker.wake() || n == 0 {
                break;
            }
        }
    };
    let terminal = Terminal {
        screen: Screen::new(80, 24),
        master,
        child,
        output,
        reader: Some(Box::new(reader)),
        back: 0,
        title: None,
        done: false,
    };
    let mut window = Window::new("Terminal", 740, 460).icon(gui::Icon::Terminal);
    window.resizable = true;
    gui::run(window, terminal)
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
