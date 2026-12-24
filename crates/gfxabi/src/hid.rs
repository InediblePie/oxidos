//! HID over I2C touchpads: the device's descriptor, the report descriptor (just enough of it) and
//! the decoding of a Windows Precision Touchpad's input reports into a [`Frame`] for
//! [`crate::touchpad::Gesture`]. Pure logic, host-tested; `kernel/src/i2chid.rs` moves the bytes.

use crate::input::Report;
use crate::touchpad::Frame;
use alloc::vec;
use alloc::vec::Vec;

/// The HID descriptor a device returns from its descriptor register (30 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HidDescriptor {
    pub report_desc_len: u16,
    pub report_desc_reg: u16,
    pub input_reg: u16,
    pub max_input_len: u16,
    pub output_reg: u16,
    pub max_output_len: u16,
    pub command_reg: u16,
    pub data_reg: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

impl HidDescriptor {
    pub fn parse(b: &[u8]) -> Option<HidDescriptor> {
        let w = |i: usize| b.get(i..i + 2).map(|v| u16::from_le_bytes([v[0], v[1]]));
        if w(0)? != 30 || w(2)? != 0x0100 {
            return None;
        }
        let d = HidDescriptor {
            report_desc_len: w(4)?,
            report_desc_reg: w(6)?,
            input_reg: w(8)?,
            max_input_len: w(10)?,
            output_reg: w(12)?,
            max_output_len: w(14)?,
            command_reg: w(16)?,
            data_reg: w(18)?,
            vendor: w(20)?,
            product: w(22)?,
            version: w(24)?,
        };
        // A device that answers with rubbish (or a bus that floats) is not one.
        (d.report_desc_len >= 8 && d.report_desc_len <= 8192 && d.max_input_len >= 3 && d.max_input_len <= 512).then_some(d)
    }
}

/// Opcodes of the command register.
pub mod opcode {
    pub const RESET: u8 = 1;
    pub const SET_REPORT: u8 = 3;
    pub const SET_POWER: u8 = 8;
}

/// The four bytes written to a device's command register.
pub fn command(command_reg: u16, opcode: u8, arg: u8) -> [u8; 4] {
    let r = command_reg.to_le_bytes();
    [r[0], r[1], arg, opcode]
}

/// What to write to set feature report `id` to `payload`: the command register with SET_REPORT,
/// then the data register, a length and the report (id first when it is not 0).
pub fn set_feature(d: &HidDescriptor, id: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&d.command_reg.to_le_bytes());
    out.push(3 << 4 | id.min(0x0F));
    out.push(opcode::SET_REPORT);
    if id >= 0x0F {
        out.push(id);
    }
    out.extend_from_slice(&d.data_reg.to_le_bytes());
    let length = 2 + u16::from(id != 0) + payload.len() as u16;
    out.extend_from_slice(&length.to_le_bytes());
    if id != 0 {
        out.push(id);
    }
    out.extend_from_slice(payload);
    out
}

/// One input item of the report descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub report_id: u8,
    /// From the first data bit after the report id.
    pub bit: u32,
    pub size: u8,
    pub signed: bool,
    pub page: u16,
    pub usage: u16,
    pub min: i32,
    pub max: i32,
    /// A relative quantity (a mouse's movement), not a position.
    pub relative: bool,
    /// Which finger collection it sits in.
    pub finger: Option<u8>,
}

/// What the report descriptor holds that we care about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub fields: Vec<Field>,
    /// Feature items (settings the host can write), and the size in bits of each feature report.
    pub features: Vec<Field>,
    pub feature_bits: Vec<(u8, u32)>,
    /// Some report carries an id byte (then every report starts with it).
    pub has_ids: bool,
}

const PAGE_GENERIC: u16 = 0x01;
const PAGE_BUTTON: u16 = 0x09;
const PAGE_DIGITIZER: u16 = 0x0D;

fn sign_extend(v: u32, size: u8) -> i32 {
    if size == 0 || size >= 32 {
        return v as i32;
    }
    let shift = 32 - u32::from(size);
    ((v << shift) as i32) >> shift
}

/// `size` bits at bit `bit` of `data`, little-endian bit order; zero past the end.
pub fn bits(data: &[u8], bit: u32, size: u8) -> u32 {
    let mut v = 0u32;
    for i in 0..u32::from(size.min(32)) {
        let at = bit + i;
        let byte = data.get((at / 8) as usize).copied().unwrap_or(0);
        v |= u32::from(byte >> (at % 8) & 1) << i;
    }
    v
}

