//! What a program with a window and the display server say to each other, over a TCP
//! connection on the loopback interface. One connection is one window.
//!
//! The server's address and a secret are in the environment of everything it starts
//! (`GUI_DISPLAY`, `GUI_COOKIE`); pixels travel in two shared surfaces, not over the
//! connection. A program draws into the surface the server is not reading, commits it, and
//! draws the next frame once the server says the first one is on the screen.
//!
//! A message is a little-endian length (of what follows), a kind byte and the fields.

use std::io::{self, Read, Write};

/// Longest message.
pub const MAX: usize = 1024 * 1024;
/// "Put the window where you like."
pub const ANYWHERE: i32 = i32::MIN;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToServer {
    /// First, always.
    Hello { cookie: String },
    /// Open the window (`x`, `y` of its content, or [`ANYWHERE`]).
    /// `icon` is an [`crate::Icon`]'s number.
    Create { width: u32, height: u32, resizable: bool, x: i32, y: i32, icon: u32, title: String },
    /// Surface `buffer` (0 or 1) of configuration `serial` holds a finished frame.
    Commit { serial: u32, buffer: u32 },
    Title(String),
    /// Write what the screen shows to a PPM file (answered by `Done`).
    Screenshot(String),
    /// Act as if `/dev/input` had delivered this (for tests and demonstrations); kind 0 puts
    /// the pointer at (`x`, `y`).
    Inject { kind: u32, code: u32, x: i32, y: i32 },
    /// End the GUI.
    Quit,
    SetClipboard(String),
    /// Answered by [`ToClient::Clipboard`].
    GetClipboard,
    /// The preferences file has changed: tell everyone.
    PrefsChanged,
    /// Show this window alone on the whole screen, without its frame or the panel (or stop).
    Fullscreen(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToClient {
    /// The window's size and surfaces, at first and after every resize.
    Configure { serial: u32, width: u32, height: u32, stride: u32, keys: [u64; 2] },
    /// The frame committed last is on the screen; the other surface may be drawn into.
    Presented { serial: u32 },
    /// The pointer, relative to the window.
    Motion { x: i32, y: i32 },
    Button { button: u32, down: bool, x: i32, y: i32 },
    Scroll { dy: i32 },
    Leave,
    /// Bytes of terminal input typed while the window has the focus.
    Key(Vec<u8>),
    Focus(bool),
    /// The user wants the window gone.
    Close,
    Done { ok: bool, message: String },
    Clipboard(String),
    /// Read the preferences again and draw.
    Reload,
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*a)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn flag(&mut self) -> Option<bool> {
        self.take::<1>().map(|b| b[0] != 0)
    }
    fn bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
    fn text(&mut self) -> String {
        String::from_utf8_lossy(&self.bytes()).into_owned()
    }
}

struct Message(Vec<u8>);

impl Message {
    fn new(kind: u8) -> Message {
        Message(vec![0, 0, 0, 0, kind])
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }
    fn u64(self, v: u64) -> Self {
        self.u32(v as u32).u32((v >> 32) as u32)
    }
    fn flag(mut self, v: bool) -> Self {
        self.0.push(u8::from(v));
        self
    }
    fn bytes(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(&v[..v.len().min(MAX - self.0.len())]);
        self
    }
    fn end(mut self) -> Vec<u8> {
        let len = (self.0.len() - 4) as u32;
        self.0[..4].copy_from_slice(&len.to_le_bytes());
        self.0
    }
}

impl ToServer {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToServer::Hello { cookie } => Message::new(1).bytes(cookie.as_bytes()),
            ToServer::Create { width, height, resizable, x, y, icon, title } => {
                Message::new(2).u32(*width).u32(*height).flag(*resizable).i32(*x).i32(*y).u32(*icon).bytes(title.as_bytes())
            }
            ToServer::Commit { serial, buffer } => Message::new(3).u32(*serial).u32(*buffer),
            ToServer::Title(t) => Message::new(4).bytes(t.as_bytes()),
            ToServer::Screenshot(path) => Message::new(5).bytes(path.as_bytes()),
            ToServer::Inject { kind, code, x, y } => Message::new(6).u32(*kind).u32(*code).i32(*x).i32(*y),
            ToServer::Quit => Message::new(7),
            ToServer::SetClipboard(t) => Message::new(8).bytes(t.as_bytes()),
            ToServer::GetClipboard => Message::new(9),
            ToServer::PrefsChanged => Message::new(10),
            ToServer::Fullscreen(on) => Message::new(11).flag(*on),
        }
        .end()
    }

    /// Decode a message without its length.
    pub fn decode(m: &[u8]) -> Option<ToServer> {
        let (&kind, rest) = m.split_first()?;
        let mut f = Fields(rest);
        Some(match kind {
            1 => ToServer::Hello { cookie: f.text() },
            2 => ToServer::Create { width: f.u32()?, height: f.u32()?, resizable: f.flag()?, x: f.i32()?, y: f.i32()?, icon: f.u32()?, title: f.text() },
            3 => ToServer::Commit { serial: f.u32()?, buffer: f.u32()? },
            4 => ToServer::Title(f.text()),
            5 => ToServer::Screenshot(f.text()),
            6 => ToServer::Inject { kind: f.u32()?, code: f.u32()?, x: f.i32()?, y: f.i32()? },
            7 => ToServer::Quit,
            8 => ToServer::SetClipboard(f.text()),
            9 => ToServer::GetClipboard,
            10 => ToServer::PrefsChanged,
            11 => ToServer::Fullscreen(f.flag()?),
            _ => return None,
        })
    }
}

