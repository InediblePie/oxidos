#![cfg_attr(not(test), no_std)]
//! The server's side of the Telnet protocol (RFC 854, 855, 857, 858, 1073), as pure logic for
//! `telnetd` (ADR 0021): what the client sent becomes terminal input, window sizes and replies;
//! what the terminal wrote becomes bytes for the wire.
//!
//! The server offers to echo and to suppress go-ahead (so the client sends each key as it is
//! typed) and asks for the window size. Every other option is refused.

extern crate alloc;
use alloc::vec::Vec;

pub const IAC: u8 = 255;
pub const DONT: u8 = 254;
pub const DO: u8 = 253;
pub const WONT: u8 = 252;
pub const WILL: u8 = 251;
pub const SB: u8 = 250;
pub const EL: u8 = 248;
pub const EC: u8 = 247;
pub const AYT: u8 = 246;
pub const IP: u8 = 244;
pub const NOP: u8 = 241;
pub const SE: u8 = 240;

pub const OPT_ECHO: u8 = 1;
pub const OPT_SGA: u8 = 3;
pub const OPT_NAWS: u8 = 31;

/// More than any subnegotiation understood here needs; the rest of a longer one is dropped.
const SB_MAX: usize = 16;

/// One side of one option.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Side {
    #[default]
    Off,
    /// We asked and have no answer yet: the answer must not be answered.
    Asked,
    On,
}

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Data,
    /// After `IAC`.
    Command,
    /// After `IAC WILL` and the like.
    Option(u8),
    /// Inside `IAC SB ... IAC SE`.
    Sub,
    /// After `IAC` inside a subnegotiation.
    SubCommand,
}

#[derive(Default)]
pub struct Server {
    state: State,
    sub: Vec<u8>,
    /// The last byte received was a carriage return: a following NUL or LF belongs to it.
    cr_in: bool,
    /// The last byte sent was a carriage return not yet followed by anything.
    cr_out: bool,
    echo: Side,
    sga_us: Side,
    sga_them: Side,
    naws: Side,
}

impl Server {
    pub fn new() -> Server {
        Server::default()
    }

    /// What to send as soon as the connection is open.
    pub fn greeting(&mut self) -> Vec<u8> {
        (self.echo, self.sga_us, self.sga_them, self.naws) = (Side::Asked, Side::Asked, Side::Asked, Side::Asked);
        [[IAC, WILL, OPT_ECHO], [IAC, WILL, OPT_SGA], [IAC, DO, OPT_SGA], [IAC, DO, OPT_NAWS]].concat()
    }

