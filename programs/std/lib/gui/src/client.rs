//! A program's side of a window: connect, draw when something happens, commit.

use crate::Ui;
use crate::proto::{ANYWHERE, ToClient, ToServer};
use std::time::Duration;

/// Two presses this close in time and place are a double click.
#[cfg_attr(not(target_os = "rustos"), allow(dead_code))]
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Run a program without waiting for it, so that it can be closed on its own. Its first window
/// is placed by the server, not where this program's was.
pub fn launch(program: &str, args: &[&str]) -> std::io::Result<()> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .env_remove("GUI_POSITION")
        .stdin(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// What a window should be.
#[derive(Clone, Debug)]
pub struct Window {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub resizable: bool,
    /// Where its content goes; `None` leaves it to the server.
    pub position: Option<(i32, i32)>,
    /// What stands for it in the panel and its title bar.
    pub icon: crate::Icon,
}

impl Window {
    pub fn new(title: &str, width: u32, height: u32) -> Window {
        Window { title: title.to_string(), width, height, resizable: true, position: None, icon: crate::Icon::Program }
    }

    pub fn icon(mut self, icon: crate::Icon) -> Window {
        self.icon = icon;
        self
    }

    #[cfg_attr(not(target_os = "rustos"), allow(dead_code))]
    fn create_message(&self) -> ToServer {
        // `startgui` can say where a program's first window goes: GUI_POSITION=x,y,width,height.
        let placed = std::env::var("GUI_POSITION").ok().and_then(|p| {
            let n: Vec<i32> = p.split(',').filter_map(|v| v.parse().ok()).collect();
            (n.len() == 4).then(|| (n[0], n[1], n[2], n[3]))
        });
        let (x, y, width, height) = match placed {
            Some((x, y, w, h)) => (x, y, w as u32, h as u32),
            None => {
                let (x, y) = self.position.unwrap_or((ANYWHERE, ANYWHERE));
                (x, y, self.width, self.height)
            }
        };
        ToServer::Create { width, height, resizable: self.resizable, x, y, icon: self.icon.number(), title: self.title.clone() }
    }
}

/// Wakes a program's window loop from another thread.
#[derive(Clone)]
pub struct Waker(std::sync::mpsc::Sender<Event>);

impl Waker {
    /// False once the window is gone.
    pub fn wake(&self) -> bool {
        self.0.send(Event::Woken).is_ok()
    }
}

#[cfg_attr(not(target_os = "rustos"), allow(dead_code))]
enum Event {
    Server(ToClient),
    Gone,
    Woken,
}

/// A program with a window.
pub trait App {
    /// Draw the window and react to `ui.input`.
    fn ui(&mut self, ui: &mut Ui);
    /// Called before the window appears.
    fn started(&mut self, _waker: Waker) {}
    /// Another thread woke the loop; true to draw again.
    fn woken(&mut self) -> bool {
        true
    }
    /// Draw frame after frame, as fast as the screen shows them.
    fn animating(&self) -> bool {
        false
    }
    /// Draw again after this long even if nothing happens.
    fn refresh(&self) -> Option<Duration> {
        None
    }
    /// A new title, when it changed.
    fn title(&mut self) -> Option<String> {
        None
    }
    /// False ends [`run`].
    fn running(&self) -> bool {
        true
    }
    /// The user asked to close the window: false keeps it (to ask about unsaved work).
    fn close_requested(&mut self) -> bool {
        true
    }
}

#[cfg(target_os = "rustos")]
mod imp {
    use super::*;
    use crate::device::Mapping;
    use crate::proto::{receive, send};
    use crate::ui::{Input, Memory};
    use crate::{Canvas, Fonts};
    use std::io;
    use std::net::TcpStream;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
    use std::time::Instant;

    /// Where the server is and its secret for control, which only root can read.
    fn run_file() -> Option<(String, String)> {
        let text = std::fs::read_to_string("/run/gui.display").ok()?;
        let mut words = text.split_whitespace();
        Some((words.next()?.to_string(), words.next()?.to_string()))
    }

    /// What a program started by the server was given.
    fn environment() -> Option<(String, String)> {
        Some((std::env::var("GUI_DISPLAY").ok()?, std::env::var("GUI_COOKIE").ok()?))
    }

    /// Open a connection to the display server and say hello.
    pub fn connect() -> io::Result<TcpStream> {
        // Not started by the server (a login over the network): root may still read where
        // it is.
        hello(environment().or_else(run_file))
    }

    /// A connection that may also drive the desktop (`guictl`): root's, also from a terminal
    /// on the desktop. Without the right to it, an ordinary one, which the server limits.
    pub fn connect_control() -> io::Result<TcpStream> {
        hello(run_file().or_else(environment))
    }

    fn hello(display: Option<(String, String)>) -> io::Result<TcpStream> {
        let (address, cookie) = display.ok_or_else(|| io::Error::other("no GUI is running (start one with startgui)"))?;
        let mut stream = TcpStream::connect(&address)?;
        send(&mut stream, &ToServer::Hello { cookie }.encode())?;
        Ok(stream)
    }

    struct Surfaces {
        serial: u32,
        maps: [Mapping; 2],
        /// The surface committed last.
        front: usize,
        /// Its frame is not on the screen yet: the other surface may still be read.
        waiting: bool,
    }

    struct Frames<'f> {
        fonts: &'f Fonts,
        /// The frame is drawn here first, whether or not a surface is free.
        back: Vec<u32>,
        width: i32,
        height: i32,
        memory: Memory,
        dirty: bool,
    }

    impl Frames<'_> {
        fn draw(&mut self, app: &mut impl App, input: &mut Input) {
            // A widget may change what was drawn before it: then draw once more.
            for _ in 0..3 {
                let canvas = Canvas::new(&mut self.back, self.width, self.height, self.width as usize);
                let mut ui = Ui::new(canvas, self.fonts, input, &mut self.memory);
                app.ui(&mut ui);
                let again = ui.repaint;
                input.pressed = false;
                input.released = false;
                input.double = false;
                input.right_pressed = false;
                input.scroll = 0;
                input.keys.clear();
                input.paste = None;
                self.dirty = true;
                if !again {
                    break;
                }
            }
        }
    }

    fn events(stream: TcpStream) -> io::Result<(Waker, Receiver<Event>)> {
        let (tx, rx) = channel();
        let waker = Waker(tx.clone());
        let mut stream = stream;
        std::thread::spawn(move || {
            while let Ok(Some(body)) = receive(&mut stream) {
                let Some(m) = ToClient::decode(&body) else { break };
                if tx.send(Event::Server(m)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Event::Gone);
        });
        Ok((waker, rx))
    }

    /// Show `window` and run `app` until it ends or the user closes the window.
    pub fn run(window: Window, mut app: impl App) -> io::Result<()> {
        let fonts = Fonts::load()?;
        let mut stream = connect()?;
        send(&mut stream, &window.create_message().encode())?;
        let (waker, rx) = events(stream.try_clone()?)?;
        app.started(waker);

        let mut surfaces: Option<Surfaces> = None;
        let mut frames = Frames { fonts: &fonts, back: Vec::new(), width: 0, height: 0, memory: Memory::default(), dirty: false };
        let mut input = Input::default();
        let mut last_drawn = Instant::now();
        let mut left_over = None;
        // The press before the last, to tell a double click.
        let mut last_press: Option<(Instant, i32, i32)> = None;
        crate::prefs::reload();
        while app.running() {
            // Sleep until something happens or a timed redraw is due.
            let busy = app.animating() && surfaces.as_ref().is_some_and(|s| !s.waiting);
            let wait = if busy {
                Duration::ZERO
            } else {
                app.refresh().map_or(Duration::from_secs(3600), |r| r.saturating_sub(last_drawn.elapsed()))
            };
            let first = match left_over.take().map_or_else(|| rx.recv_timeout(wait), Ok) {
                Ok(e) => Some(e),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let mut redraw = first.is_none() && surfaces.is_some();
            let mut next = first;
            // A flood of events (a program's output) must not put off drawing for ever.
            for _ in 0..256 {
                let Some(event) = next else { break };
                match event {
                    Event::Gone => return Ok(()),
                    Event::Woken => redraw |= app.woken(),
                    Event::Server(ToClient::Configure { serial, width, height, stride, keys }) => {
                        let maps = [Mapping::open(keys[0], width, height, stride)?, Mapping::open(keys[1], width, height, stride)?];
                        surfaces = Some(Surfaces { serial, maps, front: 1, waiting: false });
                        (frames.width, frames.height) = (width as i32, height as i32);
                        frames.back = vec![0; (width * height) as usize];
                        redraw = true;
                    }
                    Event::Server(ToClient::Presented { serial }) => {
                        if let Some(s) = surfaces.as_mut().filter(|s| s.serial == serial) {
                            s.waiting = false;
                        }
                    }
                    Event::Server(ToClient::Motion { x, y }) => {
                        (input.x, input.y, input.inside) = (x, y, true);
                        redraw = true;
                    }
                    Event::Server(ToClient::Button { button, down, x, y }) => {
                        // Keys typed before the click act on what had the focus then.
                        if !input.keys.is_empty() && surfaces.is_some() {
                            frames.draw(&mut app, &mut input);
                        }
                        (input.x, input.y, input.inside) = (x, y, true);
                        if button == gfxabi::input::button::RIGHT && down && surfaces.is_some() {
                            input.right_pressed = true;
                            frames.draw(&mut app, &mut input);
                        }
                        if button == gfxabi::input::button::LEFT {
                            if down {
                                input.double = last_press.is_some_and(|(t, px, py)| t.elapsed() < DOUBLE_CLICK && (px - x).abs() <= 4 && (py - y).abs() <= 4);
                                // A third press starts over.
                                last_press = (!input.double).then(|| (Instant::now(), x, y));
                            }
                            input.down = down;
                            input.pressed |= down;
                            input.released |= !down;
                            // Each press and release gets a frame of its own.
                            if surfaces.is_some() {
                                frames.draw(&mut app, &mut input);
                            }
                        }
                    }
                    Event::Server(ToClient::Scroll { dy }) => {
                        input.scroll += dy;
                        redraw = true;
                    }
                    Event::Server(ToClient::Leave) => {
                        input.inside = false;
                        redraw = true;
                    }
                    Event::Server(ToClient::Key(bytes)) => {
                        input.keys.extend_from_slice(&bytes);
                        redraw = true;
                    }
                    Event::Server(ToClient::Focus(on)) => {
                        input.focused = on;
                        redraw = true;
                    }
                    Event::Server(ToClient::Close) => {
                        if app.close_requested() {
                            return Ok(());
                        }
                        redraw = true;
                    }
                    Event::Server(ToClient::Clipboard(text)) => {
                        input.paste = Some(text);
                        redraw = true;
                    }
                    Event::Server(ToClient::Reload) => {
                        crate::prefs::reload();
                        redraw = true;
                    }
                    Event::Server(ToClient::Done { .. }) => {}
                }
                next = rx.try_recv().ok();
            }
            if next.is_some() {
                // Only reached through the limit above: draw, then go on with this one.
                left_over = next;
                redraw = true;
            }
            let Some(waiting) = surfaces.as_ref().map(|s| s.waiting) else { continue };
            let due = app.refresh().is_some_and(|r| last_drawn.elapsed() >= r);
            if redraw || due || (app.animating() && !waiting) {
                frames.draw(&mut app, &mut input);
                last_drawn = Instant::now();
            }
            if let Some(text) = frames.memory.copy.take() {
                send(&mut stream, &ToServer::SetClipboard(text).encode())?;
            }
            if std::mem::take(&mut frames.memory.want_paste) {
                send(&mut stream, &ToServer::GetClipboard.encode())?;
            }
            if std::mem::take(&mut frames.memory.prefs_changed) {
                send(&mut stream, &ToServer::PrefsChanged.encode())?;
            }
            let Some(s) = surfaces.as_mut() else { continue };
            if frames.dirty && !s.waiting {
                let buffer = 1 - s.front;
                let map = &mut s.maps[buffer];
                let (stride, width) = (map.stride, frames.width as usize);
                for (to, from) in map.pixels_mut().chunks_mut(stride).zip(frames.back.chunks(width)) {
                    to[..width].copy_from_slice(from);
                }
                send(&mut stream, &ToServer::Commit { serial: s.serial, buffer: buffer as u32 }.encode())?;
                (s.front, s.waiting) = (buffer, true);
                frames.dirty = false;
            }
            if let Some(title) = app.title() {
                send(&mut stream, &ToServer::Title(title).encode())?;
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "rustos")]
pub use imp::{connect, connect_control, run};

/// Windows exist only on rust_os.
#[cfg(not(target_os = "rustos"))]
pub fn run(_window: Window, _app: impl App) -> std::io::Result<()> {
    Err(std::io::Error::other("windows need rust_os"))
}
