//! Intel High Definition Audio: verbs, the codec's widget graph and the search for the paths from
//! a converter to the speaker and the headphone socket. (HDA specification 1.0a, chapters 5-7.)

use alloc::vec;
use alloc::vec::Vec;

/// Parameters read with [`GET_PARAMETER`].
pub mod param {
    pub const VENDOR_ID: u8 = 0x00;
    pub const NODE_COUNT: u8 = 0x04;
    pub const FUNCTION_TYPE: u8 = 0x05;
    pub const WIDGET_CAPS: u8 = 0x09;
    pub const PIN_CAPS: u8 = 0x0C;
    pub const IN_AMP_CAPS: u8 = 0x0D;
    pub const CONNECTION_COUNT: u8 = 0x0E;
    pub const OUT_AMP_CAPS: u8 = 0x12;
}

// Verbs with an 8-bit payload.
pub const GET_PARAMETER: u16 = 0xF00;
pub const GET_CONNECTION_ENTRY: u16 = 0xF02;
pub const SET_CONNECTION: u16 = 0x701;
pub const SET_POWER_STATE: u16 = 0x705;
pub const SET_STREAM_CHANNEL: u16 = 0x706;
pub const SET_PIN_CONTROL: u16 = 0x707;
pub const GET_PIN_SENSE: u16 = 0xF09;
pub const SET_EAPD: u16 = 0x70C;
pub const GET_CONFIG_DEFAULT: u16 = 0xF1C;
// Verbs with a 16-bit payload.
pub const SET_FORMAT: u8 = 0x2;
pub const SET_AMP: u8 = 0x3;

pub const PIN_OUT_ENABLE: u8 = 0x40;
pub const PIN_HEADPHONE_AMP: u8 = 0x80;

/// 48 kHz, 16 bits, two channels, in the form streams and converters take.
pub const FORMAT_48K_16_STEREO: u16 = 0x0011;

pub fn verb(codec: u8, nid: u8, verb: u16, payload: u8) -> u32 {
    u32::from(codec) << 28 | u32::from(nid) << 20 | u32::from(verb) << 8 | u32::from(payload)
}

pub fn long_verb(codec: u8, nid: u8, verb: u8, payload: u16) -> u32 {
    u32::from(codec) << 28 | u32::from(nid) << 20 | u32::from(verb) << 16 | u32::from(payload)
}

/// The payload of [`SET_AMP`]: both channels of the output amplifier, or of input `index`.
pub fn amp(output: bool, index: u8, gain: u8) -> u16 {
    let which: u16 = if output { 0x8000 } else { 0x4000 | u16::from(index & 0xF) << 8 };
    which | 0x3000 | u16::from(gain & 0x7F)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Output,
    Input,
    Mixer,
    Selector,
    Pin,
    Other,
}

#[derive(Debug, Clone)]
pub struct Widget {
    pub nid: u8,
    pub caps: u32,
    pub pin_caps: u32,
    pub config: u32,
    pub out_amp: u32,
    pub in_amp: u32,
    pub connections: Vec<u8>,
}

impl Widget {
    pub fn kind(&self) -> Kind {
        match self.caps >> 20 & 0xF {
            0 => Kind::Output,
            1 => Kind::Input,
            2 => Kind::Mixer,
            3 => Kind::Selector,
            4 => Kind::Pin,
            _ => Kind::Other,
        }
    }
    pub fn has_in_amp(&self) -> bool {
        self.caps & 1 << 1 != 0
    }
    pub fn has_out_amp(&self) -> bool {
        self.caps & 1 << 2 != 0
    }
    pub fn has_power_control(&self) -> bool {
        self.caps & 1 << 10 != 0
    }
    pub fn is_digital(&self) -> bool {
        self.caps & 1 << 9 != 0
    }
    pub fn can_output(&self) -> bool {
        self.pin_caps & 1 << 4 != 0
    }
    pub fn can_drive_headphones(&self) -> bool {
        self.pin_caps & 1 << 3 != 0
    }
    pub fn can_sense(&self) -> bool {
        self.pin_caps & 1 << 2 != 0
    }
    pub fn has_eapd(&self) -> bool {
        self.pin_caps & 1 << 16 != 0
    }
}

/// How an amplifier's widget says to reach 0 dB.
pub fn zero_db(amp_caps: u32) -> u8 {
    (amp_caps & 0x7F) as u8
}

