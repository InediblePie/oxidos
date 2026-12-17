//! Graphics (ADR 0024): the layer between programs and whatever draws.
//!
//! Programs see surfaces and a few operations (`/dev/gpu`, `gfxabi::proto`). A [`Backend`] does
//! them: [`soft`] on any framebuffer, [`intel`] on Intel Gen9 graphics. This module owns the
//! surfaces, checks and clips every request, so a backend only ever gets operations that lie
//! inside their surfaces, and moves to the software backend if the hardware stops answering.
//!
//! Nothing is touched at boot. A backend is chosen when a program first opens `/dev/gpu`, so a
//! driver problem cannot keep the machine from starting.

pub mod intel;
mod probe;
mod soft;
pub mod surface;

use crate::sync::{IrqLock, Mutex, SpinLock, WaitQueue};
use crate::vfs::{FileOps, Inode, Result};
use abi::{Errno, FileKind, Stat};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use gfxabi::{Frame, Rect};
use gfxabi::proto::{self, Created, Draw, Info, Request};
use surface::Surface;

/// Most surface memory at one time.
const MAX_SURFACE_BYTES: u64 = 768 * 1024 * 1024;
/// Most that one open file of a program that is not root's may hold.
const MAX_USER_BYTES: u64 = 128 * 1024 * 1024;
/// Largest side and distance from the origin of a scaled copy's destination.
const MAX_STRETCH: i32 = 16 * 1024;

/// The framebuffer the boot loader set up.
#[derive(Clone, Copy)]
pub struct Screen {
    pub fb: u64,
    /// Physical address of the framebuffer.
    pub phys: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub shifts: (u8, u8, u8),
}

pub fn screen() -> Option<Screen> {
    let fb = crate::boot::FRAMEBUFFER.get_response()?.framebuffers().next()?;
    (fb.bpp() == 32).then(|| Screen {
        fb: fb.addr() as u64,
        phys: fb.addr() as u64 - crate::mem::phys_to_virt(0),
        width: fb.width() as u32,
        height: fb.height() as u32,
        pitch: fb.pitch() as u32,
        shifts: (fb.red_mask_shift(), fb.green_mask_shift(), fb.blue_mask_shift()),
    })
}

/// A drawing operation, already clipped to its surfaces.
#[derive(Clone, Copy)]
pub enum Op<'a> {
    Fill { dst: &'a Surface, rect: Rect, color: u32 },
    /// `rect` is where the pixels go; they come from (`sx`, `sy`) of `src`.
    Copy { dst: &'a Surface, src: &'a Surface, rect: Rect, sx: i32, sy: i32 },
    /// `from` (inside `src`) stretched over `rect`, which may reach outside `dst` but overlaps
    /// it. `src` is another surface than `dst`.
    Blit { dst: &'a Surface, src: &'a Surface, rect: Rect, from: Rect, over: bool },
    /// The same for part of the video frame that lies (checked) in `src`'s bytes.
    Video { dst: &'a Surface, src: &'a Surface, rect: Rect, from: Rect, frame: Frame },
}

