//! HID boot-protocol keyboard: 8-byte reports -> terminal input bytes, with software key repeat.
//! US layout. Report: `[modifiers, reserved, key1..key6]` with HID usage ids (page 0x07).
//!
//! Printable keys give their ASCII byte, Ctrl-letter the control code, and the navigation keys
//! the escape sequences a VT100/xterm sends (`ESC [ A` for Up, `ESC [ 3 ~` for Delete, ...), so
//! programs see the same input from a USB keyboard, a PS/2 keyboard and a serial terminal. Alt
//! prefixes the key with `ESC`.

use alloc::vec::Vec;

const LCTRL: u8 = 1 << 0;
const LSHIFT: u8 = 1 << 1;
const LALT: u8 = 1 << 2;
const RCTRL: u8 = 1 << 4;
const RSHIFT: u8 = 1 << 5;
const RALT: u8 = 1 << 6;

const CAPS_LOCK: u8 = 0x39;
const REPEAT_DELAY_MS: u64 = 500;
const REPEAT_RATE_MS: u64 = 40;

/// The bytes one key press produces: a character or an escape sequence.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Seq {
    buf: [u8; 6],
    len: u8,
}

impl Seq {
    fn from(bytes: &[u8]) -> Seq {
        let mut s = Seq::default();
        s.buf[..bytes.len()].copy_from_slice(bytes);
        s.len = bytes.len() as u8;
        s
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// ASCII for a usage id without / with shift (0 = not a printable key).
fn ascii(usage: u8, shift: bool) -> u8 {
    const PLAIN: &[u8; 20] = b"1234567890\n\x1b\x08\t -=[]\\";
    const SHIFTED: &[u8; 20] = b"!@#$%^&*()\n\x1b\x08\t _+{}|";
    match usage {
        0x04..=0x1D => b'a' + (usage - 0x04) - if shift { 32 } else { 0 },
        0x1E..=0x31 => (if shift { SHIFTED } else { PLAIN })[(usage - 0x1E) as usize],
        0x33..=0x38 => (if shift { b":\"~<>?" } else { b";'`,./" })[(usage - 0x33) as usize],
        // Keypad: / * - + Enter 1-9 0 .
        0x54..=0x58 => b"/*-+\n"[(usage - 0x54) as usize],
        0x59..=0x63 => b"1234567890."[(usage - 0x59) as usize],
        _ => 0,
    }
}

/// Escape sequence of a navigation key.
fn special(usage: u8) -> &'static [u8] {
    match usage {
        0x52 => b"\x1b[A",
        0x51 => b"\x1b[B",
        0x4F => b"\x1b[C",
        0x50 => b"\x1b[D",
        0x4A => b"\x1b[H",
        0x4D => b"\x1b[F",
        0x49 => b"\x1b[2~",
        0x4C => b"\x1b[3~",
        0x4B => b"\x1b[5~",
        0x4E => b"\x1b[6~",
        _ => b"",
    }
}

/// What pressing `usage` sends with the modifier byte `mods` (empty = nothing).
fn translate(usage: u8, mods: u8, caps: bool) -> Seq {
    let shift = mods & (LSHIFT | RSHIFT) != 0;
    let nav = special(usage);
    if !nav.is_empty() {
        // Shift and Ctrl as xterm sends them: `ESC [ 1 ; m A`, `ESC [ 3 ; m ~`.
        let m = b'1' + u8::from(shift) + 4 * u8::from(mods & (LCTRL | RCTRL) != 0);
        return match *nav {
            [0x1b, b'[', last] if m > b'1' => Seq::from(&[0x1b, b'[', b'1', b';', m, last]),
            [0x1b, b'[', number, b'~'] if m > b'1' => Seq::from(&[0x1b, b'[', number, b';', m, b'~']),
            _ => Seq::from(nav),
        };
    }
    let letter = (0x04..=0x1D).contains(&usage);
    let mut c = ascii(usage, shift ^ (caps && letter));
    if c == 0 {
        return Seq::default();
    }
    if mods & (LCTRL | RCTRL) != 0 {
        c = match c {
            b'a'..=b'z' | b'A'..=b'Z' => (c.to_ascii_lowercase() - b'a') + 1, // Ctrl-A .. Ctrl-Z
            b'[' | b'\\' | b']' | b'^' | b'_' => c - 0x40,
            b'?' => 0x7f,
            _ => c,
        };
    }
    if mods & (LALT | RALT) != 0 { Seq::from(&[0x1b, c]) } else { Seq::from(&[c]) }
}

/// Whether a report holds Ctrl, Alt and Escape: the chord the kernel keeps for itself.
pub fn emergency_chord(report: &[u8]) -> bool {
    report.len() >= 8 && report[0] & (LCTRL | RCTRL) != 0 && report[0] & (LALT | RALT) != 0 && report[2..8].contains(&0x29)
}

#[derive(Default)]
pub struct Keyboard {
    prev: [u8; 6],
    caps: bool,
    /// (usage id, what it sends, time it was pressed, time of the last repeat) of the most
    /// recently pressed key.
    held: Option<(u8, Seq, u64, u64)>,
}

impl Keyboard {
    pub fn new() -> Self {
        Self::default()
    }