impl ToClient {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToClient::Configure { serial, width, height, stride, keys } => {
                Message::new(1).u32(*serial).u32(*width).u32(*height).u32(*stride).u64(keys[0]).u64(keys[1])
            }
            ToClient::Presented { serial } => Message::new(2).u32(*serial),
            ToClient::Motion { x, y } => Message::new(3).i32(*x).i32(*y),
            ToClient::Button { button, down, x, y } => Message::new(4).u32(*button).flag(*down).i32(*x).i32(*y),
            ToClient::Scroll { dy } => Message::new(5).i32(*dy),
            ToClient::Leave => Message::new(6),
            ToClient::Key(b) => Message::new(7).bytes(b),
            ToClient::Focus(on) => Message::new(8).flag(*on),
            ToClient::Close => Message::new(9),
            ToClient::Done { ok, message } => Message::new(10).flag(*ok).bytes(message.as_bytes()),
            ToClient::Clipboard(t) => Message::new(11).bytes(t.as_bytes()),
            ToClient::Reload => Message::new(12),
        }
        .end()
    }

    pub fn decode(m: &[u8]) -> Option<ToClient> {
        let (&kind, rest) = m.split_first()?;
        let mut f = Fields(rest);
        Some(match kind {
            1 => ToClient::Configure { serial: f.u32()?, width: f.u32()?, height: f.u32()?, stride: f.u32()?, keys: [f.u64()?, f.u64()?] },
            2 => ToClient::Presented { serial: f.u32()? },
            3 => ToClient::Motion { x: f.i32()?, y: f.i32()? },
            4 => ToClient::Button { button: f.u32()?, down: f.flag()?, x: f.i32()?, y: f.i32()? },
            5 => ToClient::Scroll { dy: f.i32()? },
            6 => ToClient::Leave,
            7 => ToClient::Key(f.bytes()),
            8 => ToClient::Focus(f.flag()?),
            9 => ToClient::Close,
            10 => ToClient::Done { ok: f.flag()?, message: f.text() },
            11 => ToClient::Clipboard(f.text()),
            12 => ToClient::Reload,
            _ => return None,
        })
    }
}

/// Read one message body. `Ok(None)` at a clean end of the stream.
pub fn receive(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0; 4];
    match r.read(&mut len)? {
        0 => return Ok(None),
        n => r.read_exact(&mut len[n..])?,
    }
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some(body))
}

pub fn send(w: &mut impl Write, message: &[u8]) -> io::Result<()> {
    w.write_all(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(m: Vec<u8>) -> Vec<u8> {
        receive(&mut &m[..]).unwrap().unwrap()
    }

    #[test]
    fn round_trips() {
        let up = [
            ToServer::Hello { cookie: "c0ffee".into() },
            ToServer::Create { width: 10, height: 20, resizable: true, x: ANYWHERE, y: -3, icon: 4, title: "t ü".into() },
            ToServer::Commit { serial: 1, buffer: 1 },
            ToServer::Title("x".into()),
            ToServer::Screenshot("/tmp/a.ppm".into()),
            ToServer::Inject { kind: 2, code: 0, x: -1, y: 1 },
            ToServer::Quit,
            ToServer::SetClipboard("a\nb".into()),
            ToServer::GetClipboard,
            ToServer::PrefsChanged,
            ToServer::Fullscreen(true),
        ];
        for m in up {
            assert_eq!(ToServer::decode(&body(m.encode())), Some(m));
        }
        let down = [
            ToClient::Configure { serial: 1, width: 2, height: 3, stride: 16, keys: [u64::MAX, 5] },
            ToClient::Presented { serial: 1 },
            ToClient::Motion { x: -1, y: 2 },
            ToClient::Button { button: 1, down: true, x: 3, y: 4 },
            ToClient::Scroll { dy: -1 },
            ToClient::Leave,
            ToClient::Key(b"\x1b[A".to_vec()),
            ToClient::Focus(true),
            ToClient::Close,
            ToClient::Done { ok: false, message: "no".into() },
            ToClient::Clipboard("c".into()),
            ToClient::Reload,
        ];
        for m in down {
            assert_eq!(ToClient::decode(&body(m.encode())), Some(m));
        }
    }

    #[test]
    fn hostile_lengths() {
        assert!(receive(&mut &u32::MAX.to_le_bytes()[..]).is_err());
        assert!(receive(&mut &[0u8, 0, 0, 0][..]).is_err());
        assert_eq!(receive(&mut &[][..]).unwrap(), None);
        assert_eq!(ToServer::decode(&[2, 1, 0]), None);
    }
}