#[derive(Debug, Clone, Copy)]
pub enum Error {
    /// The backend cannot do this; nothing is wrong with it.
    Unsupported,
    /// Out of memory or address space.
    NoMemory,
    /// The hardware stopped answering. The backend is abandoned.
    Failed(&'static str),
}

/// What draws. See the module documentation for what a backend may assume.
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    /// `gfxabi::proto::caps` bits.
    fn caps(&self) -> u32;
    /// Make a surface usable in `draw`, `present` and `capture`.
    fn attach(&mut self, _s: &Surface) -> core::result::Result<(), Error> {
        Ok(())
    }
    fn detach(&mut self, _s: &Surface) {}
    /// Take over the screen.
    fn acquire(&mut self) -> core::result::Result<(), Error>;
    /// Give the screen back as the boot loader left it.
    fn release(&mut self);
    /// Do the operations in order; they are finished when this returns.
    fn draw(&mut self, ops: &[Op<'_>]) -> core::result::Result<(), Error>;
    /// Show the `damage` of a screen-sized surface. The surface may be changed again on return.
    fn present(&mut self, src: &Surface, damage: &[Rect]) -> core::result::Result<(), Error>;
    /// The flip `present` started, if the caller has yet to wait for it. It does so without the
    /// lock: others draw in the meantime.
    fn take_flip(&mut self) -> Option<intel::Flip> {
        None
    }
    /// A `CURSOR_SIZE` square picture, only for backends with `caps::CURSOR`.
    fn cursor_image(&mut self, _s: &Surface, _hot_x: i32, _hot_y: i32) -> core::result::Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn cursor_move(&mut self, _x: i32, _y: i32, _visible: bool) {}
    /// Copy what the screen shows into a screen-sized surface.
    fn capture(&mut self, dst: &Surface) -> core::result::Result<(), Error>;
    /// Lines for `/sys/gpu`.
    fn report(&self, out: &mut String);
    /// `key value` lines for `/sys/gpustat`.
    fn stats(&self, _out: &mut String) {}
    /// Set the panel's backlight (5 to 100 percent; 0 only asks). The answer is what it is,
    /// 0 if it cannot be controlled.
    fn backlight(&mut self, _percent: u32) -> u32 {
        0
    }
}

struct Owned {
    file: u64,
    surface: Arc<Surface>,
    key: u64,
}

struct Gpu {
    backend: Box<dyn Backend>,
    screen: Screen,
    /// Why this is not the hardware backend, or what became of it.
    note: String,
    /// The file that holds the screen (0 = the console does) and its process.
    owner: u64,
    owner_pid: u64,
    surfaces: BTreeMap<u32, Owned>,
    next_id: u32,
}

static GPU: Mutex<Option<Gpu>> = Mutex::new(None);
static DISPLAY_DEVICES: SpinLock<Vec<crate::pci::Device>> = SpinLock::new(Vec::new());
/// Surfaces by the key that `/dev/gpubuf` takes.
static KEYS: SpinLock<BTreeMap<u64, Arc<Surface>>> = SpinLock::new(BTreeMap::new());
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

/// Files closed, waiting for their surfaces (and screen) to be taken back.
static CLOSED: IrqLock<Vec<u64>> = IrqLock::new(Vec::new());
static FORCE_RELEASE: AtomicBool = AtomicBool::new(false);
static REAPER_WQ: WaitQueue = WaitQueue::new();
static REAPER_WORK: AtomicBool = AtomicBool::new(false);

/// Remember the display controllers and start the task that cleans up after programs.
pub fn init(devs: &[crate::pci::Device]) {
    DISPLAY_DEVICES.lock().extend(devs.iter().filter(|d| d.class == 0x03).copied());
    crate::sched::spawn("gpu", || loop {
        REAPER_WQ.wait_until_uninterruptible(|| REAPER_WORK.load(Ordering::Acquire));
        REAPER_WORK.store(false, Ordering::Release);
        if let Some(gpu) = GPU.lock().as_mut() {
            gpu.reap();
        }
    });
}

fn wake_reaper() {
    REAPER_WORK.store(true, Ordering::Release);
    REAPER_WQ.wake_all();
}

/// Ctrl-Alt-Esc: take the screen back from a program that no longer lets go. Called from the
/// keyboard interrupt.
pub fn force_release() {
    FORCE_RELEASE.store(true, Ordering::Release);
    wake_reaper();
}

/// Pick the backend: the hardware one if the display controller is known and willing.
fn start(screen: Screen) -> Gpu {
    let mut note = String::new();
    let mut backend: Option<Box<dyn Backend>> = None;
    if crate::boot::has_flag("nogpu") {
        note.push_str("hardware graphics off (nogpu)");
    } else {
        for d in DISPLAY_DEVICES.lock().clone() {
            match intel::Intel::new(&d, screen) {
                Ok(b) => backend = Some(Box::new(b)),
                Err(why) => note = alloc::format!("{:04x}:{:04x}: {why}", d.vendor, d.device),
            }
            if backend.is_some() {
                break;
            }
        }
    }
    let backend = backend.unwrap_or_else(|| Box::new(soft::Soft::new(screen)));
    crate::info!("gpu: {} backend{}{}", backend.name(), if note.is_empty() { "" } else { ": " }, note);
    Gpu { backend, screen, note, owner: 0, owner_pid: 0, surfaces: BTreeMap::new(), next_id: 1 }
}

impl Gpu {
    /// The hardware failed: carry on in software with the same surfaces.
    fn fall_back(&mut self, why: &'static str) {
        crate::warn!("gpu: {} failed ({why}); using the software backend", self.backend.name());
        self.note = alloc::format!("{} failed: {why}", self.backend.name());
        self.backend.release();
        let mut tail = String::new();
        self.backend.report(&mut tail);
        self.note.push('\n');
        self.note.push_str(&tail);
        self.backend = Box::new(soft::Soft::new(self.screen));
        if self.owner != 0 {
            let _ = self.backend.acquire();
        }
    }

    fn reap(&mut self) {
        let force = FORCE_RELEASE.swap(false, Ordering::AcqRel);
        if force && self.owner != 0 {
            crate::warn!("gpu: screen taken back from process {} (Ctrl-Alt-Esc)", self.owner_pid);
            let _ = crate::proc::send_signal(self.owner_pid, abi::sig::KILL);
            self.give_back();
        }
        let closed: Vec<u64> = core::mem::take(&mut *CLOSED.lock());
        for file in closed {
            let ids: Vec<u32> = self.surfaces.iter().filter(|(_, o)| o.file == file).map(|(&id, _)| id).collect();
            for id in ids {
                self.destroy(id);
            }
            if self.owner == file {
                self.give_back();
            }
        }
    }

    fn give_back(&mut self) {
        self.backend.release();
        self.owner = 0;
        self.owner_pid = 0;
        crate::console::resume();
    }

    fn destroy(&mut self, id: u32) {
        if let Some(o) = self.surfaces.remove(&id) {
            self.backend.detach(&o.surface);
            KEYS.lock().remove(&o.key);
        }
    }

    /// A screen-sized surface, for `present` and `capture`.
    fn full_screen(&self, id: u32) -> Result<Arc<Surface>> {
        let s = self.surfaces.get(&id).ok_or(Errno::NoEnt)?.surface.clone();
        if (s.width, s.height) != (self.screen.width, self.screen.height) {
            return Err(Errno::Inval);
        }
        Ok(s)
    }

    fn create(&mut self, file: u64, width: u32, height: u32) -> Result<Created> {
        if width == 0 || height == 0 || width > proto::MAX_SIDE || height > proto::MAX_SIDE {
            return Err(Errno::Inval);
        }
        let used: u64 = self.surfaces.values().map(|o| o.surface.size()).sum();
        let own: u64 = self.surfaces.values().filter(|o| o.file == file).map(|o| o.surface.size()).sum();
        if used + Surface::bytes_for(width, height) > MAX_SURFACE_BYTES || (!is_root() && own + Surface::bytes_for(width, height) > MAX_USER_BYTES) {
            return Err(Errno::NoMem);
        }
        let surface = Arc::new(Surface::new(width, height).ok_or(Errno::NoMem)?);
        match self.backend.attach(&surface) {
            Ok(()) => {}
            Err(Error::Failed(why)) => self.fall_back(why),
            Err(_) => return Err(Errno::NoMem),
        }
        let id = self.next_id;
        self.next_id += 1;
        let key = crate::entropy::u64() | 1;
        KEYS.lock().insert(key, surface.clone());
        let created = Created { id, stride: surface.stride, key, size: surface.size() };
        self.surfaces.insert(id, Owned { file, surface, key });
        Ok(created)
    }

    fn draw(&mut self, file: u64, draws: &[Draw]) -> Result<()> {
        let mut ops = Vec::with_capacity(draws.len());
        // Only the surfaces are borrowed by `ops`: the backend is used while they are.
        let surfaces = &self.surfaces;
        // Drawing is on the file's own surfaces: ids are easy to guess.
        let surface = |id: u32| surfaces.get(&id).filter(|o| o.file == file).map(|o| &*o.surface).ok_or(Errno::NoEnt);
        for d in draws {
            match *d {
                Draw::Fill { dst, rect, color } => {
                    let dst = surface(dst)?;
                    let rect = rect.intersect(&dst.bounds());
                    if !rect.is_empty() {
                        ops.push(Op::Fill { dst, rect, color });
                    }
                }
                Draw::Copy { dst, src, rect, sx, sy } => {
                    let (dst, src) = (surface(dst)?, surface(src)?);
                    // Clip against the source, expressed in destination coordinates.
                    let (dx, dy) = (rect.x.saturating_sub(sx), rect.y.saturating_sub(sy));
                    let r = rect.intersect(&dst.bounds()).intersect(&src.bounds().translate(dx, dy));
                    if !r.is_empty() {
                        ops.push(Op::Copy { dst, src, rect: r, sx: r.x - dx, sy: r.y - dy });
                    }
                }
                Draw::Blit { dst, src, rect, from, over } => {
                    let (dst, src) = (surface(dst)?, surface(src)?);
                    check_stretch(dst, src, rect, from, src.bounds())?;
                    if rect.intersects(&dst.bounds()) {
                        ops.push(Op::Blit { dst, src, rect, from, over });
                    }
                }
                Draw::Video { dst, src, rect, from, frame } => {
                    let (dst, src) = (surface(dst)?, surface(src)?);
                    if !frame.fits(src.size_bytes()) {
                        return Err(Errno::Inval);
                    }
                    check_stretch(dst, src, rect, from, Rect::new(0, 0, frame.width as i32, frame.height as i32))?;
                    if rect.intersects(&dst.bounds()) {
                        ops.push(Op::Video { dst, src, rect, from, frame });
                    }
                }
            }
        }
        match self.backend.draw(&ops) {
            Ok(()) => Ok(()),
            Err(Error::Failed(why)) => {
                // What the hardware managed is unknown: do all of it again in software.
                let mut soft = soft::Soft::new(self.screen);
                let done = soft.draw(&ops);
                drop(ops);
                self.fall_back(why);
                done.map_err(|_| Errno::Io)
            }
            Err(_) => Err(Errno::Io),
        }
    }

    fn present(&mut self, file: u64, id: u32, damage: &[Rect]) -> Result<()> {
        if self.owner != file {
            return Err(Errno::Acces);
        }
        let s = self.full_screen(id)?;
        let bounds = s.bounds();
        let damage: Vec<Rect> = damage.iter().map(|r| r.intersect(&bounds)).filter(|r| !r.is_empty()).collect();
        if let Err(e) = self.backend.present(&s, &damage) {
            let Error::Failed(why) = e else { return Err(Errno::Io) };
            self.fall_back(why);
            self.backend.present(&s, &[bounds]).map_err(|_| Errno::Io)?;
        }
        Ok(())
    }

    fn handle(&mut self, file: u64, req: Request) -> Result<Vec<u8>> {
        match req {
            Request::Info => {
                let mut name = [0; 24];
                let n = self.backend.name().len().min(24);
                name[..n].copy_from_slice(&self.backend.name().as_bytes()[..n]);
                let info = Info { width: self.screen.width, height: self.screen.height, caps: self.backend.caps(), name };
                return Ok(info.encode());
            }
            Request::Acquire => {
                // The screen is root's; surfaces and drawing on them are anybody's.
                if !is_root() {
                    return Err(Errno::Acces);
                }
                if self.owner != 0 && self.owner != file {
                    return Err(Errno::Again);
                }
                crate::console::suspend();
                if self.owner == 0 {
                    match self.backend.acquire() {
                        Ok(()) => {}
                        Err(Error::Failed(why)) => self.fall_back(why),
                        Err(_) => {
                            crate::console::resume();
                            return Err(Errno::Io);
                        }
                    }
                }
                self.owner = file;
                self.owner_pid = crate::proc::current().map_or(0, |p| p.pid);
            }
            Request::Create { width, height } => return Ok(self.create(file, width, height)?.encode()),
            Request::Destroy { id } => {
                if self.surfaces.get(&id).is_none_or(|o| o.file != file) {
                    return Err(Errno::NoEnt);
                }
                self.destroy(id);
            }
            Request::Draw(draws) => self.draw(file, &draws)?,
            Request::Present { id, damage } => self.present(file, id, &damage)?,
            Request::CursorImage { id, hot_x, hot_y } => {
                if self.owner != file {
                    return Err(Errno::Acces);
                }
                let s = self.surfaces.get(&id).ok_or(Errno::NoEnt)?.surface.clone();
                if (s.width, s.height) != (proto::CURSOR_SIZE, proto::CURSOR_SIZE) {
                    return Err(Errno::Inval);
                }
                self.backend.cursor_image(&s, hot_x, hot_y).map_err(|_| Errno::NoSys)?;
            }
            Request::CursorMove { x, y, visible } => {
                if self.owner != file {
                    return Err(Errno::Acces);
                }
                self.backend.cursor_move(x, y, visible);
            }
            Request::Backlight { percent } => {
                if percent != 0 && !is_root() {
                    return Err(Errno::Acces);
                }
                return Ok(self.backend.backlight(percent).to_le_bytes().to_vec());
            }
            Request::Capture { id } => {
                let s = self.full_screen(id)?;
                if let Err(e) = self.backend.capture(&s) {
                    let Error::Failed(why) = e else { return Err(Errno::Io) };
                    self.fall_back(why);
                    return Err(Errno::Io);
                }
            }
        }
        Ok(Vec::new())
    }
}

fn is_root() -> bool {
    crate::proc::current().is_some_and(|p| p.cred.lock().uid == 0)
}

/// A scaled copy must read inside its source and have a destination of sane size.
fn check_stretch(dst: &Surface, src: &Surface, rect: Rect, from: Rect, source: Rect) -> Result<()> {
    let near = |v: i32| (-MAX_STRETCH..=MAX_STRETCH).contains(&v);
    let sane = near(rect.x) && near(rect.y) && (1..=MAX_STRETCH).contains(&rect.w) && (1..=MAX_STRETCH).contains(&rect.h);
    if !sane || from.is_empty() || from.intersect(&source) != from || core::ptr::eq(dst, src) {
        return Err(Errno::Inval);
    }
    Ok(())
}

/// `/dev/gpu`.
struct GpuFile {
    id: u64,
    reply: Mutex<Vec<u8>>,
}

pub fn open() -> Arc<dyn FileOps> {
    Arc::new(GpuFile { id: NEXT_FILE.fetch_add(1, Ordering::Relaxed), reply: Mutex::new(Vec::new()) })
}

fn char_stat() -> Stat {
    Stat { kind: FileKind::Char as u32, mode: 0o600, nlink: 1, ..Stat::default() }
}

impl FileOps for GpuFile {
    fn write(&self, buf: &[u8]) -> Result<usize> {
        let req = Request::decode(buf).ok_or(Errno::Inval)?;
        let mut slot = GPU.lock();
        if slot.is_none() {
            *slot = Some(start(screen().ok_or(Errno::NoEnt)?));
        }
        let gpu = slot.as_mut().expect("just started");
        gpu.reap();
        let reply = gpu.handle(self.id, req)?;
        *self.reply.lock() = reply;
        let flip = gpu.backend.take_flip();
        drop(slot);
        // A present returns once its frame is on the screen. A flip that never happens is found
        // by the next one.
        if let Some(flip) = flip {
            let _ = flip.wait();
        }
        Ok(buf.len())
    }

    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        let reply = self.reply.lock();
        if buf.len() < reply.len() {
            return Err(Errno::Inval);
        }
        buf[..reply.len()].copy_from_slice(&reply);
        Ok(reply.len())
    }

    fn stat(&self) -> Result<Stat> {
        Ok(char_stat())
    }
}

impl Drop for GpuFile {
    fn drop(&mut self) {
        // This may run under a spin lock: only queue the work.
        CLOSED.lock().push(self.id);
        wake_reaper();
    }
}

/// `/dev/gpubuf`: write a surface's key, then `mmap` the handle.
struct BufFile {
    surface: SpinLock<Option<Arc<Surface>>>,
}

pub fn open_buf() -> Arc<dyn FileOps> {
    Arc::new(BufFile { surface: SpinLock::new(None) })
}

impl FileOps for BufFile {
    fn write(&self, buf: &[u8]) -> Result<usize> {
        let key = u64::from_le_bytes(buf.try_into().map_err(|_| Errno::Inval)?);
        let s = KEYS.lock().get(&key).cloned().ok_or(Errno::NoEnt)?;
        *self.surface.lock() = Some(s);
        Ok(buf.len())
    }

