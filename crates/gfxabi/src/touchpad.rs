//! A Synaptics touchpad in absolute mode (the PS/2 "W mode" protocol) and what to make of it:
//! pointer movement, tap to click, tap-and-drag and two-finger scrolling. A pad in its ordinary mode is only a
//! mouse; the absolute mode tells where each finger is and, from the contact's width, how many
//! there are. Pure logic, host-tested; `kernel/src/mouse.rs` switches the hardware and feeds bytes.
//!
//! The scroll gesture leaves as [`Report::scroll`](super::input::Report::scroll): how far two
//! fingers moved *down* the pad, 120 to a wheel notch (so a wheel and a pad count alike). Whether
//! the page follows the fingers ("natural" scrolling) is the desktop's choice.

use crate::input::{Report, ps2_report};

/// Pad units one pointer count stands for (the pad is about 4000 units wide, 40 to a
/// millimetre).
pub const UNITS_PER_COUNT: i32 = 7;
/// Pad units of two-finger travel that scroll one wheel notch.
pub const UNITS_PER_NOTCH: i32 = 180;
/// A finger touches from this pressure on and is gone below the lower one.
const Z_DOWN: i32 = 30;
const Z_UP: i32 = 24;
/// How long after the number of fingers changed their movement is not trusted (the reported
/// position jumps when a second finger arrives or leaves).
const SETTLE_MS: u64 = 25;
/// The finger left on the pad after two were there moves the pointer only once it has gone
/// this far: fingers do not lift together.
const LEFTOVER_TRAVEL: i32 = 120;
/// A tap: down and up within this long, having moved less than this.
const TAP_MS: u64 = 220;
const TAP_TRAVEL: i32 = 200;
/// Tap-and-drag: a finger back this soon after a tap, and this near to where it was, holds the
/// button for as long as it stays.
const DRAG_GAP_MS: u64 = 250;
const DRAG_NEAR: i32 = 600;
/// It presses once it has moved this far, or stayed longer than a tap. Lifted before that, it
/// is a second tap: a double click.
const DRAG_START: i32 = 60;
/// A contact this wide and this firm is a palm.
const PALM_W: i32 = 11;
const PALM_Z: i32 = 200;

/// One absolute-mode report. `y` grows towards the top of the pad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    pub x: i32,
    pub y: i32,
    /// Pressure: 0 when nothing touches.
    pub z: i32,
    /// With a multi-finger pad: 0 = two fingers, 1 = three or more, 2 = something else (a pen,
    /// or the second finger's own packet), 4 to 15 = the width of one finger.
    pub w: i32,
    pub left: bool,
    pub right: bool,
}

/// A touchpad's state as the gestures see it, whatever bus it came over: how many fingers
/// touch, where (the middle of them, about 4000 units across, y growing *down* the pad), the
/// buttons, and whether the contact is a palm.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub fingers: u8,
    pub x: i32,
    pub y: i32,
    pub left: bool,
    pub right: bool,
    pub palm: bool,
}

/// What the pad's queries said (`mouse.rs` fills it in).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub multifinger: bool,
    /// The pad itself is the button (one or two), not separate buttons.
    pub clickpad: bool,
    /// A pointing stick hangs off the pad: its packets come wrapped in the pad's.
    pub pass_through: bool,
}

/// Is `identity` (the answer to query 0) a Synaptics pad? `[minor, 0x47, major]`.
pub fn is_synaptics(identity: [u8; 3]) -> bool {
    identity[1] == 0x47
}

impl Caps {
    /// From the answers to the capability query and, when there is one, the extended 0x0C query.
    pub fn from_queries(capabilities: [u8; 3], ext_0c: Option<[u8; 3]>) -> Caps {
        let c = u32::from(capabilities[0]) << 16 | u32::from(capabilities[1]) << 8 | u32::from(capabilities[2]);
        let ext = ext_0c.map_or(0, |e| u32::from(e[0]) << 16 | u32::from(e[1]) << 8 | u32::from(e[2]));
        Caps { multifinger: c & 0x2 != 0, clickpad: ext & 0x10_0000 != 0, pass_through: c & 0x80 != 0 }
    }