impl Layout {
    /// Walk a report descriptor, noting every input variable.
    pub fn parse(desc: &[u8]) -> Layout {
        #[derive(Clone, Copy, Default)]
        struct Global {
            page: u16,
            min: i32,
            max: i32,
            size: u8,
            count: u32,
            id: u8,
        }
        let mut g = Global::default();
        let mut stack: Vec<Global> = Vec::new();
        let mut usages: Vec<u16> = Vec::new();
        let (mut umin, mut umax) = (None::<u16>, None::<u16>);
        // (page, usage) of each open collection; the finger slots counted per report id.
        let mut collections: Vec<(u16, u16, Option<u8>)> = Vec::new();
        let mut fingers: Vec<(u8, u8)> = Vec::new();
        let mut offsets: Vec<(u8, u32)> = Vec::new();
        let mut feature_offsets: Vec<(u8, u32)> = Vec::new();
        let mut out = Layout::default();
        let mut i = 0;
        while i < desc.len() {
            let prefix = desc[i];
            i += 1;
            // A long item: skip it.
            if prefix == 0xFE {
                let n = usize::from(desc.get(i).copied().unwrap_or(0));
                i += 2 + n;
                continue;
            }
            let size = match prefix & 3 {
                3 => 4,
                n => usize::from(n),
            };
            let (kind, tag) = (prefix >> 2 & 3, prefix >> 4);
            let raw = desc.get(i..i + size).unwrap_or(&[]);
            i += size;
            let unsigned = raw.iter().enumerate().fold(0u32, |a, (k, &b)| a | u32::from(b) << (8 * k));
            let signed = sign_extend(unsigned, (size * 8) as u8);
            match (kind, tag) {
                // Main items.
                // Input (8) and Feature (0xB) items; outputs only use up their usages.
                (0, 0x8 | 0xB) => {
                    let flags = unsigned;
                    let id = g.id;
                    let feature = tag == 0xB;
                    let slot = match if feature { feature_offsets.iter_mut().find(|o| o.0 == id) } else { offsets.iter_mut().find(|o| o.0 == id) } {
                        Some(o) => o,
                        None => {
                            let list = if feature { &mut feature_offsets } else { &mut offsets };
                            list.push((id, 0));
                            list.last_mut().unwrap()
                        }
                    };
                    let constant = flags & 1 != 0;
                    let variable = flags & 2 != 0;
                    let finger = collections.iter().rev().find_map(|c| c.2);
                    for n in 0..g.count {
                        if !constant && variable {
                            let usage = match (usages.get(n as usize), usages.last(), umin) {
                                (Some(&u), _, _) => Some(u),
                                (None, Some(&u), _) if umin.is_none() => Some(u),
                                (_, _, Some(lo)) => {
                                    let u = lo.saturating_add(n as u16);
                                    (umax.is_none_or(|hi| u <= hi)).then_some(u)
                                }
                                _ => None,
                            };
                            if let Some(usage) = usage {
                                let list = if feature { &mut out.features } else { &mut out.fields };
                                list.push(Field {
                                    report_id: id,
                                    bit: slot.1 + n * u32::from(g.size),
                                    size: g.size,
                                    signed: g.min < 0,
                                    page: g.page,
                                    usage,
                                    min: g.min,
                                    max: g.max,
                                    relative: flags & 4 != 0,
                                    finger,
                                });
                            }
                        }
                    }
                    slot.1 += g.count * u32::from(g.size);
                    usages.clear();
                    (umin, umax) = (None, None);
                }
                (0, 0xA) => {
                    let usage = usages.last().copied().unwrap_or(0);
                    let finger = if g.page == PAGE_DIGITIZER && usage == 0x22 {
                        // A new finger slot in this report.
                        let id = g.id;
                        let n = match fingers.iter_mut().find(|f| f.0 == id) {
                            Some(f) => {
                                f.1 += 1;
                                f.1
                            }
                            None => {
                                fingers.push((id, 0));
                                0
                            }
                        };
                        Some(n)
                    } else {
                        None
                    };
                    collections.push((g.page, usage, finger));
                    usages.clear();
                    (umin, umax) = (None, None);
                }
                (0, 0xC) => {
                    collections.pop();
                }
                (0, _) => {
                    usages.clear();
                    (umin, umax) = (None, None);
                }
                // Global items.
                (1, 0x0) => g.page = unsigned as u16,
                (1, 0x1) => g.min = signed,
                (1, 0x2) => {
                    // A maximum with the top bit set that fits an unsigned field is not negative.
                    g.max = if g.min >= 0 { unsigned as i32 } else { signed };
                }
                (1, 0x7) => g.size = unsigned as u8,
                (1, 0x8) => {
                    g.id = unsigned as u8;
                    out.has_ids = true;
                }
                (1, 0x9) => g.count = unsigned,
                (1, 0xA) => stack.push(g),
                (1, 0xB) => {
                    if let Some(p) = stack.pop() {
                        g = p;
                    }
                }
                // Local items.
                (2, 0x0) => usages.push(unsigned as u16),
                (2, 0x1) => umin = Some(unsigned as u16),
                (2, 0x2) => umax = Some(unsigned as u16),
                _ => {}
            }
        }
        out.feature_bits = feature_offsets;
        out
    }