    /// The key held down does not repeat: it has done what it was for.
    pub fn stop_repeat(&mut self) {
        self.held = None;
    }

    /// Process a report at time `now_ms`; returns the bytes for keys pressed since the last one.
    pub fn update(&mut self, report: &[u8], now_ms: u64) -> Vec<u8> {
        let mut out = Vec::new();
        if report.len() < 8 {
            return out;
        }
        let mods = report[0];
        let keys: [u8; 6] = report[2..8].try_into().unwrap();
        let mut newest = None;
        for &k in keys.iter().filter(|&&k| k > 3 && !self.prev.contains(&k)) {
            if k == CAPS_LOCK {
                self.caps = !self.caps;
                continue;
            }
            let seq = translate(k, mods, self.caps);
            if seq.is_empty() {
                continue;
            }
            out.extend_from_slice(seq.as_slice());
            newest = Some((k, seq));
        }
        // Repeat follows the most recent key while it stays down.
        match (newest, self.held) {
            (Some((k, seq)), _) => self.held = Some((k, seq, now_ms, now_ms)),
            (None, Some((k, ..))) if keys.contains(&k) => {}
            (None, _) => self.held = None,
        }
        self.prev = keys;
        out
    }

    /// Call periodically between reports; returns the held key's bytes again when it is due.
    pub fn repeat(&mut self, now_ms: u64) -> Option<Seq> {
        let (_, seq, since, last) = self.held.as_mut()?;
        if now_ms.saturating_sub(*since) >= REPEAT_DELAY_MS && now_ms.saturating_sub(*last) >= REPEAT_RATE_MS {
            *last = now_ms;
            return Some(*seq);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(mods: u8, keys: &[u8]) -> [u8; 8] {
        let mut r = [0u8; 8];
        r[0] = mods;
        r[2..2 + keys.len()].copy_from_slice(keys);
        r
    }

    #[test]
    fn letters_digits_and_shift() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(0, &[0x04]), 0), b"a");
        assert_eq!(k.update(&rep(0, &[]), 1), b"");
        assert_eq!(k.update(&rep(LSHIFT, &[0x04, 0x1E]), 2), b"A!");
        assert_eq!(k.update(&rep(0, &[0x27]), 3), b"0");
        assert_eq!(k.update(&rep(RSHIFT, &[0x38]), 4), b"?");
        assert_eq!(k.update(&rep(0, &[0x28, 0x2A, 0x2C, 0x2B]), 5), b"\n\x08 \t");
    }