    fn mapping(&self) -> Option<(Arc<dyn Inode>, u32)> {
        let s = self.surface.lock().clone()?;
        Some((s, abi::open::READ | abi::open::WRITE))
    }

    fn stat(&self) -> Result<Stat> {
        Ok(char_stat())
    }
}

/// `/sys/gpustat`: the numbers a monitor shows. Times and counts only grow.
pub fn stat_report() -> String {
    let mut out = String::new();
    if let Some(d) = DISPLAY_DEVICES.lock().first() {
        let _ = writeln!(out, "pci {:04x}:{:04x}", d.vendor, d.device);
    }
    if let Some(s) = screen() {
        let _ = writeln!(out, "screen {}x{}", s.width, s.height);
    }
    let mut slot = GPU.lock();
    let Some(g) = slot.as_mut() else {
        out.push_str("backend none\n");
        return out;
    };
    let bytes: u64 = g.surfaces.values().map(|o| o.surface.size()).sum();
    let _ = writeln!(out, "backend {}\ncaps {}", g.backend.name(), g.backend.caps());
    let _ = writeln!(out, "surfaces {}\nsurface_kib {}", g.surfaces.len(), bytes / 1024);
    g.backend.stats(&mut out);
    out
}

/// `/sys/gpu`: the backend in use and what the hardware says.
pub fn report() -> String {
    let mut out = String::new();
    {
        let slot = GPU.lock();
        match slot.as_ref() {
            None => out.push_str("backend: none yet (no program has used /dev/gpu)\n"),
            Some(g) => {
                let bytes: u64 = g.surfaces.values().map(|o| o.surface.size()).sum();
                let _ = writeln!(out, "backend: {} caps {:#x}", g.backend.name(), g.backend.caps());
                if !g.note.is_empty() {
                    let _ = writeln!(out, "note: {}", g.note.trim_end());
                }
                let _ = writeln!(out, "owner: pid {}, {} surfaces, {} KiB", g.owner_pid, g.surfaces.len(), bytes / 1024);
                g.backend.report(&mut out);
            }
        }
    }
    probe::report(&mut out, &DISPLAY_DEVICES.lock().clone());
    out
}

/// Last words: put the firmware's picture back so a panic message can be seen. No locks.
pub fn panic_restore() {
    intel::panic_restore();
}