    /// Whether the extended capabilities exist (query 0x09 and friends).
    pub fn has_extended(capabilities: [u8; 3]) -> bool {
        capabilities[0] & 0x80 != 0
    }

    /// How many extended queries the pad has (0 to 7).
    pub fn extended_queries(capabilities: [u8; 3]) -> u8 {
        (capabilities[0] >> 4) & 7
    }
}

/// One packet, understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    Touch(Touch),
    /// The pointing stick's three bytes (flags, x, y), as a mouse would send them.
    Stick([u8; 3]),
}

/// Assembles the pad's six-byte packets.
pub struct Decoder {
    bytes: [u8; 6],
    have: usize,
    caps: Caps,
}

impl Decoder {
    pub const fn new(caps: Caps) -> Decoder {
        Decoder { bytes: [0; 6], have: 0, caps }
    }

    pub fn push(&mut self, byte: u8) -> Option<Packet> {
        // The first byte is 10xx0xxx, the fourth 11xx0xxx: anything else means we lost our place.
        let ok = match self.have {
            0 => byte & 0xC8 == 0x80,
            3 => byte & 0xC8 == 0xC0,
            _ => true,
        };
        if !ok {
            self.have = 0;
            // The odd byte may itself start the next packet.
            if byte & 0xC8 != 0x80 {
                return None;
            }
        }
        self.bytes[self.have] = byte;
        self.have += 1;
        if self.have < 6 {
            return None;
        }
        self.have = 0;
        let b = self.bytes;
        if self.caps.pass_through && b[0] & 0xFC == 0x84 && b[3] & 0xCC == 0xC4 {
            return Some(Packet::Stick([b[1], b[4], b[5]]));
        }
        let (x, y) = (
            i32::from(b[3] & 0x10) << 8 | i32::from(b[1] & 0x0F) << 8 | i32::from(b[4]),
            i32::from(b[3] & 0x20) << 7 | i32::from(b[1] & 0xF0) << 4 | i32::from(b[5]),
        );
        let w = i32::from((b[0] & 0x30) >> 2 | (b[0] & 0x04) >> 1 | (b[3] & 0x04) >> 2);
        // A pressed button shows as the two copies of its bit differing.
        let pressed = (b[0] ^ b[3]) & 3;
        let (left, right) = if self.caps.clickpad { (pressed != 0, false) } else { (pressed & 1 != 0, pressed & 2 != 0) };
        Some(Packet::Touch(Touch { x, y, z: i32::from(b[2]), w, left, right }))
    }
}

/// At most two reports come out of one packet (a tap is a press and a release).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reports {
    items: [Report; 2],
    len: usize,
}

impl From<Report> for Reports {
    fn from(r: Report) -> Reports {
        Reports::one(r)
    }
}

impl Reports {
    fn one(r: Report) -> Reports {
        Reports { items: [r, Report::default()], len: 1 }
    }

    pub fn as_slice(&self) -> &[Report] {
        &self.items[..self.len]
    }
}

/// Fingers on the pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fingers {
    None,
    One,
    Two,
    /// Three or more, or a palm: nothing moves.
    Many,
}

/// The tap-and-drag state of a contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    No,
    /// The finger came back after a tap: a drag, or a second tap.
    Armed,
    /// The button is down until the finger lifts.
    Held,
}

/// Turns touches into pointer movement, clicks, drags and scrolling.
pub struct Gesture {
    caps: Caps,
    fingers: Fingers,
    /// Most fingers during this contact.
    most: Fingers,
    last: (i32, i32),
    last_at: u64,
    settle_until: u64,
    /// The finger's speed, in hundredths of a pad unit a millisecond, smoothed.
    speed: i32,
    /// Where the finger left over from two was when the other lifted.
    leftover: Option<(i32, i32)>,
    down_at: u64,
    travel: i32,
    palm: bool,
    /// Movement (in pad units) not yet turned into counts.
    move_rest: (i32, i32),
    /// Scroll (in pad units times 120) not yet turned into 120ths of a notch.
    scroll_rest: i32,
    /// Buttons as last reported.
    buttons: u8,
    /// When and where the last tap ended.
    tapped: Option<(u64, i32, i32)>,
    drag: Drag,
    /// Where an armed contact settled.
    start: (i32, i32),
    /// A tap's click is turned on by [`Gesture::set_tap`].
    tap: bool,
}