    #[test]
    fn only_new_presses_count() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(0, &[0x04]), 0), b"a");
        assert_eq!(k.update(&rep(0, &[0x04, 0x05]), 1), b"b");
        assert_eq!(k.update(&rep(0, &[0x04, 0x05]), 2), b"");
    }

    #[test]
    fn modified_navigation_keys() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(LSHIFT, &[0x52]), 0), b"\x1b[1;2A");
        assert_eq!(k.update(&rep(0, &[]), 1), b"");
        assert_eq!(k.update(&rep(RCTRL, &[0x4F]), 2), b"\x1b[1;5C");
        assert_eq!(k.update(&rep(0, &[]), 3), b"");
        assert_eq!(k.update(&rep(LSHIFT | LCTRL, &[0x4C]), 4), b"\x1b[3;6~");
    }

    #[test]
    fn control_letters_and_caps_lock() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(LCTRL, &[0x07]), 0), b"\x04"); // Ctrl-D
        assert_eq!(k.update(&rep(0, &[]), 1), b"");
        assert_eq!(k.update(&rep(0, &[CAPS_LOCK]), 2), b"");
        assert_eq!(k.update(&rep(0, &[]), 3), b"");
        assert_eq!(k.update(&rep(0, &[0x04]), 4), b"A");
        assert_eq!(k.update(&rep(LSHIFT, &[0x04, 0x05]), 5), b"b"); // shift inverts caps
    }

    #[test]
    fn repeat_starts_after_the_delay_and_stops_on_release() {
        let mut k = Keyboard::new();
        k.update(&rep(0, &[0x04]), 1000);
        assert_eq!(k.repeat(1100), None);
        assert_eq!(k.repeat(1500).unwrap().as_slice(), b"a");
        assert_eq!(k.repeat(1510), None);
        assert_eq!(k.repeat(1540).unwrap().as_slice(), b"a");
        assert_eq!(k.update(&rep(0, &[0x04]), 1545), b""); // another report, still held
        assert_eq!(k.repeat(1600).unwrap().as_slice(), b"a");
        k.update(&rep(0, &[]), 1650);
        assert_eq!(k.repeat(2500), None);
    }

    #[test]
    fn navigation_keys_send_escape_sequences_and_repeat() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(0, &[0x52]), 0), b"\x1b[A"); // Up
        assert_eq!(k.repeat(600).unwrap().as_slice(), b"\x1b[A");
        assert_eq!(k.update(&rep(0, &[0x4C]), 700), b"\x1b[3~"); // Delete
        assert_eq!(k.update(&rep(0, &[]), 701), b"");
        assert_eq!(k.repeat(2000), None);
    }

    #[test]
    fn alt_prefixes_escape_and_ctrl_maps_punctuation() {
        let mut k = Keyboard::new();
        assert_eq!(k.update(&rep(LALT, &[0x05]), 0), b"\x1bb"); // Alt-b
        assert_eq!(k.update(&rep(0, &[]), 1), b"");
        assert_eq!(k.update(&rep(RCTRL, &[0x2F]), 2), b"\x1b"); // Ctrl-[
        assert_eq!(k.update(&rep(0, &[]), 3), b"");
        assert_eq!(k.update(&rep(LCTRL | LSHIFT, &[0x06]), 4), b"\x03"); // Ctrl-Shift-C
    }

    #[test]
    fn short_reports_are_ignored() {
        assert!(Keyboard::new().update(&[0; 4], 0).is_empty());
    }

    #[test]
    fn the_emergency_chord() {
        assert!(emergency_chord(&[LCTRL | LALT, 0, 0x29, 0, 0, 0, 0, 0]));
        assert!(emergency_chord(&[RCTRL | RALT, 0, 0, 0x29, 0, 0, 0, 0]));
        assert!(!emergency_chord(&[LCTRL, 0, 0x29, 0, 0, 0, 0, 0]));
        assert!(!emergency_chord(&[LCTRL | LALT, 0, 0x04, 0, 0, 0, 0, 0]));
    }
}