    /// The feature reports that switch a Windows Precision Touchpad from mouse emulation to its
    /// real reports: the input mode (touchpad = 3) and the surface and button switches (on).
    /// `(report id, bytes)`, bytes without the id.
    pub fn touchpad_mode(&self) -> Vec<(u8, Vec<u8>)> {
        let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
        for f in &self.features {
            let value = match (f.page, f.usage) {
                (PAGE_DIGITIZER, 0x52) => 3,
                (PAGE_DIGITIZER, 0x57 | 0x58) => 1,
                _ => continue,
            };
            let bits = self.feature_bits.iter().find(|b| b.0 == f.report_id).map_or(8, |b| b.1);
            let slot = match out.iter().position(|o| o.0 == f.report_id) {
                Some(i) => i,
                None => {
                    out.push((f.report_id, vec![0; bits.div_ceil(8) as usize]));
                    out.len() - 1
                }
            };
            for i in 0..u32::from(f.size) {
                if value >> i & 1 != 0 {
                    let at = f.bit + i;
                    if let Some(b) = out[slot].1.get_mut((at / 8) as usize) {
                        *b |= 1 << (at % 8);
                    }
                }
            }
        }
        out
    }

    fn field(&self, id: u8, page: u16, usage: u16, finger: Option<u8>) -> Option<&Field> {
        self.fields.iter().find(|f| f.report_id == id && f.page == page && f.usage == usage && f.finger == finger)
    }
}

/// One finger's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Contact {
    tip: Field,
    x: Field,
    y: Field,
    /// Zero when the pad takes the contact for a palm.
    confidence: Option<Field>,
}

/// The touchpad's contacts and buttons in the report that has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pad {
    report_id: u8,
    has_ids: bool,
    contacts: Vec<Contact>,
    count: Option<Field>,
    /// Buttons 1 to 3 of the touchpad report: 1 is a clickpad's own click, 2 and 3 are
    /// separate left and right buttons (as Windows Precision Touchpads number them).
    buttons: [Option<Field>; 3],
    /// Pad units are scaled to about 4000 across; this is that factor in 1/1024ths.
    scale: i32,
}

/// The width the gesture code expects a pad to have.
const WIDTH: i32 = 4000;