/// Per cent of the slow movement: 100 up to about 35 mm/s, growing to 300 at 200 mm/s.
fn accel(speed: i32) -> i32 {
    100 + ((speed - 150) * 200 / 650).clamp(0, 200)
}

impl Gesture {
    pub const fn new(caps: Caps) -> Gesture {
        Gesture {
            caps,
            fingers: Fingers::None,
            most: Fingers::None,
            last: (0, 0),
            last_at: 0,
            settle_until: 0,
            speed: 0,
            leftover: None,
            down_at: 0,
            travel: 0,
            palm: false,
            move_rest: (0, 0),
            scroll_rest: 0,
            buttons: 0,
            tapped: None,
            drag: Drag::No,
            start: (0, 0),
            tap: true,
        }
    }

    pub fn set_tap(&mut self, on: bool) {
        self.tap = on;
    }

    /// A Synaptics absolute-mode report as a [`Frame`]; `None` for one that is not the first
    /// finger's own (a pen, or the second finger's packet).
    fn frame(&self, t: &Touch) -> Option<Frame> {
        if t.w == 2 {
            return None;
        }
        let threshold = if self.fingers == Fingers::None { Z_DOWN } else { Z_UP };
        let fingers = if t.z < threshold {
            0
        } else {
            match t.w {
                0 if self.caps.multifinger => 2,
                1 if self.caps.multifinger => 3,
                _ => 1,
            }
        };
        let palm = t.w >= PALM_W && t.z >= PALM_Z;
        // The pad's y grows upwards.
        Some(Frame { fingers, x: t.x, y: -t.y, left: t.left, right: t.right, palm })
    }

    /// One Synaptics touch. `now_ms` is any steady clock.
    pub fn update(&mut self, t: Touch, now_ms: u64) -> Reports {
        match self.frame(&t) {
            Some(f) => self.update_frame(f, now_ms),
            // Not a new position: the buttons are all there is to say.
            None => {
                let report = Report { buttons: u8::from(t.left) | u8::from(t.right) << 1, ..Report::default() };
                self.buttons = report.buttons;
                Reports::one(report)
            }
        }
    }

