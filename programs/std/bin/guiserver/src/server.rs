//! The running server: it owns the screen and the input, one thread per client feeds its
//! messages into one loop, and the loop composes what changed and presents it.

use crate::damage::Damage;
use crate::keys::{Action, Piece, Splitter};
use crate::look::{self, PANEL, Panel, Spot, Task};
use crate::pointer::{self, Pointer};
use crate::wm::{self, Frame, Hit, Stack, TITLE};
use gfxabi::input::{Event, button, kind};
use gfxabi::proto::{CURSOR_SIZE, Draw, caps};
use gui::device::{Gpu, Input, Surface};
use gui::proto::{ANYWHERE, ToClient, ToServer, receive, send};
use gui::{Canvas, Fonts, Rect, theme};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

const RUN_FILE: &str = "/run/gui.display";
const LOG: &str = "/tmp/gui.log";
const MENU: &[&str] = &["Terminal", "Widgets demo", "System monitor", "Exit to console"];
/// Without page flips nothing else limits the frame rate.
const FRAME: Duration = Duration::from_millis(16);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

enum Msg {
    Input(Vec<Event>),
    InputLost(String),
    Connected(u32, Sender<Vec<u8>>, TcpStream),
    Client(u32, ToServer),
    Gone(u32),
}

/// The picture of one window.
struct Content {
    surfaces: [Surface; 2],
    serial: u32,
    /// The surface committed last, once there has been a commit.
    front: Option<usize>,
    /// The picture of the size before, shown until the new one has been drawn.
    old: Option<Surface>,
    /// A size wanted while the client has not yet drawn the one it was last told.
    wanted: Option<(i32, i32)>,
    /// The client waits to hear that its last frame is on the screen.
    owes_presented: bool,
}

struct Client {
    tx: Sender<Vec<u8>>,
    stream: TcpStream,
    title: String,
    content: Option<Content>,
}

impl Client {
    fn send(&self, m: ToClient) {
        // A client that is gone is noticed by its reader.
        let _ = self.tx.send(m.encode());
    }
}

#[derive(Clone, Copy)]
enum Grab {
    Move { id: u32, dx: i32, dy: i32 },
    Resize { id: u32, from: (i32, i32), size: (i32, i32), right: bool, bottom: bool },
    /// The button went down in a window's content: the pointer is its until release.
    Client { id: u32 },
}

struct Server {
    gpu: Gpu,
    back: Surface,
    wallpaper: Surface,
    /// The pointer's picture, if the hardware shows it.
    cursor: Option<Surface>,
    screen: Rect,
    fonts: Fonts,
    damage: Damage,
    stack: Stack,
    clients: HashMap<u32, Client>,
    panel: Panel,
    pointer: Pointer,
    drawn_pointer: Rect,
    splitter: Splitter,
    buttons: u32,
    grab: Option<Grab>,
    hover_window: Option<u32>,
    hover_button: Option<(u32, usize)>,
    hover_spot: Option<Spot>,
    focus: Option<u32>,
    last_title_click: Option<(u32, Instant)>,
    clock: String,
    info: String,
    children: Vec<(String, Child)>,
    address: String,
    cookie: String,
    quit: bool,
    presented_at: Instant,
    frames: u64,
}

fn random_cookie() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn clock_text() -> String {
    let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

fn client_thread(id: u32, mut stream: TcpStream, cookie: String, tx: Sender<Msg>) {
    let Ok(Some(hello)) = receive(&mut stream) else { return };
    match ToServer::decode(&hello) {
        Some(ToServer::Hello { cookie: c }) if c == cookie => {}
        _ => return,
    }
    // Writing has a thread of its own, so a client that does not read cannot stop the server.
    let (out, rx) = channel::<Vec<u8>>();
    let Ok(mut writer) = stream.try_clone() else { return };
    let Ok(handle) = stream.try_clone() else { return };
    std::thread::spawn(move || {
        while let Ok(m) = rx.recv() {
            if send(&mut writer, &m).is_err() {
                break;
            }
        }
    });
    if tx.send(Msg::Connected(id, out, handle)).is_err() {
        return;
    }
    while let Ok(Some(body)) = receive(&mut stream) {
        let Some(m) = ToServer::decode(&body) else { break };
        if tx.send(Msg::Client(id, m)).is_err() {
            return;
        }
    }
    let _ = tx.send(Msg::Gone(id));
}

fn listen(cookie: String, tx: Sender<Msg>) -> io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?.to_string();
    std::thread::spawn(move || {
        for (id, stream) in (1u32..).zip(listener.incoming()) {
            let Ok(stream) = stream else { continue };
            let _ = stream.set_nodelay(true);
            let (cookie, tx) = (cookie.clone(), tx.clone());
            std::thread::spawn(move || client_thread(id, stream, cookie, tx));
        }
    });
    Ok(address)
}