/// The codec answers a connection list in words of four short or two long entries. An entry with
/// its top bit set ends a range that started at the entry before it.
pub fn connections(count_parameter: u32, mut word: impl FnMut(u8) -> u32) -> Vec<u8> {
    let long = count_parameter & 0x80 != 0;
    let count = (count_parameter & 0x7F) as usize;
    let (per_word, bits) = if long { (2, 16) } else { (4, 8) };
    let mut out: Vec<u8> = Vec::new();
    let mut current = 0;
    for i in 0..count {
        if i % per_word == 0 {
            current = word(i as u8);
        }
        let entry = current >> (i % per_word * bits) & ((1 << bits) - 1);
        let range = entry >> (bits - 1) != 0;
        let nid = (entry & ((1 << (bits - 1)) - 1)) as u8;
        match out.last().copied() {
            Some(start) if range => out.extend((start..nid).map(|n| n + 1)),
            _ => out.push(nid),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jack {
    Speaker,
    Headphone,
    LineOut,
}

/// What a pin is wired to, from its configuration default: `None` for pins with nothing on them
/// and for anything that is not an analog output.
pub fn jack(config: u32) -> Option<Jack> {
    // Port connectivity "no physical connection".
    if config >> 30 == 1 {
        return None;
    }
    match config >> 20 & 0xF {
        0 => Some(Jack::LineOut),
        1 => Some(Jack::Speaker),
        2 => Some(Jack::Headphone),
        _ => None,
    }
}

/// A way for sound to get out: the widgets from the pin back to the converter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub jack: Jack,
    /// The pin first and the converter last, each with the index in its connection list of the
    /// next one (0 for the converter).
    pub steps: Vec<(u8, u8)>,
}

impl Path {
    pub fn pin(&self) -> u8 {
        self.steps.first().map_or(0, |s| s.0)
    }
    pub fn converter(&self) -> u8 {
        self.steps.last().map_or(0, |s| s.0)
    }
}

/// The shortest way from `nid` down to an analog output converter.
fn descend(widgets: &[Widget], nid: u8, depth: u32) -> Option<Vec<(u8, u8)>> {
    let widget = widgets.iter().find(|w| w.nid == nid)?;
    if widget.kind() == Kind::Output {
        return (!widget.is_digital()).then(|| vec![(nid, 0)]);
    }
    if depth == 0 || !matches!(widget.kind(), Kind::Pin | Kind::Mixer | Kind::Selector) {
        return None;
    }
    let mut best: Option<Vec<(u8, u8)>> = None;
    for (index, &next) in widget.connections.iter().enumerate() {
        if let Some(rest) = descend(widgets, next, depth - 1)
            && best.as_ref().is_none_or(|b| rest.len() + 1 < b.len())
        {
            let mut steps = vec![(nid, index as u8)];
            steps.extend(rest);
            best = Some(steps);
        }
    }
    best
}

/// Every analog output the codec's wiring describes, with a way to it.
pub fn outputs(widgets: &[Widget]) -> Vec<Path> {
    widgets
        .iter()
        .filter(|w| w.kind() == Kind::Pin && w.can_output() && !w.is_digital())
        .filter_map(|w| Some(Path { jack: jack(w.config)?, steps: descend(widgets, w.nid, 5)? }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widget(nid: u8, kind: u32, connections: &[u8]) -> Widget {
        Widget { nid, caps: kind << 20, pin_caps: 0, config: 0, out_amp: 0, in_amp: 0, connections: connections.to_vec() }
    }

    fn pin(nid: u8, device: u32, connections: &[u8]) -> Widget {
        Widget { pin_caps: 1 << 4, config: device << 20, ..widget(nid, 4, connections) }
    }

    #[test]
    fn verbs_are_packed() {
        assert_eq!(verb(0, 0x14, SET_PIN_CONTROL, PIN_OUT_ENABLE), 0x0147_0740);
        assert_eq!(long_verb(2, 0x02, SET_FORMAT, FORMAT_48K_16_STEREO), 0x2022_0011);
        assert_eq!(amp(true, 0, 0x57), 0xB057);
        assert_eq!(amp(false, 2, 0), 0x7200);
    }

    #[test]
    fn connection_lists_expand_ranges() {
        // 4 entries: 0x02, 0x03, then 0x08 and a range up to 0x0A.
        let list = connections(4, |_| 0x8A_08_03_02);
        assert_eq!(list, [0x02, 0x03, 0x08, 0x09, 0x0A]);
        // Long form, two to a word.
        assert_eq!(connections(0x83, |i| if i == 0 { 0x0003_0002 } else { 0x000C }), [2, 3, 12]);
        assert!(connections(0, |_| panic!("nothing to read")).is_empty());
    }

    #[test]
    fn laptop_speaker_and_headphone_are_found() {
        // Shaped like a Realtek ALC256: the speaker behind a mixer, the socket on a selector.
        let widgets = [
            widget(0x02, 0, &[]),
            widget(0x03, 0, &[]),
            widget(0x06, 0, &[]),
            widget(0x0C, 2, &[0x02]),
            widget(0x0D, 2, &[0x03]),
            pin(0x14, 1, &[0x0D]),
            pin(0x21, 2, &[0x0C, 0x0D]),
            // Not wired to anything.
            Widget { config: 0x4000_0000, ..pin(0x1B, 0, &[0x0C]) },
            // A digital output.
            Widget { caps: 4 << 20 | 1 << 9, ..pin(0x1E, 0, &[0x06]) },
        ];
        let found = outputs(&widgets);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].jack, found[0].pin(), found[0].converter()), (Jack::Speaker, 0x14, 0x03));
        assert_eq!(found[1].steps, [(0x21, 0), (0x0C, 0), (0x02, 0)]);
    }

    #[test]
    fn loops_and_missing_widgets_end_the_search() {
        let widgets = [widget(0x0C, 2, &[0x0D, 0x40]), widget(0x0D, 2, &[0x0C]), pin(0x14, 1, &[0x0C])];
        assert!(outputs(&widgets).is_empty());
    }
}