    /// One state of the pad, from any bus.
    pub fn update_frame(&mut self, t: Frame, now_ms: u64) -> Reports {
        let pressed = u8::from(t.left) | u8::from(t.right) << 1;
        let mut report = Report { buttons: pressed, ..Report::default() };
        // A real button takes over from a tap's drag.
        if pressed != 0 {
            (self.tapped, self.drag) = (None, Drag::No);
        }
        let now = match t.fingers {
            0 => Fingers::None,
            1 => Fingers::One,
            2 => Fingers::Two,
            _ => Fingers::Many,
        };
        let mut tap = false;
        if now != self.fingers {
            self.leftover = None;
            // Only the one finger drags.
            self.drag = Drag::No;
            match (self.fingers, now) {
                (Fingers::None, _) => {
                    if let Some((at, x, y)) = self.tapped.take()
                        && now == Fingers::One
                        && pressed == 0
                        && now_ms.saturating_sub(at) <= DRAG_GAP_MS
                        && (t.x - x).abs() + (t.y - y).abs() <= DRAG_NEAR
                    {
                        self.drag = Drag::Armed;
                        self.start = (t.x, t.y);
                    }
                    (self.down_at, self.travel, self.palm, self.most) = (now_ms, 0, false, now);
                    self.move_rest = (0, 0);
                    self.scroll_rest = 0;
                }
                (_, Fingers::None) => {
                    tap = self.tap
                        && !self.palm
                        && self.most == Fingers::One
                        && now_ms.saturating_sub(self.down_at) <= TAP_MS
                        && self.travel <= TAP_TRAVEL
                        && pressed == 0;
                    if tap {
                        self.tapped = Some((now_ms, self.last.0, self.last.1));
                    }
                }
                _ => {
                    if (now as u8) > (self.most as u8) {
                        self.most = now;
                    } else if now == Fingers::One {
                        self.leftover = Some((t.x, t.y));
                    }
                }
            }
            self.fingers = now;
            self.settle_until = now_ms + SETTLE_MS;
            self.speed = 0;
            self.last = (t.x, t.y);
            self.last_at = now_ms;
        } else if now != Fingers::None {
            if t.palm {
                self.palm = true;
                self.drag = Drag::No;
            }
            let (dx, dy) = (t.x - self.last.0, t.y - self.last.1);
            // (Reports may come in bunches, or stop while nothing moves.)
            let ms = now_ms.saturating_sub(self.last_at).clamp(4, 40) as i32;
            self.last = (t.x, t.y);
            self.last_at = now_ms;
            if now_ms < self.settle_until {
                self.start = (t.x, t.y);
            } else if self.drag == Drag::Armed {
                self.travel += dx.abs() + dy.abs();
                let far = (t.x - self.start.0).abs() + (t.y - self.start.1).abs() > DRAG_START;
                if far || now_ms.saturating_sub(self.down_at) > TAP_MS {
                    // The press goes by itself, so it lands where the pointer is.
                    self.drag = Drag::Held;
                    self.move_rest = (0, 0);
                }
            } else {
                self.speed = (self.speed + dx.abs().max(dy.abs()).min(1000) * 100 / ms) / 2;
                let gain = accel(self.speed);
                match now {
                    Fingers::One if !self.palm => {
                        self.travel += dx.abs() + dy.abs();
                        if let Some((x, y)) = self.leftover {
                            if (t.x - x).abs() + (t.y - y).abs() < LEFTOVER_TRAVEL {
                                self.buttons = report.buttons;
                                return Reports::one(report);
                            }
                            self.leftover = None;
                        }
                        self.move_rest.0 += dx * gain / 100;
                        self.move_rest.1 += dy * gain / 100;
                        // (A finger cannot cross the screen in one report: a jump is a glitch.)
                        report.dx = (self.move_rest.0 / UNITS_PER_COUNT).clamp(-60, 60);
                        report.dy = (self.move_rest.1 / UNITS_PER_COUNT).clamp(-60, 60);
                        self.move_rest.0 -= report.dx * UNITS_PER_COUNT;
                        self.move_rest.1 -= report.dy * UNITS_PER_COUNT;
                    }
                    Fingers::Two => {
                        self.travel += dx.abs() + dy.abs();
                        // Fingers down the pad scroll down.
                        self.scroll_rest += dy * 120 * gain / 100;
                        report.scroll = self.scroll_rest / UNITS_PER_NOTCH;
                        self.scroll_rest -= report.scroll * UNITS_PER_NOTCH;
                    }
                    _ => {}
                }
            }
        }
        if self.drag == Drag::Held {
            report.buttons |= 1;
        }
        self.buttons = report.buttons;
        if tap {
            // A press and a release, at once.
            let press = Report { buttons: 1, ..Report::default() };
            return Reports { items: [press, report], len: 2 };
        }
        Reports::one(report)
    }

    /// The buttons, as last reported.
    pub fn buttons(&self) -> u8 {
        self.buttons
    }
}

/// The decoder and the gestures together, with the pointing stick's buttons merged in.
pub struct Synaptics {
    decoder: Decoder,
    pub gesture: Gesture,
    stick_buttons: u8,
    /// Packets seen: touches and the stick's.
    pub touches: u32,
    pub stick_packets: u32,
    /// The last touch, for diagnosis.
    pub last: Touch,
}

impl Synaptics {
    pub const fn new(caps: Caps) -> Synaptics {
        Synaptics { decoder: Decoder::new(caps), gesture: Gesture::new(caps), stick_buttons: 0, touches: 0, stick_packets: 0, last: Touch { x: 0, y: 0, z: 0, w: 0, left: false, right: false } }
    }

