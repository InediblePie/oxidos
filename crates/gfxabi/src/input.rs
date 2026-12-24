//! `/dev/input`: a `read` returns whole [`Event`]s. Opening it takes the keyboard away from the
//! console until the handle is closed.

/// Event kinds.
pub mod kind {
    /// `code` is one byte of terminal input, as the console would have received it (arrows and
    /// the like are several events: a VT100 escape sequence).
    pub const KEY: u32 = 1;
    /// The pointer moved by (`x`, `y`); down is positive.
    pub const MOTION: u32 = 2;
    /// Button `code` ([`super::button`]) was pressed (`x` = 1) or released (`x` = 0).
    pub const BUTTON: u32 = 3;
    /// The wheel turned by `y` notches; positive is towards the user (scroll down).
    pub const SCROLL: u32 = 4;
    /// A touchpad's two-finger scroll: the fingers moved `y` 120ths of a wheel notch *down* the
    /// pad (positive), whatever the page then does; "natural" scrolling is the desktop's choice.
    pub const SCROLL_SMOOTH: u32 = 5;
}

pub mod button {
    pub const LEFT: u32 = 0;
    pub const RIGHT: u32 = 1;
    pub const MIDDLE: u32 = 2;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub kind: u32,
    pub code: u32,
    pub x: i32,
    pub y: i32,
}

impl Event {
    pub const SIZE: usize = 16;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        for (i, v) in [self.kind, self.code, self.x as u32, self.y as u32].into_iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8; Self::SIZE]) -> Event {
        let w = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        Event { kind: w(0), code: w(1), x: w(2) as i32, y: w(3) as i32 }
    }
}

/// One report of a mouse or touchpad: movement (down positive), wheel and the buttons held
/// (bit n = button n of [`button`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    /// Two-finger scrolling on a touchpad, in 120ths of a notch, positive for fingers moving
    /// down the pad.
    pub scroll: i32,
    pub buttons: u8,
}

/// Assembles the 3-byte (or, with a wheel, 4-byte) packets of a PS/2 mouse.
#[derive(Default)]
pub struct Ps2Mouse {
    bytes: [u8; 4],
    have: usize,
    pub wheel: bool,
}

impl Ps2Mouse {
    pub const fn new(wheel: bool) -> Ps2Mouse {
        Ps2Mouse { bytes: [0; 4], have: 0, wheel }
    }

    /// Feed one byte from the device; a report once a packet is complete.
    pub fn push(&mut self, byte: u8) -> Option<Report> {
        // Bit 3 of the first byte is always set: without it we have lost our place.
        if self.have == 0 && byte & 0x08 == 0 {
            return None;
        }
        self.bytes[self.have] = byte;
        self.have += 1;
        if self.have < if self.wheel { 4 } else { 3 } {
            return None;
        }
        self.have = 0;
        let [flags, x, y, z] = self.bytes;
        // IntelliMouse: the wheel is the low four bits.
        let wheel = if self.wheel { i32::from(((z << 4) as i8) >> 4) } else { 0 };
        Some(ps2_report(flags, x, y, wheel))
    }
}

/// The three bytes of a PS/2 mouse packet (and a wheel): movement is 9-bit two's complement with
/// the sign in the flags; an overflow is nonsense.
pub fn ps2_report(flags: u8, x: u8, y: u8, wheel: i32) -> Report {
    let axis = |low: u8, sign: u8, overflow: u8| {
        if flags & overflow != 0 {
            0
        } else {
            i32::from(low) - if flags & sign != 0 { 256 } else { 0 }
        }
    };
    Report { dx: axis(x, 0x10, 0x40), dy: -axis(y, 0x20, 0x80), wheel, scroll: 0, buttons: flags & 7 }
}

/// A USB HID boot-protocol mouse report: buttons, x, y and (usually) a wheel.
pub fn usb_mouse(report: &[u8]) -> Option<Report> {
    let [buttons, x, y] = *report.first_chunk::<3>()?;
    Some(Report {
        dx: i32::from(x as i8),
        dy: i32::from(y as i8),
        // HID counts the wheel away from the user as positive.
        wheel: -i32::from(report.get(3).map_or(0, |&w| w as i8)),
        scroll: 0,
        buttons: buttons & 7,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_bytes_round_trip() {
        let e = Event { kind: kind::MOTION, code: 0, x: -3, y: 7 };
        assert_eq!(Event::from_bytes(&e.to_bytes()), e);
    }

    #[test]
    fn ps2_packets() {
        let mut m = Ps2Mouse::new(false);
        assert_eq!(m.push(0x00), None); // not a first byte: skipped
        assert_eq!(m.push(0x29), None); // left button, y negative
        assert_eq!(m.push(5), None);
        assert_eq!(m.push(0xFE), Some(Report { dx: 5, dy: 2, wheel: 0, scroll: 0, buttons: 1 }));
        // Overflow: the movement is dropped, the buttons stay.
        assert_eq!(m.push(0x48 | 2), None);
        assert_eq!(m.push(200), None);
        assert_eq!(m.push(1), Some(Report { dx: 0, dy: -1, wheel: 0, scroll: 0, buttons: 2 }));
    }

    #[test]
    fn ps2_wheel() {
        let mut m = Ps2Mouse::new(true);
        for b in [0x08, 0, 0] {
            assert_eq!(m.push(b), None);
        }
        assert_eq!(m.push(0x0F).unwrap().wheel, -1);
        for b in [0x08, 0, 0] {
            m.push(b);
        }
        assert_eq!(m.push(0x01).unwrap().wheel, 1);
    }

    #[test]
    fn usb_reports() {
        assert_eq!(usb_mouse(&[1, 0xFF, 2]), Some(Report { dx: -1, dy: 2, wheel: 0, scroll: 0, buttons: 1 }));
        assert_eq!(usb_mouse(&[0, 0, 0, 1]).unwrap().wheel, -1);
        assert_eq!(usb_mouse(&[0, 0]), None);
    }
}
