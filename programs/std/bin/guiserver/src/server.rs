//! The running server: it owns the screen and the input, one thread per client feeds its
//! messages into one loop, and the loop composes what changed and presents it.

use crate::damage::Damage;
use crate::keys::{Action, Piece, Splitter};
use crate::look;
use crate::pointer::{self, Pointer};
use crate::shell::{self, Command as Desk, PANEL, Popup, Shell, Spot, Task};
use crate::wm::{self, Frame, Hit, Stack, TITLE};
use gfxabi::input::{Event, button, kind};
use gfxabi::proto::{CURSOR_SIZE, Draw, caps};
use gui::device::{Gpu, Input, Surface};
use gui::prefs::{self, Prefs};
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
/// How long a notification stays.
const TOAST: Duration = Duration::from_secs(5);
/// Time for a menu to leave the screen before it is photographed.
const SETTLE: Duration = Duration::from_millis(250);
/// Without page flips nothing else limits the frame rate.
const FRAME: Duration = Duration::from_millis(16);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// A double click on a title bar that moves this far is a drag instead.
const DOUBLE_CLICK_SLOP: i32 = 6;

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
    /// `from` is where the drag began and `origin` the window then. `maximize`: the press was
    /// the second of a double click, which maximizes on release unless it turns into a drag.
    Move { id: u32, dx: i32, dy: i32, from: (i32, i32), origin: Rect, maximize: bool },
    Resize { id: u32, from: (i32, i32), size: (i32, i32), right: bool, bottom: bool },
    /// The button went down in a window's content: the pointer is its until release.
    Client { id: u32 },
    /// The volume slider's knob is being dragged.
    Volume,
}