    pub fn push(&mut self, byte: u8, now_ms: u64) -> Reports {
        match self.decoder.push(byte) {
            None => Reports::default(),
            Some(Packet::Touch(t)) => {
                self.touches = self.touches.wrapping_add(1);
                self.last = t;
                let mut out = self.gesture.update(t, now_ms);
                for r in &mut out.items[..out.len] {
                    r.buttons |= self.stick_buttons;
                }
                out
            }
            Some(Packet::Stick([flags, x, y])) => {
                self.stick_packets = self.stick_packets.wrapping_add(1);
                let mut r = ps2_report(flags, x, y, 0);
                self.stick_buttons = r.buttons;
                // The pad's buttons too, so one does not release the other.
                r.buttons |= self.gesture.buttons();
                Reports::one(r)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The six bytes of an absolute-mode packet (the inverse of [`Decoder::push`]).
    fn encode(t: Touch) -> [u8; 6] {
        let (l, r) = (u8::from(t.left), u8::from(t.right));
        let w = t.w as u8;
        [
            0x80 | (w >> 2 & 3) << 4 | (w >> 1 & 1) << 2 | r << 1 | l,
            ((t.y >> 8 & 0xF) as u8) << 4 | (t.x >> 8 & 0xF) as u8,
            t.z as u8,
            // A pressed button: the two copies of its bit differ.
            0xC0 | ((t.y >> 12 & 1) as u8) << 5 | ((t.x >> 12 & 1) as u8) << 4 | (w & 1) << 2,
            t.x as u8,
            t.y as u8,
        ]
    }

    fn touch(x: i32, y: i32, w: i32) -> Touch {
        Touch { x, y, z: 60, w, left: false, right: false }
    }

    fn decode(caps: Caps, bytes: &[u8]) -> Vec<Packet> {
        let mut d = Decoder::new(caps);
        bytes.iter().filter_map(|&b| d.push(b)).collect()
    }

    const MULTI: Caps = Caps { multifinger: true, clickpad: false, pass_through: false };

    #[test]
    fn packets_round_trip() {
        for t in [touch(5472, 4448, 5), touch(1472, 1408, 15), Touch { left: true, ..touch(3000, 2000, 0) }, Touch { right: true, ..touch(1, 4095, 1) }, touch(8191, 8191, 2)] {
            assert_eq!(decode(MULTI, &encode(t)), [Packet::Touch(t)], "{t:?}");
        }
    }

    #[test]
    fn resync_after_garbage() {
        let mut bytes = vec![0x13, 0x00, 0x07];
        bytes.extend(encode(touch(2000, 2000, 5)));
        bytes.extend(encode(touch(2001, 2000, 5)));
        let got = decode(MULTI, &bytes);
        assert_eq!(got.len(), 2);
        // A packet cut off in the middle costs only itself.
        let mut bytes = encode(touch(2000, 2000, 5)).to_vec();
        bytes.extend(&encode(touch(2000, 2000, 5))[2..]);
        bytes.extend(encode(touch(7, 8, 5)));
        let got = decode(MULTI, &bytes);
        assert_eq!(got.last(), Some(&Packet::Touch(touch(7, 8, 5))));
    }

    #[test]
    fn clickpad_buttons() {
        let caps = Caps { clickpad: true, ..MULTI };
        let mut b = encode(touch(2000, 2000, 5));
        b[0] |= 2;
        let [Packet::Touch(t)] = decode(caps, &b)[..] else { panic!() };
        assert!(t.left && !t.right);
        let [Packet::Touch(t)] = decode(MULTI, &b)[..] else { panic!() };
        assert!(!t.left && t.right);
    }

    #[test]
    fn stick_packets_are_told_apart() {
        let caps = Caps { pass_through: true, ..MULTI };
        // flags 0x09 (left button, bit 3), x +5, y +2 (up).
        let b = [0x84, 0x09, 0x00, 0xC4, 0x05, 0x02];
        assert_eq!(decode(caps, &b), [Packet::Stick([0x09, 5, 2])]);
        // Without the capability it is just a touch.
        assert!(matches!(decode(MULTI, &b)[..], [Packet::Touch(_)]));
    }

    #[test]
    fn query_answers() {
        assert!(is_synaptics([0x0, 0x47, 0x1]));
        assert!(!is_synaptics([0x0, 0x0, 0x0]));
        // Multi-finger (bit 1) and pass-through (bit 7); a clickpad says so in query 0x0C.
        let caps = Caps::from_queries([0xB0, 0x00, 0x82], Some([0x00, 0x00, 0x00]));
        assert!(caps.multifinger && caps.pass_through && !caps.clickpad);
        let caps = Caps::from_queries([0xB0, 0x00, 0x00], Some([0x10, 0x00, 0x00]));
        assert!(!caps.multifinger && !caps.pass_through && caps.clickpad);
        assert!(!Caps::from_queries([0, 0, 0], None).clickpad);
        assert!(Caps::has_extended([0xB0, 0, 0]) && !Caps::has_extended([0x30, 0, 0]));
        assert_eq!(Caps::extended_queries([0xB0, 0, 0]), 3);
    }

    /// Feed the same touch `n` times, 12 ms apart.
    fn feed(g: &mut Gesture, t: Touch, n: usize, clock: &mut u64) -> Vec<Report> {
        let mut out = Vec::new();
        for _ in 0..n {
            *clock += 12;
            out.extend_from_slice(g.update(t, *clock).as_slice());
        }
        out
    }

    fn drag(g: &mut Gesture, from: (i32, i32), to: (i32, i32), steps: i32, w: i32, clock: &mut u64) -> Vec<Report> {
        let mut out = Vec::new();
        for i in 0..=steps {
            let (x, y) = (from.0 + (to.0 - from.0) * i / steps, from.1 + (to.1 - from.1) * i / steps);
            out.extend(feed(g, touch(x, y, w), 1, clock));
        }
        out
    }

    #[test]
    fn one_finger_moves_the_pointer() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        // Right and up the pad: right and up the screen (y falls).
        let out = drag(&mut g, (2000, 2000), (2600, 2300), 20, 5, &mut clock);
        let (dx, dy) = out.iter().fold((0, 0), |a, r| (a.0 + r.dx, a.1 + r.dy));
        assert!(dx > 60 && dx < 200, "{dx}");
        assert!(dy < -20 && dy > -100, "{dy}");
        assert!(out.iter().all(|r| r.scroll == 0));
    }

    #[test]
    fn a_new_touch_does_not_jump() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        drag(&mut g, (1500, 1500), (1600, 1500), 5, 5, &mut clock);
        feed(&mut g, Touch { z: 0, ..touch(1600, 1500, 5) }, 3, &mut clock);
        // The finger lands on the other side of the pad.
        let out = feed(&mut g, touch(5000, 4000, 5), 5, &mut clock);
        assert!(out.iter().all(|r| r.dx == 0 && r.dy == 0), "{out:?}");
    }

    #[test]
    fn two_fingers_scroll_and_do_not_move() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        // Fingers go down the pad: scroll down, positive.
        let out = drag(&mut g, (3000, 3000), (3000, 2000), 25, 0, &mut clock);
        let scroll: i32 = out.iter().map(|r| r.scroll).sum();
        assert!(scroll > 120 * 4 && scroll < 120 * 12, "{scroll}");
        assert!(out.iter().all(|r| r.dx == 0 && r.dy == 0));
        // And up: the other way, by about as much.
        let out = drag(&mut g, (3000, 2000), (3000, 3000), 25, 0, &mut clock);
        let back: i32 = out.iter().map(|r| r.scroll).sum();
        assert!(back < -120 * 4 && (scroll + back).abs() < 240, "{back}");
    }

