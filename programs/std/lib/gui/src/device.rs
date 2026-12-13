//! The graphics and input devices: what the display server (and graphics tools) build on.
//! Programs with windows do not use this; they talk to the display server.

use gfxabi::Rect;
use gfxabi::input::Event;
use gfxabi::proto::{Created, Draw, Info, MAX_OPS, Request};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::rustos::mem;

/// A surface mapped into this process.
pub struct Mapping {
    pixels: *mut u32,
    bytes: usize,
    pub width: u32,
    pub height: u32,
    /// Pixels from one row to the next.
    pub stride: usize,
}

// SAFETY: the mapping is plain memory that belongs to this value.
unsafe impl Send for Mapping {}

impl Mapping {
    /// Map the surface that `key` names (from [`Gpu::create`], possibly in another process).
    pub fn open(key: u64, width: u32, height: u32, stride_bytes: u32) -> io::Result<Mapping> {
        let stride = stride_bytes as usize / 4;
        if width == 0 || height == 0 || (width as usize) > stride {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut file = OpenOptions::new().read(true).write(true).open("/dev/gpubuf")?;
        file.write_all(&key.to_le_bytes())?;
        let bytes = (stride_bytes as usize * height as usize).next_multiple_of(4096);
        // SAFETY: a shared mapping of a surface, as long as the surface is.
        let p = unsafe { mem::map_file(&file, 0, bytes, mem::PROT_READ | mem::PROT_WRITE, true)? };
        Ok(Mapping { pixels: p.cast(), bytes, width, height, stride })
    }

    /// The pixels, `stride` per row. The GPU writes them only during a request made by the same
    /// program, which is over when the request returns.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: the mapping holds `stride * height` pixels and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.pixels, self.stride * self.height as usize) }
    }

    pub fn pixels(&self) -> &[u32] {
        // SAFETY: as in `pixels_mut`.
        unsafe { std::slice::from_raw_parts(self.pixels, self.stride * self.height as usize) }
    }

    pub fn canvas(&mut self) -> crate::canvas::Canvas<'_> {
        let (w, h, stride) = (self.width as i32, self.height as i32, self.stride);
        crate::canvas::Canvas::new(self.pixels_mut(), w, h, stride)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping is ours and the borrow checker ended every use of it.
        let _ = unsafe { mem::unmap(self.pixels.cast(), self.bytes) };
    }
}

/// A surface this process made: its id (for requests), its key (to share it) and its pixels.
pub struct Surface {
    pub id: u32,
    pub key: u64,
    pub map: Mapping,
}

impl Surface {
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.map.width as i32, self.map.height as i32)
    }
    pub fn stride_bytes(&self) -> u32 {
        self.map.stride as u32 * 4
    }
}

/// `/dev/gpu`.
pub struct Gpu {
    file: File,
    pub info: Info,
}

impl Gpu {
    pub fn open() -> io::Result<Gpu> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/gpu")?;
        let info = Info { width: 0, height: 0, caps: 0, name: [0; 24] };
        let mut gpu = Gpu { file, info };
        gpu.info = Info::decode(&gpu.ask(&Request::Info)?).ok_or(io::ErrorKind::InvalidData)?;
        Ok(gpu)
    }

    fn send(&mut self, r: &Request) -> io::Result<()> {
        let bytes = r.encode();
        if self.file.write(&bytes)? != bytes.len() {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        Ok(())
    }

    fn ask(&mut self, r: &Request) -> io::Result<Vec<u8>> {
        self.send(r)?;
        let mut reply = vec![0; 64];
        let n = self.file.read(&mut reply)?;
        reply.truncate(n);
        Ok(reply)
    }

    /// Take the screen. Another owner gives `WouldBlock`.
    pub fn acquire(&mut self) -> io::Result<()> {
        self.send(&Request::Acquire)
    }

    pub fn create(&mut self, width: u32, height: u32) -> io::Result<Surface> {
        let c = Created::decode(&self.ask(&Request::Create { width, height })?).ok_or(io::ErrorKind::InvalidData)?;
        let map = Mapping::open(c.key, width, height, c.stride)?;
        Ok(Surface { id: c.id, key: c.key, map })
    }

    pub fn destroy(&mut self, surface: Surface) -> io::Result<()> {
        let id = surface.id;
        drop(surface);
        self.send(&Request::Destroy { id })
    }

    /// Fills and copies, in order; done when this returns.
    pub fn draw(&mut self, ops: &[Draw]) -> io::Result<()> {
        for chunk in ops.chunks(MAX_OPS) {
            self.send(&Request::Draw(chunk.to_vec()))?;
        }
        Ok(())
    }

    /// Show the damaged parts of a screen-sized surface; returns once they are on screen (with
    /// hardware: at a vertical blank).
    pub fn present(&mut self, surface: u32, damage: &[Rect]) -> io::Result<()> {
        let damage = if damage.len() > MAX_OPS {
            vec![damage.iter().fold(Rect::default(), |a, r| a.union(r))]
        } else {
            damage.to_vec()
        };
        self.send(&Request::Present { id: surface, damage })
    }

    pub fn cursor_image(&mut self, surface: u32, hot_x: i32, hot_y: i32) -> io::Result<()> {
        self.send(&Request::CursorImage { id: surface, hot_x, hot_y })
    }

    pub fn cursor_move(&mut self, x: i32, y: i32, visible: bool) -> io::Result<()> {
        self.send(&Request::CursorMove { x, y, visible })
    }

    /// Set the panel's backlight to `percent` (0 only asks); the answer is what it is now, or
    /// 0 if it cannot be changed. This does not need the screen to be ours.
    pub fn backlight(&mut self, percent: u32) -> io::Result<u32> {
        let reply = self.ask(&Request::Backlight { percent })?;
        Ok(u32::from_le_bytes(reply.try_into().map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?))
    }

    /// Copy what the screen shows (without a hardware cursor) into a screen-sized surface.
    pub fn capture(&mut self, surface: u32) -> io::Result<()> {
        self.send(&Request::Capture { id: surface })
    }
}

/// `/dev/input`: holding it takes the keyboard from the console.
pub struct Input {
    file: File,
}

impl Input {
    pub fn open() -> io::Result<Input> {
        Ok(Input { file: File::open("/dev/input")? })
    }

    /// Wait for events. `WouldBlock` if another program holds the input.
    pub fn read(&mut self) -> io::Result<Vec<Event>> {
        let mut buf = [0u8; Event::SIZE * 64];
        let n = self.file.read(&mut buf)?;
        Ok(buf[..n].chunks_exact(Event::SIZE).map(|c| Event::from_bytes(c.try_into().expect("event size"))).collect())
    }
}