struct Server {
    gpu: Gpu,
    back: Surface,
    wallpaper: Surface,
    /// The wallpaper without the desktop's icons, to draw them again on.
    plain: Vec<u32>,
    /// The pointer's picture, if the hardware shows it.
    cursor: Option<Surface>,
    screen: Rect,
    fonts: Fonts,
    damage: Damage,
    stack: Stack,
    clients: HashMap<u32, Client>,
    shell: Shell,
    pointer: Pointer,
    drawn_pointer: Rect,
    splitter: Splitter,
    buttons: u32,
    /// A touchpad's scrolling not yet worth a notch (120ths), and when it last moved.
    smooth: i32,
    smooth_at: Instant,
    grab: Option<Grab>,
    hover_window: Option<u32>,
    hover_button: Option<(u32, usize)>,
    hover_spot: Option<Spot>,
    focus: Option<u32>,
    last_title_click: Option<(u32, Instant)>,
    clipboard: String,
    /// Where the window being dragged would go if let go now.
    snap: Option<Rect>,
    last_icon_click: Option<(usize, Instant)>,
    /// A screenshot the user asked for, once the menu is gone.
    screenshot_due: Option<Instant>,
    toast_until: Instant,
    /// What to run once the screen has been given back: `reboot` or `poweroff`.
    after: Option<&'static str>,
    /// (busy, idle) processor time at the last reading, and when.
    load_before: (u64, u64),
    sampled: Instant,
    children: Vec<(String, Child)>,
    address: String,
    /// What programs started here are given.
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

fn epoch() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// The busy and idle time of all processors together, from `/sys/cpustat`.
fn processor_time() -> (u64, u64) {
    let text = std::fs::read_to_string("/sys/cpustat").unwrap_or_default();
    let mut total = (0, 0);
    for line in text.lines().filter(|l| l.starts_with("cpu ")) {
        let mut words = line.split_whitespace();
        while let Some(word) = words.next() {
            match word {
                "busy_ns" => total.0 += words.next().and_then(|v| v.parse().ok()).unwrap_or(0),
                "idle_ns" => total.1 += words.next().and_then(|v| v.parse().ok()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

/// Draw the chosen wallpaper: a built-in one, or an image file.
fn paint_wallpaper(canvas: &mut Canvas, fonts: &Fonts, prefs: &Prefs) {
    if prefs.wallpaper.starts_with('/') {
        match std::fs::read(&prefs.wallpaper).map_err(|e| e.to_string()).and_then(|d| picture::decode(&d).map_err(|e| e.to_string())) {
            Ok(image) => return look::picture(canvas, image.width, image.height, &image.pixels),
            Err(e) => eprintln!("startgui: {}: {e}", prefs.wallpaper),
        }
    }
    look::wallpaper(canvas, fonts, &prefs.wallpaper, PANEL);
}

/// The two secrets a client can present.
#[derive(Clone)]
struct Cookies {
    /// Given to the programs the desktop starts.
    apps: String,
    /// In the run file, which only root can read (`guictl`): may also drive the desktop.
    control: String,
}

fn client_thread(id: u32, mut stream: TcpStream, cookies: Cookies, tx: Sender<Msg>) {
    let Ok(Some(hello)) = receive(&mut stream) else { return };
    let control = match ToServer::decode(&hello) {
        Some(ToServer::Hello { cookie: c }) if c == cookies.control => true,
        Some(ToServer::Hello { cookie: c }) if c == cookies.apps => false,
        _ => return,
    };
    // Writing has a thread of its own, so a client that does not read cannot stop the server.
    let (out, rx) = channel::<Vec<u8>>();
    let Ok(mut writer) = stream.try_clone() else { return };
    let Ok(handle) = stream.try_clone() else { return };
    let refuse = out.clone();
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
        // A program may show windows, but not type into other programs' windows, write
        // files as the desktop's user (root) or end the session: it may be running what
        // came from the network.
        if !control && matches!(m, ToServer::Inject { .. } | ToServer::Screenshot(_) | ToServer::Quit) {
            let refused = ToClient::Done { ok: false, message: "only guictl, run as root, may do that".into() };
            let _ = refuse.send(refused.encode());
            continue;
        }
        if tx.send(Msg::Client(id, m)).is_err() {
            return;
        }
    }
    let _ = tx.send(Msg::Gone(id));
}

fn listen(cookies: Cookies, tx: Sender<Msg>) -> io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?.to_string();
    std::thread::spawn(move || {
        for (id, stream) in (1u32..).zip(listener.incoming()) {
            let Ok(stream) = stream else { continue };
            let _ = stream.set_nodelay(true);
            let (cookies, tx) = (cookies.clone(), tx.clone());
            std::thread::spawn(move || client_thread(id, stream, cookies, tx));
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
        let wallpaper = gpu.create(w, h)?;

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

        let cookies = Cookies { apps: random_cookie()?, control: random_cookie()? };
        let cookie = cookies.apps.clone();
        let control = cookies.control.clone();
        let address = listen(cookies, tx.clone())?;
        // Root can attach from a login elsewhere (guictl).
        // Closed to others before the secret is in it.
        File::create(RUN_FILE)?;
        std::os::rustos::fs::chmod(RUN_FILE, 0o600)?;
        std::fs::write(RUN_FILE, format!("{address} {control}\n"))?;
        read_input(Input::open()?, tx);

        let info = format!("{}  {w}x{h}", gpu.info.name());
        prefs::reload();
        let mut shell = Shell::new(screen, prefs::current(), info);
        shell.now = epoch();
        let mut pointer = Pointer::new(screen);
        pointer.set_speed(shell.prefs.pointer_speed);
        let mut server = Server {
            back,
            wallpaper,
            cursor,
            screen,
            fonts,
            damage: Damage::new(screen),
            stack: Stack::default(),
            clients: HashMap::new(),
            plain: Vec::new(),
            shell,
            pointer,
            drawn_pointer: Rect::default(),
            splitter: Splitter::default(),
            buttons: 0,
            smooth: 0,
            smooth_at: Instant::now(),
            grab: None,
            hover_window: None,
            hover_button: None,
            hover_spot: None,
            focus: None,
            last_title_click: None,
            clipboard: String::new(),
            snap: None,
            last_icon_click: None,
            screenshot_due: None,
            toast_until: Instant::now(),
            after: None,
            load_before: processor_time(),
            sampled: Instant::now(),
            children: Vec::new(),
            address,
            cookie,
            quit: false,
            presented_at: Instant::now(),
            frames: 0,
            gpu,
        };
        server.new_wallpaper();
        Ok(server)
    }

    fn new_wallpaper(&mut self) {
        paint_wallpaper(&mut self.wallpaper.map.canvas(), &self.fonts, &self.shell.prefs);
        self.plain = self.wallpaper.map.pixels().to_vec();
        self.draw_icons();
        self.damage.all();
    }

    /// The icons are part of the wallpaper's surface: draw them on a clean copy.
    fn draw_icons(&mut self) {
        self.wallpaper.map.pixels_mut().copy_from_slice(&self.plain);
        self.shell.draw_icons(&mut self.wallpaper.map.canvas(), &self.fonts);
        self.damage.add(Rect::new(0, 0, 240, self.screen.h - PANEL));
    }

    /// The preferences file has changed.
    fn apply_prefs(&mut self) {
        prefs::reload();
        let new = prefs::current();
        let repaint = new.wallpaper != self.shell.prefs.wallpaper;
        self.shell.prefs = new;
        self.pointer.set_speed(self.shell.prefs.pointer_speed);
        if repaint {
            self.new_wallpaper();
        }
        for c in self.clients.values() {
            c.send(ToClient::Reload);
        }
        self.damage.all();
    }

    fn notify(&mut self, text: String) {
        self.shell.toast = Some(text);
        self.toast_until = Instant::now() + TOAST;
        self.damage.add(self.shell.toast_area().inflate(24));
    }

    /// The screen without the panel.
    fn work_area(&self) -> Rect {
        Rect::new(0, 0, self.screen.w, self.screen.h - PANEL)
    }

    fn launch(&mut self, command: &str, position: Option<Rect>) {
        let mut words = command.split_whitespace();
        let Some(program) = words.next() else { return };
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
        let mut cmd = Command::new(program);
        cmd.args(words).env("GUI_DISPLAY", &self.address).env("GUI_COOKIE", &self.cookie).env("HOME", &home).stdin(Stdio::null());
        if std::path::Path::new(&home).is_dir() {
            cmd.current_dir(&home);
        }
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
            Err(e) => {
                eprintln!("startgui: {program}: {e}");
                self.notify(format!("Cannot start {program}: {e}"));
            }
        }
    }

    /// Start what was asked for; with nothing named the desktop is left empty.
    fn start_session(&mut self, programs: Vec<String>) {
        for p in programs {
            self.launch(&p, None);
        }
    }

    fn damage_frame(&mut self, id: u32) {
        if let Some(f) = self.stack.get(id) {
            self.damage.add(f.extent());
        }
    }

    fn damage_panel(&mut self) {
        self.damage.add(self.shell.panel());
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

    #[allow(clippy::too_many_arguments)]
    fn create_window(&mut self, id: u32, w: u32, h: u32, resizable: bool, x: i32, y: i32, icon: u32, title: String) -> io::Result<()> {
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
        self.stack.add(Frame { id, content: rect, resizable, minimized: false, restore: None, fullscreen: None, icon: gui::Icon::from_number(icon) });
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
        if !f.resizable || f.fullscreen.is_some() {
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

    /// Give a window the whole screen, without its frame or the panel, or put it back.
    fn set_fullscreen(&mut self, id: u32, on: bool) {
        let screen = self.screen;
        let Some(f) = self.stack.get_mut(id) else { return };
        if !f.resizable || f.fullscreen.is_some() == on {
            return;
        }
        let old = f.extent();
        let target = match f.fullscreen.take() {
            Some(back) => back,
            None => {
                f.fullscreen = Some(f.content);
                screen
            }
        };
        (f.content.x, f.content.y) = (target.x, target.y);
        self.damage.add(old);
        self.resize(id, target.w, target.h);
        self.damage_frame(id);
        self.damage_panel();
    }

    /// The panel or a popup under a point. A window with the whole screen hides the panel.
    fn shell_at(&self, x: i32, y: i32, tasks: &[Task]) -> Option<Spot> {
        if self.stack.covers_panel() && self.shell.popup == Popup::None {
            return None;
        }
        self.shell.at(x, y, tasks)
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
                icon: f.icon,
                focused: self.focus == Some(f.id),
                minimized: f.minimized,
            })
            .collect();
        // In the order they were opened, not the stacking order.
        tasks.sort_by_key(|t| t.id);
        tasks
    }

    fn run_command(&mut self, command: Desk) {
        match command {
            Desk::Run(program) => self.launch(program, None),
            Desk::Screenshot => self.screenshot_due = Some(Instant::now() + SETTLE),
            Desk::LogOut => self.quit = true,
            Desk::Restart => (self.after, self.quit) = (Some("reboot"), true),
            Desk::ShutDown => (self.after, self.quit) = (Some("poweroff"), true),
        }
    }

    fn set_popup(&mut self, popup: Popup) {
        if popup == self.shell.popup {
            return;
        }
        self.damage.add(self.shell.popup_area());
        self.shell.popup = popup;
        self.damage.add(self.shell.popup_area());
        self.damage_panel();
    }

    fn close_popup(&mut self) {
        self.set_popup(Popup::None);
    }

    fn to_window(&self, id: u32, x: i32, y: i32) -> (i32, i32) {
        self.stack.get(id).map_or((x, y), |f| (x - f.content.x, y - f.content.y))
    }

    fn moved(&mut self) {
        let (x, y) = self.pointer.at();
        match self.grab {
            Some(Grab::Move { id, mut dx, dy, from, origin, maximize }) => {
                if maximize {
                    if (x - from.0).abs() + (y - from.1).abs() < DOUBLE_CLICK_SLOP {
                        return;
                    }
                    self.grab = Some(Grab::Move { id, dx, dy, from, origin, maximize: false });
                }
                let area = self.work_area();
                // A maximized window comes loose once it is really dragged.
                if let Some(f) = self.stack.get_mut(id)
                    && let Some(back) = f.restore
                {
                    if (x - from.0).abs() + (y - from.1).abs() < 12 {
                        return;
                    }
                    f.restore = None;
                    let old = f.extent();
                    // The pointer stays the same part of the way along the title bar.
                    dx = (i64::from(dx) * i64::from(back.w) / i64::from(f.content.w.max(1))) as i32;
                    (f.content.x, f.content.y) = (x - dx, y - dy);
                    self.damage.add(old);
                    self.damage_frame(id);
                    self.resize(id, back.w, back.h);
                    self.grab = Some(Grab::Move { id, dx, dy, from, origin: back, maximize: false });
                }
                let snap = self.stack.get(id).filter(|f| f.resizable).and_then(|_| wm::snap(area, x, y));
                self.set_snap(snap);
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
            Some(Grab::Volume) => self.set_volume(self.shell.volume_at(x), None),
            None => self.hover(x, y),
        }
    }

    fn set_snap(&mut self, snap: Option<Rect>) {
        if snap == self.snap {
            return;
        }
        for r in [self.snap, snap].into_iter().flatten() {
            self.damage.add(Rect::new(r.x, r.y - TITLE, r.w, r.h + TITLE));
        }
        self.snap = snap;
    }

    /// The pointer moved with no button held: update what is highlighted.
    fn hover(&mut self, x: i32, y: i32) {
        let tasks = self.tasks();
        let spot = self.shell_at(x, y, &tasks);
        if spot != self.hover_spot {
            self.hover_spot = spot;
            self.damage_panel();
            self.damage.add(self.shell.popup_area());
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
        if let Some(spot) = self.shell_at(x, y, &tasks) {
            if code == button::LEFT {
                if spot == Spot::VolumeSlider {
                    // The knob jumps to the pointer, which then drags it.
                    self.grab = Some(Grab::Volume);
                    self.set_volume(self.shell.volume_at(x), Some(false));
                } else {
                    self.clicked(spot);
                }
            }
            return;
        }
        self.close_popup();
        let Some((id, hit)) = self.stack.at(x, y) else { return self.desktop_pressed(code, x, y) };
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
                let maximize = self.last_title_click.is_some_and(|(i, t)| i == id && t.elapsed() < DOUBLE_CLICK);
                self.last_title_click = (!maximize).then(|| (id, Instant::now()));
                if let Some(f) = self.stack.get(id) {
                    self.grab = Some(Grab::Move { id, dx: x - f.content.x, dy: y - f.content.y, from: (x, y), origin: f.content, maximize });
                }
            }
            Hit::Resize { right, bottom } => {
                if let Some(f) = self.stack.get(id) {
                    self.grab = Some(Grab::Resize { id, from: (x, y), size: (f.content.w, f.content.h), right, bottom });
                }
            }
        }
    }

    /// Take the master volume as the kernel has it (another program may have changed it).
    fn read_volume(&mut self) {
        if let Ok(text) = std::fs::read_to_string("/dev/audioctl") {
            let (volume, muted) = shell::audio_settings(&text);
            if (volume, muted) != (self.shell.volume, self.shell.muted) {
                (self.shell.volume, self.shell.muted) = (volume, muted);
                self.damage_panel();
                self.damage.add(self.shell.popup_area());
            }
        }
    }

    /// Set the master volume (0 to 100) and, if given, the mute switch. Turning the volume up
    /// ends a mute: a slider that moves in silence would only puzzle.
    fn set_volume(&mut self, volume: u32, muted: Option<bool>) {
        let volume = volume.min(100);
        let muted = muted.unwrap_or(self.shell.muted && volume == self.shell.volume);
        if (volume, muted) == (self.shell.volume, self.shell.muted) {
            return;
        }
        (self.shell.volume, self.shell.muted) = (volume, muted);
        if let Err(e) = std::fs::write("/dev/audioctl", format!("volume {volume}\nmute {}\n", if muted { "on" } else { "off" })) {
            eprintln!("startgui: volume: {e}");
        }
        self.damage_panel();
        self.damage.add(self.shell.popup_area());
    }

    /// A click on the panel or in a popup.
    fn clicked(&mut self, spot: Spot) {
        let toggle = |open: bool, popup: Popup| if open { Popup::None } else { popup };
        match spot {
            Spot::Launcher => {
                let open = matches!(self.shell.popup, Popup::Start(_));
                self.set_popup(toggle(open, Popup::Start(None)));
            }
            Spot::Clock => {
                let open = matches!(self.shell.popup, Popup::Calendar(_));
                self.set_popup(toggle(open, Popup::Calendar(0)));
            }
            Spot::CalendarTurn(by) => {
                if let Popup::Calendar(offset) = self.shell.popup {
                    self.set_popup(Popup::Calendar(offset + by));
                }
            }
            Spot::Network => {
                self.close_popup();
                self.launch("gsettings network", None);
            }
            Spot::Volume => {
                let open = self.shell.popup == Popup::Volume;
                self.read_volume();
                self.set_popup(toggle(open, Popup::Volume));
            }
            Spot::VolumeMute => self.set_volume(self.shell.volume, Some(!self.shell.muted)),
            Spot::VolumeSlider => {}
            Spot::Cpu => {
                self.close_popup();
                self.launch("gmon performance", None);
            }
            Spot::Window(id) => {
                self.close_popup();
                if self.focus == Some(id) {
                    self.minimize(id);
                } else {
                    self.raise(id);
                }
            }
            Spot::Pinned(_) | Spot::App(_) | Spot::Session(_) | Spot::Context(_) => match self.shell.choose(spot) {
                Some(command) => {
                    self.close_popup();
                    self.run_command(command);
                }
                // It asks to be clicked again.
                None => self.damage.add(self.shell.popup_area()),
            },
            Spot::Background => {}
        }
    }

    /// A press on the wallpaper: icons and the right button's menu.
    fn desktop_pressed(&mut self, code: u32, x: i32, y: i32) {
        if code == button::RIGHT {
            return self.set_popup(Popup::Context(x, y));
        }
        if code != button::LEFT {
            return;
        }
        let icon = self.shell.icon_at(x, y);
        let again = icon.is_some_and(|i| self.last_icon_click.is_some_and(|(j, t)| i == j && t.elapsed() < DOUBLE_CLICK));
        self.last_icon_click = icon.filter(|_| !again).map(|i| (i, Instant::now()));
        if icon != self.shell.selected_icon {
            self.shell.selected_icon = icon;
            self.draw_icons();
        }
        if let Some(i) = icon.filter(|_| again) {
            self.run_command(self.shell.icon_command(i));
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
            if let Some(Grab::Move { id, origin, .. }) = self.grab
                && let Some(to) = self.snap
            {
                self.set_snap(None);
                if let Some(f) = self.stack.get_mut(id) {
                    let old = f.extent();
                    f.restore = Some(origin);
                    (f.content.x, f.content.y) = (to.x, to.y);
                    self.damage.add(old);
                    self.damage_frame(id);
                    self.resize(id, to.w, to.h);
                }
            }
            if let Some(Grab::Move { id, maximize: true, .. }) = self.grab {
                self.maximize(id);
            }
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
            Action::Files => self.launch("gfiles", None),
            Action::Screenshot => self.screenshot_due = Some(Instant::now()),
            Action::Quit => self.quit = true,
        }
    }

    fn pieces(&mut self, pieces: Vec<Piece>) {
        for p in pieces {
            match p {
                Piece::Do(a) => self.action(a),
                Piece::Keys(k) => {
                    if self.shell.popup != Popup::None && k == [0x1b] {
                        self.close_popup();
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
                kind::SCROLL => self.wheel(e.y),
                kind::SCROLL_SMOOTH => {
                    // Two fingers moved `e.y` 120ths of a notch down the pad. Natural scrolling
                    // is the page following the fingers: they go down, the page goes down, and
                    // what was above comes into view, which is scrolling *up*.
                    if self.smooth_at.elapsed() > Duration::from_millis(250) {
                        self.smooth = 0;
                    }
                    self.smooth_at = Instant::now();
                    self.smooth += if self.shell.prefs.natural_scroll { -e.y } else { e.y };
                    let notches = self.smooth / 120;
                    self.smooth -= notches * 120;
                    if notches != 0 {
                        self.wheel(notches);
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

    /// The wheel (or a touchpad's scrolling) turned by `notches`, positive towards the user (down).
    fn wheel(&mut self, notches: i32) {
        let (x, y) = self.pointer.at();
        let tasks = self.tasks();
        // Over the speaker (or its popup) it turns the volume.
        let over_popup = self.shell.popup == Popup::Volume && self.shell.volume_area().contains(x, y);
        if over_popup || self.shell_at(x, y, &tasks) == Some(Spot::Volume) {
            self.read_volume();
            self.set_volume((self.shell.volume as i32 - notches * 5).clamp(0, 100) as u32, None);
        } else if let Some((id, Hit::Content)) = self.stack.at(x, y)
            && let Some(c) = self.clients.get(&id)
        {
            c.send(ToClient::Scroll { dy: notches });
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
            ToServer::Create { width, height, resizable, x, y, icon, title } => self.create_window(id, width, height, resizable, x, y, icon, title)?,
            ToServer::SetClipboard(text) => self.clipboard = text,
            ToServer::GetClipboard => {
                if let Some(c) = self.clients.get(&id) {
                    c.send(ToClient::Clipboard(self.clipboard.clone()));
                }
            }
            ToServer::PrefsChanged => self.apply_prefs(),
            ToServer::Fullscreen(on) => self.set_fullscreen(id, on),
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
            if cover != Some(f.id) && f.fullscreen.is_none() {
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

        let panel_shown = !self.stack.covers_panel();
        let (shell, fonts, hover, snap) = (&self.shell, &self.fonts, self.hover_spot, self.snap);
        self.back.map.canvas().clipped(rect, |c| {
            if let Some(s) = snap {
                let outline = Rect::new(s.x + 6, s.y - TITLE + 6, s.w - 12, s.h + TITLE - 12);
                c.rounded(outline, 12, gui::canvas::fade(theme::accent(), 60));
                c.outline(outline, 12, theme::accent());
            }
            if panel_shown && !shell.panel().intersect(&rect).is_empty() {
                shell.draw_panel(c, fonts, &tasks, hover);
            }
            if !shell.popup_area().intersect(&rect).is_empty() {
                shell.draw_popup(c, fonts, hover);
            }
            if !shell.toast_area().inflate(24).intersect(&rect).is_empty() {
                shell.draw_toast(c, fonts);
            }
        });
        if self.cursor.is_none() {
            let at = self.pointer.at();
            draw_pointer(&mut self.back.map.canvas(), rect, at);
        }
        Ok(())
    }

    /// What the screen shows, as (width, height, pixels).
    fn picture_of_screen(&mut self) -> io::Result<(usize, usize, Vec<u32>)> {
        let mut shot = self.gpu.create(self.screen.w as u32, self.screen.h as u32)?;
        let result = self.gpu.capture(shot.id).map(|()| {
            // The hardware's pointer is not in the picture: draw it.
            if self.cursor.is_some() {
                let at = self.pointer.at();
                draw_pointer(&mut shot.map.canvas(), self.screen, at);
            }
            let (w, h, stride) = (self.screen.w as usize, self.screen.h as usize, shot.map.stride);
            let mut out = Vec::with_capacity(w * h);
            for row in shot.map.pixels().chunks(stride).take(h) {
                out.extend_from_slice(&row[..w]);
            }
            (w, h, out)
        });
        self.gpu.destroy(shot)?;
        result
    }

    /// Write what the screen shows to a file: PPM if it is named `.ppm`, else PNG.
    fn screenshot(&mut self, path: &str) -> io::Result<()> {
        let (w, h, pixels) = self.picture_of_screen()?;
        write_picture(path, w, h, &pixels)
    }

    /// The screenshot the user asked for, saved among their pictures. Packing it takes a while,
    /// so another thread does that.
    fn save_screenshot(&mut self) {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
        let dir = format!("{home}/Pictures");
        let t = self.shell.prefs.local(epoch());
        let path = format!("{dir}/screenshot-{:04}-{:02}-{:02}-{:02}{:02}{:02}.png", t.year, t.month, t.day, t.hour, t.minute, t.second);
        match std::fs::create_dir_all(&dir).and_then(|()| self.picture_of_screen()) {
            Ok((w, h, pixels)) => {
                self.notify(format!("Screenshot saved in {dir}"));
                std::thread::spawn(move || {
                    if let Err(e) = write_picture(&path, w, h, &pixels) {
                        eprintln!("startgui: {path}: {e}");
                    }
                });
            }
            Err(e) => self.notify(format!("Screenshot failed: {e}")),
        }
    }

    fn tick(&mut self) -> io::Result<()> {
        let now = epoch();
        if now != self.shell.now {
            let p = &self.shell.prefs;
            let changed = p.time_of_day(&p.local(now)) != p.time_of_day(&p.local(self.shell.now));
            self.shell.now = now;
            if changed {
                self.damage.add(self.shell.tray_area());
                if let Popup::Calendar(_) = self.shell.popup {
                    self.damage.add(self.shell.popup_area());
                }
            }
        }
        if self.sampled.elapsed() >= Duration::from_secs(1) {
            self.sampled = Instant::now();
            let total = processor_time();
            let (busy, idle) = (total.0.saturating_sub(self.load_before.0), total.1.saturating_sub(self.load_before.1));
            self.load_before = total;
            self.shell.load.push_back(busy as f32 / (busy + idle).max(1) as f32);
            if self.shell.load.len() > shell::HISTORY {
                self.shell.load.pop_front();
            }
            self.shell.network = shell::network(&std::fs::read_to_string("/sys/net").unwrap_or_default());
            if self.grab.is_none() {
                self.read_volume();
            }
            self.damage.add(self.shell.tray_area());
        }
        if self.shell.toast.is_some() && Instant::now() >= self.toast_until {
            self.damage.add(self.shell.toast_area().inflate(24));
            self.shell.toast = None;
        }
        if self.screenshot_due.is_some_and(|t| Instant::now() >= t) {
            self.screenshot_due = None;
            // What has just changed is part of the picture.
            self.compose()?;
            self.save_screenshot();
        }
        let mut failed = None;
        self.children.retain_mut(|(name, child)| match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    eprintln!("startgui: {name}: {status} (see {LOG})");
                    failed = Some(format!("{name} stopped with an error (see {LOG})"));
                }
                false
            }
            _ => true,
        });
        if let Some(text) = failed {
            self.notify(text);
        }
        Ok(())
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
            self.tick()?;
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

fn write_picture(path: &str, w: usize, h: usize, pixels: &[u32]) -> io::Result<()> {
    let data = if path.ends_with(".ppm") {
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        out.reserve(w * h * 3);
        for &p in pixels {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        out
    } else {
        picture::encode(pixels, w, h, w)
    };
    File::create(path)?.write_all(&data)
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
    let after = server.after;
    // The screen goes back to the console before the machine goes down.
    drop(server);
    if let Some(program) = after {
        Command::new(program).status()?;
    }
    result
}