    #[test]
    fn slow_scrolling_still_adds_up() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        // 3 pad units per packet is less than a notch; the remainder must carry.
        let out = drag(&mut g, (3000, 3000), (3000, 2700), 100, 0, &mut clock);
        let scroll: i32 = out.iter().map(|r| r.scroll).sum();
        assert!((scroll - 300 * 120 / UNITS_PER_NOTCH).abs() <= 130, "{scroll}");
    }

    #[test]
    fn going_from_two_fingers_to_one_does_not_fling_the_pointer() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        drag(&mut g, (3000, 3000), (3000, 2800), 10, 0, &mut clock);
        // The reported position jumps to the remaining finger.
        let out = feed(&mut g, touch(3500, 2300, 5), 4, &mut clock);
        assert!(out.iter().all(|r| r.dx == 0 && r.dy == 0 && r.scroll == 0), "{out:?}");
    }

    #[test]
    fn the_finger_left_from_two_rests_until_it_moves() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        drag(&mut g, (3000, 3000), (3000, 2600), 10, 0, &mut clock);
        // The other finger lifts; this one wobbles a little.
        let out = drag(&mut g, (3000, 2600), (3040, 2640), 10, 5, &mut clock);
        assert!(out.iter().all(|r| r.dx == 0 && r.dy == 0), "{out:?}");
        // Then it sets off.
        let out = drag(&mut g, (3040, 2640), (3600, 2640), 20, 5, &mut clock);
        assert!(out.iter().map(|r| r.dx).sum::<i32>() > 40, "{out:?}");
    }

    #[test]
    fn a_quick_stroke_goes_further() {
        let travel = |steps| {
            let (mut g, mut clock) = (Gesture::new(MULTI), 0);
            drag(&mut g, (1000, 2000), (3000, 2000), steps, 5, &mut clock).iter().map(|r| r.dx).sum::<i32>()
        };
        let (slow, quick) = (travel(200), travel(20));
        assert!(quick > slow * 3 / 2, "{slow} {quick}");
    }

    #[test]
    fn a_tap_clicks() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        let down = feed(&mut g, touch(2000, 2000, 5), 3, &mut clock);
        assert!(down.iter().all(|r| r.buttons == 0));
        let up = feed(&mut g, Touch { z: 0, ..touch(2000, 2000, 0) }, 1, &mut clock);
        assert_eq!(up.iter().map(|r| r.buttons).collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn no_tap_after_a_drag_a_wait_two_fingers_or_a_palm() {
        let none = |g: &mut Gesture, clock: &mut u64| feed(g, Touch { z: 0, ..touch(0, 0, 0) }, 1, clock);
        // A drag.
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        drag(&mut g, (2000, 2000), (3000, 2000), 8, 5, &mut c);
        assert!(none(&mut g, &mut c).iter().all(|r| r.buttons == 0));
        // Resting too long.
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        feed(&mut g, touch(2000, 2000, 5), 40, &mut c);
        assert!(none(&mut g, &mut c).iter().all(|r| r.buttons == 0));
        // Two fingers.
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        feed(&mut g, touch(2000, 2000, 0), 3, &mut c);
        assert!(none(&mut g, &mut c).iter().all(|r| r.buttons == 0));
        // A palm.
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        feed(&mut g, Touch { z: 250, ..touch(2000, 2000, 13) }, 4, &mut c);
        assert!(none(&mut g, &mut c).iter().all(|r| r.buttons == 0));
        // Off by choice.
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        g.set_tap(false);
        feed(&mut g, touch(2000, 2000, 5), 3, &mut c);
        assert!(none(&mut g, &mut c).iter().all(|r| r.buttons == 0));
    }

    fn lift(g: &mut Gesture, clock: &mut u64) -> Vec<Report> {
        feed(g, Touch { z: 0, ..touch(0, 0, 0) }, 1, clock)
    }

    /// The button's changes over a run of reports.
    fn presses(out: &[Report]) -> Vec<u8> {
        let mut all: Vec<u8> = out.iter().map(|r| r.buttons).collect();
        all.dedup();
        all
    }

    /// A tap at (2000, 2000), then `gap` ms without a finger.
    fn tapped(gap: u64) -> (Gesture, u64) {
        let (mut g, mut c) = (Gesture::new(MULTI), 0);
        feed(&mut g, touch(2000, 2000, 5), 4, &mut c);
        assert_eq!(presses(&lift(&mut g, &mut c)), [1, 0]);
        c += gap;
        (g, c)
    }

    #[test]
    fn tap_and_drag_holds_the_button() {
        let (mut g, mut c) = tapped(80);
        let mut out = drag(&mut g, (2050, 2000), (3000, 2000), 30, 5, &mut c);
        // The press comes first, without movement; then movement with the button down.
        let first = out.iter().position(|r| r.buttons == 1).unwrap();
        assert!(out[..=first].iter().all(|r| r.dx == 0 && r.dy == 0), "{out:?}");
        assert!(out[first..].iter().all(|r| r.buttons == 1), "{out:?}");
        assert!(out.iter().map(|r| r.dx).sum::<i32>() > 60);
        // Lifting releases it, and is no tap.
        out = lift(&mut g, &mut c);
        assert_eq!(presses(&out), [0]);
        // The next touch only moves.
        c += 80;
        let out = drag(&mut g, (3000, 2000), (3500, 2000), 20, 5, &mut c);
        assert_eq!(presses(&out), [0]);
    }

    #[test]
    fn two_taps_click_twice() {
        let (mut g, mut c) = tapped(80);
        let mut out = feed(&mut g, touch(2000, 2000, 5), 4, &mut c);
        assert_eq!(presses(&out), [0]);
        out = lift(&mut g, &mut c);
        assert_eq!(presses(&out), [1, 0]);
    }

    #[test]
    fn resting_after_a_tap_holds_the_button() {
        let (mut g, mut c) = tapped(80);
        assert_eq!(presses(&feed(&mut g, touch(2000, 2000, 5), 30, &mut c)), [0, 1]);
        assert_eq!(presses(&lift(&mut g, &mut c)), [0]);
    }

    #[test]
    fn no_drag_later_elsewhere_or_with_two_fingers() {
        for (gap, x) in [(400, 2000), (80, 3500)] {
            let (mut g, mut c) = tapped(gap);
            let out = drag(&mut g, (x, 2000), (x + 600, 2000), 20, 5, &mut c);
            assert_eq!(presses(&out), [0], "{gap} {x}");
        }
        // A scroll right after a tap: one finger lands a moment before the other.
        let (mut g, mut c) = tapped(80);
        let mut out = feed(&mut g, touch(2000, 2000, 5), 2, &mut c);
        out.extend(drag(&mut g, (2000, 2000), (2000, 1000), 20, 0, &mut c));
        out.extend(lift(&mut g, &mut c));
        assert_eq!(presses(&out), [0]);
        assert!(out.iter().map(|r| r.scroll).sum::<i32>() > 0);
    }

    #[test]
    fn pad_buttons_pass_through() {
        let mut g = Gesture::new(MULTI);
        let mut clock = 0;
        let out = feed(&mut g, Touch { left: true, ..touch(2000, 2000, 5) }, 1, &mut clock);
        assert_eq!(out[0].buttons, 1);
        let out = feed(&mut g, Touch { right: true, ..touch(2000, 2000, 5) }, 1, &mut clock);
        assert_eq!(out[0].buttons, 2);
        // A packet that is not the first finger's changes nothing.
        let out = feed(&mut g, touch(10, 10, 2), 1, &mut clock);
        assert_eq!(out[0].buttons, 0);
    }

    #[test]
    fn stick_and_pad_buttons_merge() {
        let caps = Caps { pass_through: true, ..MULTI };
        let mut s = Synaptics::new(caps);
        let mut out = Vec::new();
        for b in [0x84, 0x09, 0x00, 0xC4, 0x05, 0x02] {
            out.extend_from_slice(s.push(b, 0).as_slice());
        }
        assert_eq!(out, [Report { dx: 5, dy: -2, wheel: 0, scroll: 0, buttons: 1 }]);
        assert_eq!(s.stick_packets, 1);
        // The pad reports a touch with no buttons: the stick's button stays down.
        let mut out = Vec::new();
        for b in encode(touch(2000, 2000, 5)) {
            out.extend_from_slice(s.push(b, 10).as_slice());
        }
        assert_eq!(out[0].buttons, 1);
    }
}