impl Pad {
    /// The touchpad report in `layout`, if it has one.
    pub fn from_layout(layout: &Layout) -> Option<Pad> {
        let mut best: Option<(u8, Vec<Contact>)> = None;
        let mut ids: Vec<u8> = layout.fields.iter().map(|f| f.report_id).collect();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let mut contacts = Vec::new();
            for slot in 0..32u8 {
                let f = Some(slot);
                let (Some(&tip), Some(&x), Some(&y)) = (
                    layout.field(id, PAGE_DIGITIZER, 0x42, f),
                    layout.field(id, PAGE_GENERIC, 0x30, f),
                    layout.field(id, PAGE_GENERIC, 0x31, f),
                ) else {
                    continue;
                };
                contacts.push(Contact { tip, x, y, confidence: layout.field(id, PAGE_DIGITIZER, 0x47, f).copied() });
            }
            if !contacts.is_empty() && best.as_ref().is_none_or(|b| contacts.len() > b.1.len()) {
                best = Some((id, contacts));
            }
        }
        let (report_id, contacts) = best?;
        let range = (contacts[0].x.max - contacts[0].x.min).max(1);
        Some(Pad {
            report_id,
            has_ids: layout.has_ids,
            count: layout.field(report_id, PAGE_DIGITIZER, 0x54, None).copied(),
            buttons: [1, 2, 3].map(|usage| layout.field(report_id, PAGE_BUTTON, usage, None).copied()),
            scale: (i64::from(WIDTH) * 1024 / i64::from(range)) as i32,
            contacts,
        })
    }

    pub fn report_id(&self) -> u8 {
        self.report_id
    }

    /// How many fingers one report can describe.
    pub fn slots(&self) -> usize {
        self.contacts.len()
    }

    /// Decode one input report (id byte first when the descriptor uses ids, no length word) into
    /// the pad's state. A pad that holds fewer contacts per report than there are contacts sends
    /// several reports for one state (the first says how many there are altogether, the others
    /// say 0), so the state is complete only when `asm` says so. A contact that has just lifted
    /// is one of them, with its tip switch off. `None` for a report of another kind or the
    /// middle of such a series.
    pub fn decode(&self, asm: &mut Assembler, report: &[u8]) -> Option<Frame> {
        let data = if self.has_ids {
            let (&id, rest) = report.split_first()?;
            if id != self.report_id {
                return None;
            }
            rest
        } else {
            report
        };
        let get = |f: &Field| {
            let v = bits(data, f.bit, f.size);
            if f.signed { sign_extend(v, f.size) } else { v as i32 }
        };
        // How many of this report's slots describe a contact of the state.
        let slots = match self.count.as_ref().map(|c| get(c).clamp(0, 255) as u8) {
            // No count: one report is one state.
            None => {
                *asm = Assembler::default();
                self.contacts.len()
            }
            Some(count) => {
                if count > 0 {
                    // A new state (a stale half-finished one is dropped).
                    *asm = Assembler { expected: count, ..Assembler::default() };
                } else if asm.seen >= asm.expected && self.contacts.iter().any(|c| get(&c.tip) != 0) {
                    // The rest of a series whose start was lost: it says nothing by itself.
                    return None;
                }
                // With nothing expected this is a state without contacts (a button alone).
                usize::from(asm.expected.saturating_sub(asm.seen)).min(self.contacts.len())
            }
        };
        for c in &self.contacts[..slots] {
            asm.seen = asm.seen.saturating_add(1);
            if get(&c.tip) != 0 {
                asm.fingers += 1;
                asm.sum_x += i64::from(get(&c.x) - c.x.min);
                asm.sum_y += i64::from(get(&c.y) - c.y.min);
                asm.palm |= c.confidence.as_ref().is_some_and(|f| get(f) == 0);
            }
        }
        if asm.seen < asm.expected {
            return None;
        }
        let pressed = |i: usize| self.buttons[i].as_ref().is_some_and(|f| get(f) != 0);
        let n = i64::from(asm.fingers.max(1));
        let scale = i64::from(self.scale);
        let frame = Frame {
            fingers: asm.fingers,
            x: (asm.sum_x / n * scale / 1024) as i32,
            y: (asm.sum_y / n * scale / 1024) as i32,
            left: pressed(0) || pressed(1),
            right: pressed(2),
            palm: asm.palm,
        };
        *asm = Assembler::default();
        Some(frame)
    }
}

/// Collects the contacts of a series of reports into one state of the pad.
#[derive(Debug, Default)]
pub struct Assembler {
    /// Contacts the series announced, and how many have been described.
    expected: u8,
    seen: u8,
    /// Those of them that are touching, and the sum of their positions.
    fingers: u8,
    sum_x: i64,
    sum_y: i64,
    palm: bool,
}

/// A mouse report in the same device (the physical buttons, a pointing stick).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mouse {
    report_id: u8,
    has_ids: bool,
    buttons: Vec<Field>,
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
}

impl Mouse {
    /// The report with relative X and Y, if there is one.
    pub fn from_layout(layout: &Layout) -> Option<Mouse> {
        let first = layout.fields.iter().find(|f| f.page == PAGE_GENERIC && f.usage == 0x30 && f.relative)?;
        let id = first.report_id;
        let pick = |page: u16, usage: u16| layout.fields.iter().find(|f| f.report_id == id && f.page == page && f.usage == usage).copied();
        let buttons = (1..=3).filter_map(|u| pick(PAGE_BUTTON, u)).collect();
        Some(Mouse { report_id: id, has_ids: layout.has_ids, buttons, x: pick(PAGE_GENERIC, 0x30), y: pick(PAGE_GENERIC, 0x31), wheel: pick(PAGE_GENERIC, 0x38) })
    }

