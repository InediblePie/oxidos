//! The terminal: a [`Backend`] (where bytes go and keys come from) and [`Terminal`], which
//! draws frames by writing only the cells that changed.

use crate::buffer::Buffer;
use crate::geom::Rect;
use crate::widgets::{StatefulWidget, Widget};
use lineedit::Key;
use std::io;

/// What ruit needs from a terminal.
pub trait Backend {
    /// (columns, rows) right now.
    fn size(&self) -> (u16, u16);
    /// Send bytes to the screen (and flush them).
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// The next key press, blocking; `None` when the input is closed.
    fn read_key(&mut self) -> Option<Key>;
}

/// What one call of [`Terminal::draw`] paints into.
pub struct Frame<'a> {
    buffer: &'a mut Buffer,
    cursor: &'a mut Option<(u16, u16)>,
}

impl Frame<'_> {
    /// The whole screen.
    pub fn area(&self) -> Rect {
        self.buffer.area()
    }

    pub fn render<W: Widget>(&mut self, widget: W, area: Rect) {
        widget.render(area, self.buffer);
    }

    pub fn render_stateful<W: StatefulWidget>(&mut self, widget: W, area: Rect, state: &mut W::State) {
        widget.render(area, self.buffer, state);
    }

    /// Show the cursor at this cell after the frame is drawn (it is hidden otherwise).
    pub fn set_cursor(&mut self, x: u16, y: u16) {
        *self.cursor = Some((x, y));
    }

    /// Direct access to the cells, for drawing that is not a widget.
    pub fn buffer_mut(&mut self) -> &mut Buffer {
        self.buffer
    }
}

pub struct Terminal<B: Backend> {
    backend: B,
    /// What the screen shows now (`None`: unknown, draw everything).
    shown: Option<Buffer>,
}

impl<B: Backend> Terminal<B> {
    /// Take over the screen: it is cleared and the cursor hidden. [`restore`](Self::restore)
    /// (also done on drop) gives it back.
    pub fn new(mut backend: B) -> io::Result<Terminal<B>> {
        backend.write(b"\x1b[0m\x1b[2J\x1b[H\x1b[?25l")?;
        Ok(Terminal { backend, shown: None })
    }

    pub fn size(&self) -> (u16, u16) {
        self.backend.size()
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Make the next [`draw`](Self::draw) repaint everything (after something else wrote to the screen).
    pub fn invalidate(&mut self) {
        self.shown = None;
    }

    /// Build a frame with `f` and bring the screen up to date. The frame starts blank every
    /// time, so `f` draws everything that should be visible.
    pub fn draw<F: FnOnce(&mut Frame)>(&mut self, f: F) -> io::Result<()> {
        let (w, h) = self.backend.size();
        if self.shown.as_ref().is_some_and(|s| s.width() != w || s.height() != h) {
            self.shown = None;
            self.backend.write(b"\x1b[0m\x1b[2J")?;
        }
        let mut next = Buffer::new(w, h);
        let mut cursor = None;
        f(&mut Frame { buffer: &mut next, cursor: &mut cursor });

        let mut out = Vec::new();
        out.extend_from_slice(b"\x1b[?25l");
        next.diff(self.shown.as_ref(), &mut out);
        match cursor.filter(|&(x, y)| x < w && y < h) {
            Some((x, y)) => {
                out.extend_from_slice(format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1).as_bytes());
            }
            None => {}
        }
        self.backend.write(&out)?;
        self.shown = Some(next);
        Ok(())
    }

    /// The next key press (blocks).
    pub fn read_key(&mut self) -> Option<Key> {
        self.backend.read_key()
    }

    /// Clear the screen and show the cursor again.
    pub fn restore(&mut self) {
        let _ = self.backend.write(b"\x1b[0m\x1b[2J\x1b[H\x1b[?25h");
        self.shown = None;
    }
}

impl<B: Backend> Drop for Terminal<B> {
    fn drop(&mut self) {
        self.restore();
    }
}

/// A backend that records output and replays scripted keys: for tests of programs built on ruit.
pub struct TestBackend {
    pub size: (u16, u16),
    pub output: Vec<u8>,
    pub keys: std::collections::VecDeque<Key>,
}

impl TestBackend {
    pub fn new(width: u16, height: u16) -> TestBackend {
        TestBackend { size: (width, height), output: Vec::new(), keys: Default::default() }
    }
}

impl Backend for TestBackend {
    fn size(&self) -> (u16, u16) {
        self.size
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.output.extend_from_slice(bytes);
        Ok(())
    }

    fn read_key(&mut self) -> Option<Key> {
        self.keys.pop_front()
    }
}

/// The OS console: raw mode on `utils::Term`, restored when the backend is dropped.
#[cfg(target_os = "rustos")]
pub struct SysBackend {
    term: utils::Term,
}

#[cfg(target_os = "rustos")]
impl SysBackend {
    /// `None` when there is no terminal.
    pub fn open() -> Option<SysBackend> {
        utils::Term::open().map(|term| SysBackend { term })
    }
}

#[cfg(target_os = "rustos")]
impl Backend for SysBackend {
    fn size(&self) -> (u16, u16) {
        let (c, r) = self.term.size();
        (c.min(u16::MAX as usize) as u16, r.min(u16::MAX as usize) as u16)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        utils::out(bytes);
        Ok(())
    }

    fn read_key(&mut self) -> Option<Key> {
        self.term.key()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;

    fn text(b: &TestBackend) -> String {
        String::from_utf8_lossy(&b.output).into_owned()
    }

    #[test]
    fn second_identical_frame_writes_no_cells() {
        let mut t = Terminal::new(TestBackend::new(10, 2)).unwrap();
        let draw = |t: &mut Terminal<TestBackend>| {
            t.draw(|f| {
                f.buffer_mut().set_string(0, 0, "hello", Style::new());
                f.set_cursor(5, 0);
            })
            .unwrap()
        };
        draw(&mut t);
        assert!(text(t.backend_mut()).contains("hello"));
        t.backend_mut().output.clear();
        draw(&mut t);
        let s = text(t.backend_mut());
        assert!(!s.contains("hello"), "{s:?}");
        assert!(s.ends_with("\x1b[1;6H\x1b[?25h"));
    }

    #[test]
    fn resize_repaints() {
        let mut t = Terminal::new(TestBackend::new(10, 2)).unwrap();
        t.draw(|f| {
            f.buffer_mut().set_string(0, 0, "x", Style::new());
        })
        .unwrap();
        t.backend_mut().size = (12, 3);
        t.backend_mut().output.clear();
        t.draw(|f| {
            f.buffer_mut().set_string(0, 0, "x", Style::new());
        })
        .unwrap();
        let s = text(t.backend_mut());
        assert!(s.starts_with("\x1b[0m\x1b[2J") && s.contains('x'));
    }
}