fn read_input(mut input: Input, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        loop {
            match input.read() {
                Ok(events) => {
                    if tx.send(Msg::Input(events)).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let _ = tx.send(Msg::InputLost(e.to_string()));
                    break;
                }
            }
        }
    });
}

impl Server {
    fn new(tx: Sender<Msg>) -> io::Result<Server> {
        let fonts = Fonts::load()?;
        let mut gpu = Gpu::open().map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => io::Error::other("the screen belongs to root: try sudo startgui"),
            io::ErrorKind::NotFound => io::Error::other("there is no screen (/dev/gpu)"),
            _ => e,
        })?;
        gpu.acquire().map_err(|e| match e.kind() {
            io::ErrorKind::WouldBlock => io::Error::other("another program has the screen"),
            _ => e,
        })?;
        let (w, h) = (gpu.info.width, gpu.info.height);
        let screen = Rect::new(0, 0, w as i32, h as i32);
        let back = gpu.create(w, h)?;
        let mut wallpaper = gpu.create(w, h)?;
        look::wallpaper(&mut wallpaper.map.canvas(), &fonts);

        let cursor = if gpu.info.caps & caps::CURSOR != 0 {
            let mut c = gpu.create(CURSOR_SIZE, CURSOR_SIZE)?;
            let stride = c.map.stride;
            for (y, row) in c.map.pixels_mut().chunks_mut(stride).enumerate() {
                for (x, p) in row.iter_mut().enumerate().take(CURSOR_SIZE as usize) {
                    *p = pointer::pixel(x as i32, y as i32);
                }
            }
            gpu.cursor_image(c.id, pointer::HOT, pointer::HOT)?;
            Some(c)
        } else {
            None
        };

        let cookie = random_cookie()?;
        let address = listen(cookie.clone(), tx.clone())?;
        // Root can attach from a login elsewhere (guictl).
        // Closed to others before the secret is in it.
        File::create(RUN_FILE)?;
        std::os::rustos::fs::chmod(RUN_FILE, 0o600)?;
        std::fs::write(RUN_FILE, format!("{address} {cookie}\n"))?;
        read_input(Input::open()?, tx);

        let info = format!("{}  {w}x{h}", gpu.info.name());
        Ok(Server {
            back,
            wallpaper,
            cursor,
            screen,
            fonts,
            damage: Damage::new(screen),
            stack: Stack::default(),
            clients: HashMap::new(),
            panel: Panel { screen, menu_open: false, items: MENU },
            pointer: Pointer::new(screen),
            drawn_pointer: Rect::default(),
            splitter: Splitter::default(),
            buttons: 0,
            grab: None,
            hover_window: None,
            hover_button: None,
            hover_spot: None,
            focus: None,
            last_title_click: None,
            clock: clock_text(),
            info,
            children: Vec::new(),
            address,
            cookie,
            quit: false,
            presented_at: Instant::now(),
            frames: 0,
            gpu,
        })
    }

    /// The screen without the panel.
    fn work_area(&self) -> Rect {
        Rect::new(0, 0, self.screen.w, self.screen.h - PANEL)
    }

    fn launch(&mut self, command: &str, position: Option<Rect>) {
        let mut words = command.split_whitespace();
        let Some(program) = words.next() else { return };
        let mut cmd = Command::new(program);
        cmd.args(words).env("GUI_DISPLAY", &self.address).env("GUI_COOKIE", &self.cookie).stdin(Stdio::null());
        match position {
            Some(r) => cmd.env("GUI_POSITION", format!("{},{},{},{}", r.x, r.y, r.w, r.h)),
            None => cmd.env_remove("GUI_POSITION"),
        };
        let log = std::fs::OpenOptions::new().create(true).append(true).open(LOG);
        match log.and_then(|l| Ok((l.try_clone()?, l))) {
            Ok((out, err)) => cmd.stdout(out).stderr(err),
            Err(_) => cmd.stdout(Stdio::null()).stderr(Stdio::null()),
        };
        match cmd.spawn() {
            Ok(child) => self.children.push((command.to_string(), child)),
            Err(e) => eprintln!("startgui: {program}: {e}"),
        }
    }

    /// The default session, arranged to suit the screen.
    fn start_session(&mut self, programs: Vec<String>) {
        if !programs.is_empty() {
            for p in programs {
                self.launch(&p, None);
            }
            return;
        }
        let area = self.work_area();
        let (gap, top) = (24, TITLE + 24);
        // The terminal takes the left part, the two others share the rest.
        let left = (area.w * 55 / 100 - gap).min(920);
        let right = (area.w - left - 3 * gap).min(560);
        let height = area.h - top - gap;
        let x = (area.w - left - right - gap) / 2;
        let upper = (height - TITLE - gap) * 52 / 100;
        self.launch("gmon", Some(Rect::new(x + left + gap, top + upper + TITLE + gap, right, height - upper - TITLE - gap)));
        self.launch("gdemo", Some(Rect::new(x + left + gap, top, right, upper)));
        self.launch("gterm", Some(Rect::new(x, top, left, height.min(640))));
    }

    fn damage_frame(&mut self, id: u32) {
        if let Some(f) = self.stack.get(id) {
            self.damage.add(f.extent());
        }
    }

    fn damage_panel(&mut self) {
        self.damage.add(self.panel.area());
    }

    /// Tell clients when the keyboard moves from one to another.
    fn update_focus(&mut self) {
        let now = self.stack.focused();
        if now == self.focus {
            return;
        }
        for (id, on) in [(self.focus, false), (now, true)] {
            let Some(id) = id else { continue };
            if let Some(c) = self.clients.get(&id) {
                c.send(ToClient::Focus(on));
            }
            self.damage_frame(id);
        }
        self.focus = now;
        self.damage_panel();
    }

    fn raise(&mut self, id: u32) {
        if let Some(f) = self.stack.get_mut(id) {
            f.minimized = false;
        }
        self.stack.raise(id);
        self.damage_frame(id);
        self.update_focus();
        self.damage_panel();
    }

    fn surfaces(&mut self, w: i32, h: i32) -> io::Result<[Surface; 2]> {
        let a = self.gpu.create(w as u32, h as u32)?;
        let b = self.gpu.create(w as u32, h as u32)?;
        Ok([a, b])
    }

    fn configure(tx: &Sender<Vec<u8>>, content: &Content) {
        let s = &content.surfaces[0];
        let message = ToClient::Configure {
            serial: content.serial,
            width: s.map.width,
            height: s.map.height,
            stride: s.stride_bytes(),
            keys: [content.surfaces[0].key, content.surfaces[1].key],
        };
        let _ = tx.send(message.encode());
    }

    fn create_window(&mut self, id: u32, w: u32, h: u32, resizable: bool, x: i32, y: i32, title: String) -> io::Result<()> {
        if self.stack.get(id).is_some() {
            return Ok(());
        }
        let area = self.work_area();
        let w = (w as i32).clamp(wm::MIN_WIDTH, area.w);
        let h = (h as i32).clamp(wm::MIN_HEIGHT, area.h - TITLE);
        let (x, y) = if x == ANYWHERE || y == ANYWHERE { self.stack.cascade(area, w, h) } else { (x, y) };
        let content = Content { surfaces: self.surfaces(w, h)?, serial: 1, front: None, old: None, wanted: None, owes_presented: false };
        let Some(client) = self.clients.get_mut(&id) else { return Ok(()) };
        Self::configure(&client.tx, &content);
        client.content = Some(content);
        client.title = title;
        let rect = wm::keep_reachable(Rect::new(x, y, w, h), area);
        self.stack.add(Frame { id, content: rect, resizable, minimized: false, restore: None });
        self.damage_frame(id);
        self.update_focus();
        self.damage_panel();
        Ok(())
    }

    /// Give a window a new size: new surfaces, shown once the client has drawn them.
    fn resize(&mut self, id: u32, w: i32, h: i32) {
        let Some(f) = self.stack.get(id) else { return };
        let old_extent = f.extent();
        if (w, h) == (f.content.w, f.content.h) {
            return;
        }
        self.damage.add(old_extent);
        let f = self.stack.get_mut(id).expect("just seen");
        (f.content.w, f.content.h) = (w, h);
        self.damage_frame(id);
        let busy = self.clients.get_mut(&id).and_then(|c| c.content.as_mut()).is_some_and(|c| {
            // One configuration at a time: the client has not drawn the last one yet.
            let waiting = c.front.is_none();
            if waiting {
                c.wanted = Some((w, h));
            }
            waiting
        });
        if !busy {
            self.reallocate(id, w, h);
        }
    }

    fn reallocate(&mut self, id: u32, w: i32, h: i32) {
        let surfaces = match self.surfaces(w, h) {
            Ok(s) => s,
            Err(e) => return eprintln!("startgui: window {w}x{h}: {e}"),
        };
        let mut unused = Vec::new();
        if let Some(client) = self.clients.get_mut(&id)
            && let Some(c) = client.content.as_mut()
        {
            let [a, b] = std::mem::replace(&mut c.surfaces, surfaces);
            // The surface on show stays until the new size has been drawn; one that was never
            // drawn is not worth showing.
            let (shown, other) = match c.front {
                Some(0) => (Some(a), Some(b)),
                Some(_) => (Some(b), Some(a)),
                None => {
                    unused.push(a);
                    (None, Some(b))
                }
            };
            unused.extend(other);
            if let Some(shown) = shown {
                unused.extend(c.old.replace(shown));
            }
            c.serial += 1;
            (c.front, c.wanted, c.owes_presented) = (None, None, false);
            Self::configure(&client.tx, c);
        }
        for s in unused {
            let _ = self.gpu.destroy(s);
        }
    }

    fn commit(&mut self, id: u32, serial: u32, buffer: u32) {
        let Some(c) = self.clients.get_mut(&id).and_then(|c| c.content.as_mut()) else { return };
        if serial != c.serial || buffer > 1 {
            return;
        }
        c.front = Some(buffer as usize);
        c.owes_presented = true;
        let old = c.old.take();
        let wanted = c.wanted.take();
        if let Some(old) = old {
            let _ = self.gpu.destroy(old);
        }
        if let Some(f) = self.stack.get(id)
            && !f.minimized
        {
            self.damage.add(f.content);
        }
        if let Some((w, h)) = wanted {
            self.reallocate(id, w, h);
        }
    }

    fn remove_client(&mut self, id: u32) {
        if let Some(f) = self.stack.remove(id) {
            self.damage.add(f.extent());
        }
        if let Some(client) = self.clients.remove(&id) {
            let _ = client.stream.shutdown(Shutdown::Both);
            if let Some(c) = client.content {
                for s in c.surfaces.into_iter().chain(c.old) {
                    let _ = self.gpu.destroy(s);
                }
            }
        }
        if self.grab.is_some_and(|g| matches!(g, Grab::Move { id: i, .. } | Grab::Resize { id: i, .. } | Grab::Client { id: i } if i == id)) {
            self.grab = None;
        }
        if self.hover_window == Some(id) {
            self.hover_window = None;
        }
        self.update_focus();
        self.damage_panel();
    }

    fn close(&mut self, id: u32) {
        if let Some(c) = self.clients.get(&id) {
            c.send(ToClient::Close);
        }
    }

    fn maximize(&mut self, id: u32) {
        let area = self.work_area();
        let Some(f) = self.stack.get_mut(id) else { return };
        if !f.resizable {
            return;
        }
        let old = f.extent();
        let target = match f.restore.take() {
            Some(r) => r,
            None => {
                f.restore = Some(f.content);
                Rect::new(0, TITLE, area.w, area.h - TITLE)
            }
        };
        (f.content.x, f.content.y) = (target.x, target.y);
        self.damage.add(old);
        self.damage_frame(id);
        self.resize(id, target.w, target.h);
    }

    fn minimize(&mut self, id: u32) {
        self.damage_frame(id);
        if let Some(f) = self.stack.get_mut(id) {
            f.minimized = true;
        }
        self.update_focus();
        self.damage_panel();
    }

    fn tasks(&self) -> Vec<Task> {
        let mut tasks: Vec<Task> = self
            .stack
            .iter()
            .map(|f| Task {
                id: f.id,
                title: self.clients.get(&f.id).map_or_else(String::new, |c| c.title.clone()),
                focused: self.focus == Some(f.id),
                minimized: f.minimized,
            })
            .collect();
        // In the order they were opened, not the stacking order.
        tasks.sort_by_key(|t| t.id);
        tasks
    }

    fn menu(&mut self, item: usize) {
        match item {
            0 => self.launch("gterm", None),
            1 => self.launch("gdemo", None),
            2 => self.launch("gmon", None),
            _ => self.quit = true,
        }
    }

    fn close_menu(&mut self) {
        if std::mem::take(&mut self.panel.menu_open) {
            self.damage.add(self.panel.menu_area().inflate(24));
            self.damage_panel();
        }
    }

    fn to_window(&self, id: u32, x: i32, y: i32) -> (i32, i32) {
        self.stack.get(id).map_or((x, y), |f| (x - f.content.x, y - f.content.y))
    }

    fn moved(&mut self) {
        let (x, y) = self.pointer.at();
        match self.grab {
            Some(Grab::Move { id, dx, dy }) => {
                let area = self.work_area();
                if let Some(f) = self.stack.get_mut(id) {
                    let old = f.extent();
                    let to = wm::keep_reachable(Rect::new(x - dx, y - dy, f.content.w, f.content.h), area);
                    if to != f.content {
                        f.content = to;
                        let new = f.extent();
                        self.damage.add(old.union(&new));
                    }
                }
            }
            Some(Grab::Resize { id, from, size, right, bottom }) => {
                let area = self.work_area();
                let w = if right { (size.0 + x - from.0).clamp(wm::MIN_WIDTH, area.w) } else { size.0 };
                let h = if bottom { (size.1 + y - from.1).clamp(wm::MIN_HEIGHT, area.h) } else { size.1 };
                self.resize(id, w, h);
            }
            Some(Grab::Client { id }) => {
                let (x, y) = self.to_window(id, x, y);
                if let Some(c) = self.clients.get(&id) {
                    c.send(ToClient::Motion { x, y });
                }
            }
            None => self.hover(x, y),
        }
    }

    /// The pointer moved with no button held: update what is highlighted.
    fn hover(&mut self, x: i32, y: i32) {
        let tasks = self.tasks();
        let spot = self.panel.at(x, y, &tasks);
        if spot != self.hover_spot {
            self.hover_spot = spot;
            self.damage_panel();
            if self.panel.menu_open {
                self.damage.add(self.panel.menu_area());
            }
        }
        let under = if spot.is_some() { None } else { self.stack.at(x, y) };
        let lit = under.and_then(|(id, hit)| match hit {
            Hit::Close => Some((id, 0)),
            Hit::Maximize => Some((id, 1)),
            Hit::Minimize => Some((id, 2)),
            _ => None,
        });
        if lit != self.hover_button {
            for (id, _) in [self.hover_button, lit].into_iter().flatten() {
                if let Some(f) = self.stack.get(id) {
                    self.damage.add(Rect::new(f.content.x, f.content.y - TITLE, f.content.w, TITLE));
                }
            }
            self.hover_button = lit;
        }
        let inside = under.and_then(|(id, hit)| (hit == Hit::Content).then_some(id));
        if let Some(old) = self.hover_window
            && inside != Some(old)
            && let Some(c) = self.clients.get(&old)
        {
            c.send(ToClient::Leave);
        }
        self.hover_window = inside;
        if let Some(id) = inside {
            let (x, y) = self.to_window(id, x, y);
            if let Some(c) = self.clients.get(&id) {
                c.send(ToClient::Motion { x, y });
            }
        }
    }

    fn pressed(&mut self, code: u32) {
        let (x, y) = self.pointer.at();
        let tasks = self.tasks();
        if let Some(spot) = self.panel.at(x, y, &tasks) {
            if code != button::LEFT {
                return;
            }
            match spot {
                Spot::Launcher => {
                    self.panel.menu_open = !self.panel.menu_open;
                    self.damage.add(self.panel.menu_area().inflate(24));
                    self.damage_panel();
                }
                Spot::Item(i) => {
                    self.close_menu();
                    self.menu(i);
                }
                Spot::Window(id) => {
                    self.close_menu();
                    if self.focus == Some(id) {
                        self.minimize(id);
                    } else {
                        self.raise(id);
                    }
                }
                Spot::Background => {}
            }
            return;
        }
        self.close_menu();
        let Some((id, hit)) = self.stack.at(x, y) else { return };
        self.raise(id);
        match hit {
            Hit::Content => {
                self.grab = Some(Grab::Client { id });
                let (x, y) = self.to_window(id, x, y);
                if let Some(c) = self.clients.get(&id) {
                    c.send(ToClient::Button { button: code, down: true, x, y });
                }
            }
            _ if code != button::LEFT => {}
            Hit::Close => self.close(id),
            Hit::Maximize => self.maximize(id),
            Hit::Minimize => self.minimize(id),
            Hit::Title => {
                if self.last_title_click.is_some_and(|(i, t)| i == id && t.elapsed() < DOUBLE_CLICK) {
                    self.last_title_click = None;
                    return self.maximize(id);
                }
                self.last_title_click = Some((id, Instant::now()));
                if let Some(f) = self.stack.get(id)
                    && f.restore.is_none()
                {
                    self.grab = Some(Grab::Move { id, dx: x - f.content.x, dy: y - f.content.y });
                }
            }
            Hit::Resize { right, bottom } => {
                if let Some(f) = self.stack.get(id) {
                    self.grab = Some(Grab::Resize { id, from: (x, y), size: (f.content.w, f.content.h), right, bottom });
                }
            }
        }
    }

    fn released(&mut self, code: u32) {
        let (x, y) = self.pointer.at();
        if let Some(Grab::Client { id }) = self.grab {
            let (x, y) = self.to_window(id, x, y);
            if let Some(c) = self.clients.get(&id) {
                c.send(ToClient::Button { button: code, down: false, x, y });
            }
        }
        if self.buttons == 0 {
            self.grab = None;
            self.hover(x, y);
        }
    }

    fn action(&mut self, a: Action) {
        match a {
            Action::NewTerminal => self.launch("gterm", None),
            Action::NextWindow => {
                self.stack.cycle();
                if let Some(id) = self.stack.focused() {
                    self.damage_frame(id);
                }
                self.update_focus();
            }
            Action::Close => {
                if let Some(id) = self.focus {
                    self.close(id);
                }
            }
            Action::Maximize => {
                if let Some(id) = self.focus {
                    self.maximize(id);
                }
            }
            Action::Quit => self.quit = true,
        }
    }

    fn pieces(&mut self, pieces: Vec<Piece>) {
        for p in pieces {
            match p {
                Piece::Do(a) => self.action(a),
                Piece::Keys(k) => {
                    if self.panel.menu_open && k == [0x1b] {
                        self.close_menu();
                    } else if let Some(c) = self.focus.and_then(|id| self.clients.get(&id)) {
                        c.send(ToClient::Key(k));
                    }
                }
            }
        }
    }

    fn input(&mut self, events: &[Event]) {
        let mut keys = Vec::new();
        let mut pointer_moved = false;
        for e in events {
            match e.kind {
                kind::KEY => {
                    keys.push(e.code as u8);
                    continue;
                }
                _ if !keys.is_empty() => {
                    let pieces = self.splitter.push(&std::mem::take(&mut keys));
                    self.pieces(pieces);
                }
                _ => {}
            }
            match e.kind {
                kind::MOTION => {
                    self.pointer.moved(e.x, e.y);
                    pointer_moved = true;
                    self.moved();
                }
                kind::BUTTON if e.code < 3 => {
                    if e.x != 0 {
                        self.buttons |= 1 << e.code;
                        self.pressed(e.code);
                    } else {
                        self.buttons &= !(1 << e.code);
                        self.released(e.code);
                    }
                }
                kind::SCROLL => {
                    let (x, y) = self.pointer.at();
                    if let Some((id, Hit::Content)) = self.stack.at(x, y)
                        && let Some(c) = self.clients.get(&id)
                    {
                        c.send(ToClient::Scroll { dy: e.y });
                    }
                }
                _ => {}
            }
        }
        if !keys.is_empty() {
            let pieces = self.splitter.push(&keys);
            self.pieces(pieces);
        }
        if pointer_moved {
            self.pointer_moved();
        }
    }

    fn pointer_moved(&mut self) {
        let (x, y) = self.pointer.at();
        if self.cursor.is_some() {
            if let Err(e) = self.gpu.cursor_move(x, y, true) {
                eprintln!("startgui: cursor: {e}");
            }
        } else {
            let now = Rect::new(x - pointer::HOT, y - pointer::HOT, pointer::SHAPE, pointer::SHAPE);
            self.damage.add(self.drawn_pointer);
            self.damage.add(now);
            self.drawn_pointer = now;
        }
    }

    fn client(&mut self, id: u32, m: ToServer) -> io::Result<()> {
        match m {
            ToServer::Hello { .. } => {}
            ToServer::Create { width, height, resizable, x, y, title } => self.create_window(id, width, height, resizable, x, y, title)?,
            ToServer::Commit { serial, buffer } => self.commit(id, serial, buffer),
            ToServer::Title(t) => {
                if let Some(c) = self.clients.get_mut(&id) {
                    c.title = t;
                    self.damage_frame(id);
                    self.damage_panel();
                }
            }
            ToServer::Screenshot(path) => {
                // What is asked for includes what has just changed.
                self.compose()?;
                let result = self.screenshot(&path);
                if let Some(c) = self.clients.get(&id) {
                    c.send(ToClient::Done { ok: result.is_ok(), message: result.map_or_else(|e| e.to_string(), |()| path) });
                }
            }
            ToServer::Inject { kind, code, x, y } => {
                if kind == 0 {
                    self.pointer.place(x, y);
                    self.moved();
                    self.pointer_moved();
                } else {
                    self.input(&[Event { kind, code, x, y }]);
                }
                if let Some(c) = self.clients.get(&id) {
                    c.send(ToClient::Done { ok: true, message: String::new() });
                }
            }
            ToServer::Quit => self.quit = true,
        }
        Ok(())
    }

    /// Compose the parts of the screen that changed and put them there.
    fn compose(&mut self) -> io::Result<()> {
        if self.damage.is_empty() {
            return Ok(());
        }
        if self.gpu.info.caps & caps::FLIP == 0 {
            std::thread::sleep(FRAME.saturating_sub(self.presented_at.elapsed()));
        }
        let rects = self.damage.take();
        for &rect in &rects {
            self.compose_rect(rect)?;
        }
        self.gpu.present(self.back.id, &rects)?;
        self.presented_at = Instant::now();
        self.frames += 1;
        for f in self.stack.iter() {
            if f.minimized {
                continue;
            }
            if let Some(client) = self.clients.get_mut(&f.id)
                && let Some(c) = client.content.as_mut()
                && std::mem::take(&mut c.owes_presented)
            {
                let serial = c.serial;
                client.send(ToClient::Presented { serial });
            }
        }
        Ok(())
    }

    fn compose_rect(&mut self, rect: Rect) -> io::Result<()> {
        let back = self.back.id;
        let tasks = self.tasks();
        // Nothing below a window that covers the whole rectangle can be seen.
        let cover = self.stack.iter().rev().filter(|f| !f.minimized).find(|f| !f.extent().intersect(&rect).is_empty()).filter(|f| {
            f.content.intersect(&rect) == rect
                && self.clients.get(&f.id).and_then(|c| c.content.as_ref()).is_some_and(|c| {
                    c.front.is_some_and(|i| c.surfaces[i].bounds().w >= f.content.w && c.surfaces[i].bounds().h >= f.content.h)
                })
        });
        let cover = cover.map(|f| f.id);
        let mut ops = Vec::new();
        let mut below = cover.is_some();
        if cover.is_none() {
            ops.push(Draw::Copy { dst: back, src: self.wallpaper.id, rect, sx: rect.x, sy: rect.y });
        }
        let frames: Vec<Frame> = self.stack.iter().filter(|f| !f.minimized).cloned().collect();
        for f in &frames {
            below &= cover != Some(f.id);
            if below || f.extent().intersect(&rect).is_empty() {
                continue;
            }
            let Some(client) = self.clients.get(&f.id) else { continue };
            let Some(content) = &client.content else { continue };
            if cover != Some(f.id) {
                // The CPU draws over what the GPU has put there so far.
                self.gpu.draw(&std::mem::take(&mut ops))?;
                let hover = self.hover_button.filter(|h| h.0 == f.id).map(|h| h.1);
                let (fonts, focused) = (&self.fonts, self.focus == Some(f.id));
                self.back.map.canvas().clipped(rect, |c| look::frame(c, fonts, f, &client.title, focused, hover));
            }
            let visible = f.content.intersect(&rect);
            if visible.is_empty() {
                continue;
            }
            let picture = content.front.map(|i| &content.surfaces[i]).or(content.old.as_ref());
            let filled = picture.map_or(Rect::default(), |p| {
                Rect::new(f.content.x, f.content.y, p.bounds().w.min(f.content.w), p.bounds().h.min(f.content.h))
            });
            if filled.intersect(&visible) != visible {
                ops.push(Draw::Fill { dst: back, rect: visible, color: theme::WINDOW });
            }
            let shown = filled.intersect(&visible);
            if let Some(p) = picture
                && !shown.is_empty()
            {
                ops.push(Draw::Copy { dst: back, src: p.id, rect: shown, sx: shown.x - f.content.x, sy: shown.y - f.content.y });
            }
        }
        self.gpu.draw(&ops)?;

        let panel_area = self.panel.area();
        if !panel_area.intersect(&rect).is_empty() {
            let (panel, fonts, hover, clock, info) = (&self.panel, &self.fonts, self.hover_spot, &self.clock, &self.info);
            self.back.map.canvas().clipped(rect, |c| panel.draw(c, fonts, &tasks, hover, clock, info));
        }
        if self.panel.menu_open && !self.panel.menu_area().inflate(24).intersect(&rect).is_empty() {
            let (panel, fonts, hover) = (&self.panel, &self.fonts, self.hover_spot);
            self.back.map.canvas().clipped(rect, |c| panel.draw_menu(c, fonts, hover));
        }
        if self.cursor.is_none() {
            let at = self.pointer.at();
            draw_pointer(&mut self.back.map.canvas(), rect, at);
        }
        Ok(())
    }

    /// Write what the screen shows to a PPM file.
    fn screenshot(&mut self, path: &str) -> io::Result<()> {
        let mut shot = self.gpu.create(self.screen.w as u32, self.screen.h as u32)?;
        let result = self.gpu.capture(shot.id).and_then(|()| {
            // The hardware's pointer is not in the picture: draw it.
            if self.cursor.is_some() {
                let at = self.pointer.at();
                draw_pointer(&mut shot.map.canvas(), self.screen, at);
            }
            let (w, h, stride) = (self.screen.w as usize, self.screen.h as usize, shot.map.stride);
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            out.reserve(w * h * 3);
            for row in shot.map.pixels().chunks(stride).take(h) {
                for &p in &row[..w] {
                    out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
                }
            }
            File::create(path)?.write_all(&out)
        });
        self.gpu.destroy(shot)?;
        result
    }

    fn tick(&mut self) {
        let now = clock_text();
        if now != self.clock {
            self.clock = now;
            self.damage.add(self.panel.clock_area());
        }
        self.children.retain_mut(|(name, child)| match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    eprintln!("startgui: {name}: {status} (see {LOG})");
                }
                false
            }
            _ => true,
        });
    }

    fn serve(&mut self, rx: &Receiver<Msg>) -> io::Result<()> {
        self.damage.all();
        self.pointer_moved();
        while !self.quit {
            self.compose()?;
            // A held Escape is its own key if nothing follows it at once.
            let wait = if self.splitter.holding() { Duration::from_millis(30) } else { Duration::from_millis(200) };
            let mut next = match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => {
                    let pieces = self.splitter.flush();
                    self.pieces(pieces);
                    None
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // What has arrived is handled before the next frame; a flood does not starve it.
            for _ in 0..200 {
                let Some(msg) = next else { break };
                match msg {
                    Msg::Input(events) => self.input(&events),
                    Msg::InputLost(e) => return Err(io::Error::other(format!("lost the keyboard: {e}"))),
                    Msg::Connected(id, tx, stream) => {
                        self.clients.insert(id, Client { tx, stream, title: String::new(), content: None });
                    }
                    Msg::Client(id, m) => {
                        if let Err(e) = self.client(id, m) {
                            eprintln!("startgui: window {id}: {e}");
                            self.remove_client(id);
                        }
                    }
                    Msg::Gone(id) => self.remove_client(id),
                }
                next = rx.try_recv().ok();
            }
            self.tick();
        }
        Ok(())
    }

    /// Ask the programs to leave, then make sure they have.
    fn end_session(&mut self) {
        for c in self.clients.values() {
            c.send(ToClient::Close);
        }
        for _ in 0..50 {
            self.children.retain_mut(|(_, c)| !matches!(c.try_wait(), Ok(Some(_))));
            if self.children.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for (_, child) in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(RUN_FILE);
    }
}

fn draw_pointer(c: &mut Canvas, clip: Rect, (x, y): (i32, i32)) {
    let area = Rect::new(x - pointer::HOT, y - pointer::HOT, pointer::SHAPE, pointer::SHAPE).intersect(&clip);
    for py in area.y..area.bottom() {
        for px in area.x..area.right() {
            let src = pointer::pixel(px - x + pointer::HOT, py - y + pointer::HOT);
            if src >> 24 != 0 {
                let under = c.get(px, py);
                c.pixel(px, py, pointer::blend(under, src));
            }
        }
    }
}

pub fn run(programs: Vec<String>) -> io::Result<()> {
    let (tx, rx) = channel();
    let mut server = Server::new(tx)?;
    let session = match std::env::var("GUI_SESSION") {
        Ok(s) if programs.is_empty() => s.split(';').map(str::to_string).collect(),
        _ => programs,
    };
    server.start_session(session);
    let result = server.serve(&rx);
    server.end_session();
    result
}