    /// Take bytes from the client. Terminal input is appended to `input`, protocol answers to
    /// `reply` (which goes straight to the wire). Returns `(columns, rows)` if the client
    /// reported its window size; the last report wins.
    pub fn receive(&mut self, data: &[u8], input: &mut Vec<u8>, reply: &mut Vec<u8>) -> Option<(u16, u16)> {
        let mut size = None;
        for &b in data {
            self.state = match self.state {
                State::Data if b == IAC => State::Command,
                State::Data => {
                    // Enter arrives as CR NUL or CR LF.
                    if !(self.cr_in && (b == 0 || b == b'\n')) {
                        input.push(b);
                    }
                    self.cr_in = b == b'\r';
                    State::Data
                }
                State::Command => match b {
                    IAC => {
                        input.push(IAC);
                        self.cr_in = false;
                        State::Data
                    }
                    WILL | WONT | DO | DONT => State::Option(b),
                    SB => {
                        self.sub.clear();
                        State::Sub
                    }
                    IP => {
                        input.push(0x03);
                        State::Data
                    }
                    EC => {
                        input.push(0x7f);
                        State::Data
                    }
                    EL => {
                        input.push(0x15);
                        State::Data
                    }
                    AYT => {
                        self.answer(reply, b"\r\n[yes]\r\n");
                        State::Data
                    }
                    _ => State::Data,
                },
                State::Option(verb) => {
                    self.negotiate(verb, b, reply);
                    State::Data
                }
                State::Sub if b == IAC => State::SubCommand,
                State::Sub => {
                    self.push_sub(b);
                    State::Sub
                }
                State::SubCommand => match b {
                    IAC => {
                        self.push_sub(IAC);
                        State::Sub
                    }
                    _ => {
                        if let [OPT_NAWS, a, b, c, d] = self.sub[..] {
                            let (cols, rows) = (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
                            // 0 means "not saying".
                            if cols != 0 && rows != 0 {
                                size = Some((cols, rows));
                            }
                        }
                        State::Data
                    }
                },
            };
        }
        size
    }

    /// Encode terminal output for the wire.
    pub fn send(&mut self, data: &[u8], wire: &mut Vec<u8>) {
        for &b in data {
            // A bare carriage return is sent as CR NUL.
            if self.cr_out && b != b'\n' {
                wire.push(0);
            }
            if b == IAC {
                wire.push(IAC);
            }
            wire.push(b);
            self.cr_out = b == b'\r';
        }
    }

    /// Something harmless to send on an idle connection, so that a peer that has gone away is
    /// noticed (TCP only gives up on data that is not acknowledged).
    pub fn keepalive(&mut self, wire: &mut Vec<u8>) {
        self.answer(wire, &[IAC, NOP]);
    }

    /// Append protocol bytes, after completing a pending carriage return.
    fn answer(&mut self, wire: &mut Vec<u8>, bytes: &[u8]) {
        if core::mem::take(&mut self.cr_out) {
            wire.push(0);
        }
        wire.extend_from_slice(bytes);
    }

    fn push_sub(&mut self, b: u8) {
        if self.sub.len() < SB_MAX {
            self.sub.push(b);
        }
    }

    fn negotiate(&mut self, verb: u8, option: u8, reply: &mut Vec<u8>) {
        // `DO` and `DONT` are about what we do; `WILL` and `WONT` about what the client does.
        let ours = verb == DO || verb == DONT;
        let side = match (ours, option) {
            (true, OPT_ECHO) => Some(&mut self.echo),
            (true, OPT_SGA) => Some(&mut self.sga_us),
            (false, OPT_SGA) => Some(&mut self.sga_them),
            (false, OPT_NAWS) => Some(&mut self.naws),
            _ => None,
        };
        let (agree, refuse) = if ours { (WILL, WONT) } else { (DO, DONT) };
        let enable = verb == DO || verb == WILL;
        let answer = match side {
            // An option we do not know: refuse to start it; it is already off.
            None => enable.then_some(refuse),
            Some(side) => {
                let before = *side;
                *side = if enable { Side::On } else { Side::Off };
                match (enable, before) {
                    (true, Side::Off) => Some(agree),
                    (false, Side::On) => Some(refuse),
                    // An answer to our request, or no change.
                    _ => None,
                }
            }
        };
        if let Some(a) = answer {
            self.answer(reply, &[IAC, a, option]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn receive(s: &mut Server, data: &[u8]) -> (Vec<u8>, Vec<u8>, Option<(u16, u16)>) {
        let (mut input, mut reply) = (Vec::new(), Vec::new());
        let size = s.receive(data, &mut input, &mut reply);
        (input, reply, size)
    }

    #[test]
    fn answers_to_the_greeting_are_not_answered() {
        let mut s = Server::new();
        assert_eq!(s.greeting(), [255, 251, 1, 255, 251, 3, 255, 253, 3, 255, 253, 31]);
        let (input, reply, _) = receive(&mut s, &[IAC, DO, 1, IAC, DO, 3, IAC, WILL, 3, IAC, WILL, 31]);
        assert!(input.is_empty() && reply.is_empty(), "{reply:?}");
        // Asking again changes nothing, so nothing is said (no negotiation loops).
        assert!(receive(&mut s, &[IAC, DO, 1, IAC, WILL, 31]).1.is_empty());
        // Turning an option off is confirmed once.
        assert_eq!(receive(&mut s, &[IAC, DONT, 1]).1, [IAC, WONT, 1]);
        assert!(receive(&mut s, &[IAC, DONT, 1]).1.is_empty());
    }

    #[test]
    fn unknown_options_are_refused() {
        let mut s = Server::new();
        s.greeting();
        let (_, reply, _) = receive(&mut s, &[IAC, DO, 24, IAC, WILL, 24, IAC, WONT, 34, IAC, DONT, 34, IAC, WILL, 1]);
        assert_eq!(reply, [IAC, WONT, 24, IAC, DONT, 24, IAC, DONT, 1]);
    }

    #[test]
    fn data_commands_and_line_ends() {
        let mut s = Server::new();
        let (input, _, _) = receive(&mut s, b"ls\r\0pwd\r\nx\ry\n");
        assert_eq!(input, b"ls\rpwd\rx\ry\n");
        // The pair may be split between two reads.
        assert_eq!(receive(&mut s, b"a\r").0, b"a\r");
        assert_eq!(receive(&mut s, b"\0b").0, b"b");
        let (input, reply, _) = receive(&mut s, &[IAC, IAC, IAC, IP, IAC, EC, IAC, EL, IAC, NOP, IAC, AYT, b'z']);
        assert_eq!(input, [255, 3, 0x7f, 0x15, b'z']);
        assert_eq!(reply, b"\r\n[yes]\r\n");
    }

    #[test]
    fn window_size() {
        let mut s = Server::new();
        assert_eq!(receive(&mut s, &[IAC, SB, 31, 0, 132, 0, 43, IAC, SE]).2, Some((132, 43)));
        // A 255 in the size is doubled; the report may arrive in pieces.
        assert_eq!(receive(&mut s, &[IAC, SB, 31, 0, IAC, IAC, 1]).2, None);
        assert_eq!(receive(&mut s, &[0, IAC, SE]).2, Some((255, 256)));
        // "Not saying", a short report, another option, an endless one.
        assert_eq!(receive(&mut s, &[IAC, SB, 31, 0, 0, 0, 24, IAC, SE]).2, None);
        assert_eq!(receive(&mut s, &[IAC, SB, 31, 0, 80, IAC, SE]).2, None);
        assert_eq!(receive(&mut s, &[IAC, SB, 24, 0, 80, 0, 24, IAC, SE]).2, None);
        let mut long = vec![IAC, SB, 31];
        long.extend([7; 1000]);
        long.extend([IAC, SE, b'k']);
        let (input, _, size) = receive(&mut s, &long);
        assert_eq!((input, size), (b"k".to_vec(), None));
        assert!(s.sub.len() <= SB_MAX);
    }

    #[test]
    fn output_encoding() {
        let mut s = Server::new();
        let mut wire = Vec::new();
        s.send(b"a\r\nb\r", &mut wire);
        assert_eq!(wire, b"a\r\nb\r");
        s.send(b"c\xff", &mut wire);
        assert_eq!(wire, b"a\r\nb\r\0c\xff\xff");
        // The line feed of a pair may come with the next write.
        wire.clear();
        s.send(b"\r", &mut wire);
        s.send(b"\n", &mut wire);
        assert_eq!(wire, b"\r\n");
        // A command after a bare return completes it first.
        wire.clear();
        s.send(b"\r", &mut wire);
        s.keepalive(&mut wire);
        assert_eq!(wire, [b'\r', 0, IAC, NOP]);
    }
}