    pub fn report_id(&self) -> u8 {
        self.report_id
    }

    pub fn decode(&self, report: &[u8]) -> Option<Report> {
        let data = if self.has_ids {
            let (&id, rest) = report.split_first()?;
            if id != self.report_id {
                return None;
            }
            rest
        } else {
            report
        };
        let get = |f: &Field| {
            let v = bits(data, f.bit, f.size);
            if f.signed { sign_extend(v, f.size) } else { v as i32 }
        };
        let mut buttons = 0u8;
        for f in &self.buttons {
            if get(f) != 0 {
                buttons |= 1 << (f.usage - 1);
            }
        }
        Some(Report {
            dx: self.x.as_ref().map_or(0, get),
            dy: self.y.as_ref().map_or(0, get),
            // HID counts the wheel away from the user as positive.
            wheel: -self.wheel.as_ref().map_or(0, get),
            scroll: 0,
            buttons,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shortened but realistic Precision Touchpad descriptor: two fingers, a count, a button.
    fn descriptor() -> Vec<u8> {
        let mut d = vec![
            0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01, // Digitizer, Touch Pad, Application
            0x85, 0x04, // Report ID 4
        ];
        for _ in 0..2 {
            d.extend_from_slice(&[
                0x05, 0x0D, 0x09, 0x22, 0xA1, 0x02, // Finger
                0x15, 0x00, 0x25, 0x01, 0x09, 0x47, 0x09, 0x42, 0x75, 0x01, 0x95, 0x02, 0x81, 0x02, // confidence, tip
                0x95, 0x06, 0x81, 0x03, // padding
                0x75, 0x08, 0x95, 0x01, 0x25, 0x0F, 0x09, 0x51, 0x81, 0x02, // contact id
                0x05, 0x01, 0x15, 0x00, 0x26, 0x00, 0x0F, 0x75, 0x10, 0x09, 0x30, 0x81, 0x02, // x 0..3840, 16 bits
                0x26, 0xC0, 0x07, 0x09, 0x31, 0x81, 0x02, // y 0..1984
                0xC0,
            ]);
        }
        d.extend_from_slice(&[
            0x05, 0x0D, 0x09, 0x54, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, // contact count
            0x05, 0x09, 0x09, 0x01, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, 0x81, 0x02, // button 1
            0x95, 0x07, 0x81, 0x03, 0xC0,
        ]);
        d
    }

    #[test]
    fn hid_descriptor() {
        let mut b = vec![30, 0, 0, 1, 0x2F, 0x02, 0x21, 0, 0x22, 0, 0x40, 0, 0x23, 0, 0x40, 0, 0x24, 0, 0x25, 0];
        b.extend_from_slice(&[0xCB, 0x06, 0x13, 0x7A, 0x01, 0x00, 0, 0, 0, 0]);
        let d = HidDescriptor::parse(&b).unwrap();
        assert_eq!((d.report_desc_len, d.report_desc_reg, d.input_reg, d.max_input_len, d.command_reg, d.data_reg), (0x22F, 0x21, 0x22, 0x40, 0x24, 0x25));
        assert_eq!((d.vendor, d.product), (0x06CB, 0x7A13));
        assert_eq!(HidDescriptor::parse(&[0xFF; 30]), None);
        assert_eq!(HidDescriptor::parse(&[0; 30]), None);
        assert_eq!(command(0x24, opcode::SET_POWER, 0), [0x24, 0, 0, 8]);
    }

    #[test]
    fn layout_finds_the_fingers() {
        let layout = Layout::parse(&descriptor());
        assert!(layout.has_ids);
        let pad = Pad::from_layout(&layout).unwrap();
        assert_eq!((pad.report_id(), pad.slots()), (4, 2));
        let first = layout.fields.iter().find(|f| f.usage == 0x30 && f.finger == Some(0)).unwrap();
        // confidence, tip, 6 padding bits, id (8 bits), then x.
        assert_eq!((first.bit, first.size, first.max), (16, 16, 3840));
        let second = layout.fields.iter().find(|f| f.usage == 0x30 && f.finger == Some(1)).unwrap();
        assert_eq!(second.bit, 48 + 16);
    }

    fn report(a: Option<(u16, u16)>, b: Option<(u16, u16)>, count: u8, button: bool) -> Vec<u8> {
        let mut r = vec![4u8];
        for f in [a, b] {
            // flags: confidence + tip, then id in the high nibble of the next byte
            r.push(if f.is_some() { 3 } else { 0 });
            r.push(0);
            let (x, y) = f.unwrap_or((0, 0));
            r.extend_from_slice(&x.to_le_bytes());
            r.extend_from_slice(&y.to_le_bytes());
        }
        r.push(count);
        r.push(u8::from(button));
        r
    }

    #[test]
    fn decode_contacts() {
        let pad = Pad::from_layout(&Layout::parse(&descriptor())).unwrap();
        let mut asm = Assembler::default();
        // Nothing touches.
        let f = pad.decode(&mut asm, &report(None, None, 0, false)).unwrap();
        assert_eq!(f.fingers, 0);
        // One finger in the middle of a 3840 wide pad: about 2000 of 4000.
        let f = pad.decode(&mut asm, &report(Some((1920, 990)), None, 1, false)).unwrap();
        assert_eq!(f.fingers, 1);
        assert!((f.x - 2000).abs() < 8, "{f:?}");
        assert!((f.y - 1031).abs() < 8, "{f:?}");
        // Two fingers: the middle of both.
        let f = pad.decode(&mut asm, &report(Some((1000, 500)), Some((2000, 900)), 2, true)).unwrap();
        assert_eq!(f.fingers, 2);
        assert!(f.left && !f.right);
        assert!((f.x - 1562).abs() < 8, "{f:?}");
        // A report of another id is not ours.
        let mut r = report(None, None, 0, false);
        r[0] = 9;
        assert_eq!(pad.decode(&mut asm, &r), None);
    }

    /// The report descriptor of the Latitude 7490's touchpad (ALPS 044E:121F, DELL081C).
    const ALPS: &str = "05010902a10185010901a10005091901290315002501750195038102950581010501093009311581257f750895028106093895018106050c0a38028106c0c0050d0905a10185080922a1021500250109470942950275018102950175032505095181027501950381030501150026af047510550e65110930350046e8039501810226570246f40109318102c0550c66011047ffff000027ffff000075109501050d0956810209542505950175088102050909020903250175019502810295068103050d85090955750895012505b1020600ff850a09c5150026ff007508960001b102c00601ff0901a10185030901150026ff007508951b810285040902951b8102850509039507b102850609048102c00602ff0901a1018507090295867508b102c0050d090ea101850b0922a10209521500250a75089501b102c00922a100850c09570958750195022501b1029506b103c0c0";

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// An input report 8 of that pad: one contact, then the scan time, count and buttons.
    fn alps(tip: bool, x: u16, y: u16, count: u8) -> Vec<u8> {
        let mut r = vec![8u8, 1 | u8::from(tip) << 1];
        r.extend_from_slice(&x.to_le_bytes());
        r.extend_from_slice(&y.to_le_bytes());
        r.extend_from_slice(&[0x10, 0x00, count, 0]);
        r
    }

    #[test]
    fn the_latitudes_touchpad() {
        let layout = Layout::parse(&unhex(ALPS));
        let pad = Pad::from_layout(&layout).unwrap();
        // One contact per report, a pad 1200 x 600 units: scaled to 4000 across.
        assert_eq!((pad.report_id(), pad.slots()), (8, 1));
        let mouse = Mouse::from_layout(&layout).unwrap();
        assert_eq!(mouse.report_id(), 1);
        let mut asm = Assembler::default();
        // One finger in the middle.
        let f = pad.decode(&mut asm, &alps(true, 600, 300, 1)).unwrap();
        assert_eq!(f.fingers, 1);
        assert!((f.x - 2000).abs() < 8 && (f.y - 1000).abs() < 8, "{f:?}");
        // It lifts.
        let f = pad.decode(&mut asm, &alps(false, 600, 300, 1)).unwrap();
        assert_eq!(f.fingers, 0);
        // Two fingers: nothing until the second report of the pair, then their middle.
        assert_eq!(pad.decode(&mut asm, &alps(true, 300, 100, 2)), None);
        let f = pad.decode(&mut asm, &alps(true, 500, 200, 0)).unwrap();
        assert_eq!(f.fingers, 2);
        assert!((f.x - 1333).abs() < 8 && (f.y - 500).abs() < 8, "{f:?}");
        // The next pair starts afresh; so does a single finger after it.
        assert_eq!(pad.decode(&mut asm, &alps(true, 310, 110, 2)), None);
        assert_eq!(pad.decode(&mut asm, &alps(true, 510, 210, 0)).unwrap().fingers, 2);
        assert_eq!(pad.decode(&mut asm, &alps(true, 400, 400, 1)).unwrap().fingers, 1);
        // The mouse report: buttons 1 and 3, movement, wheel (away from the user is up).
        let r = mouse.decode(&[1, 0b101, 5, 0xFD, 1, 0]).unwrap();
        assert_eq!(r, Report { dx: 5, dy: -3, wheel: -1, scroll: 0, buttons: 0b101 });
        assert_eq!(mouse.decode(&[8, 0, 0, 0, 0, 0]), None);
    }

    /// Reports recorded from that pad (ALPS 044E:121F in a Latitude 7490), one gesture each.
    #[test]
    fn recorded_reports() {
        let pad = Pad::from_layout(&Layout::parse(&unhex(ALPS))).unwrap();
        let mut asm = Assembler::default();
        let mut frame = |hex: &str| pad.decode(&mut asm, &unhex(hex)).map(|f| (f.fingers, f.left, f.right));
        // Two fingers: the first report says two, the second nought.
        assert_eq!(frame("0803360332026cff0200"), None);
        // One of them lifts: it is still among the two, with its tip switch off.
        assert_eq!(frame("0805e10157026cff0000"), Some((1, false, false)));
        assert_eq!(frame("0803360335029bff0100"), Some((1, false, false)));
        // The other lifts.
        assert_eq!(frame("08013103550239050100"), Some((0, false, false)));
        // Both at once.
        assert_eq!(frame("0801f4012100eb9e0200"), None);
        assert_eq!(frame("08056d031900eb9e0000"), Some((0, false, false)));
        // The buttons below the pad, pressed and let go, come by themselves.
        assert_eq!(frame("080000000000d3620001"), Some((0, true, false)));
        assert_eq!(frame("080000000000d7670000"), Some((0, false, false)));
        assert_eq!(frame("080000000000e5920002"), Some((0, false, true)));
        assert_eq!(frame("08000000000010980000"), Some((0, false, false)));
        // The second report of a pair whose first was lost says nothing.
        assert_eq!(frame("0803360335029bff0000"), None);
    }

    #[test]
    fn switching_to_touchpad_mode() {
        let layout = Layout::parse(&unhex(ALPS));
        // Report 0x0B holds the input mode (one byte), 0x0C the two switches (bits 0 and 1).
        assert_eq!(layout.touchpad_mode(), vec![(0x0B, vec![3]), (0x0C, vec![3])]);
        let d = HidDescriptor { report_desc_len: 339, report_desc_reg: 2, input_reg: 3, max_input_len: 0x1E, output_reg: 0, max_output_len: 0, command_reg: 5, data_reg: 6, vendor: 0x44E, product: 0x121F, version: 0x232 };
        // As Linux's i2c-hid writes it: command reg, type<<4|id, SET_REPORT, data reg, length, id, data.
        assert_eq!(set_feature(&d, 0x0B, &[3]), vec![5, 0, 0x3B, 3, 6, 0, 4, 0, 0x0B, 3]);
        assert_eq!(set_feature(&d, 0x12, &[1, 2]), vec![5, 0, 0x3F, 3, 0x12, 6, 0, 5, 0, 0x12, 1, 2]);
        // A keyboard has nothing to switch.
        assert_eq!(Layout::parse(&[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0]).touchpad_mode(), vec![]);
    }

    #[test]
    fn bit_extraction() {
        assert_eq!(bits(&[0b1010_0101, 0xFF], 4, 8), 0xFA);
        assert_eq!(bits(&[0x34, 0x12], 0, 16), 0x1234);
        assert_eq!(bits(&[1], 8, 4), 0);
        assert_eq!(sign_extend(0xF, 4), -1);
    }

    #[test]
    fn not_a_touchpad() {
        // A keyboard-ish descriptor has no fingers.
        let kbd = [0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0xC0];
        assert_eq!(Pad::from_layout(&Layout::parse(&kbd)), None);
    }
}
