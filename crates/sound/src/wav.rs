//! Reading WAV files and making what they hold into the samples `/dev/audio` takes.

use crate::{CHANNELS, RATE};
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
    /// Bits of one sample: 8 (unsigned), 16, 24 or 32 (signed).
    pub bits: u16,
}

impl Format {
    fn frame_bytes(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bits / 8)
    }
}

/// The format and the sample bytes of a file holding plain (PCM) samples.
pub fn parse(file: &[u8]) -> Option<(Format, &[u8])> {
    if file.get(0..4)? != b"RIFF" || file.get(8..12)? != b"WAVE" {
        return None;
    }
    let short = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let (mut at, mut format) = (12, None);
    loop {
        let (name, size) = (file.get(at..at + 4)?, long(at + 4)? as usize);
        let body = at + 8;
        if name == b"fmt " {
            let kind = short(body)?;
            // 1 = PCM, 0xFFFE = "extensible", which is PCM in the files that matter here.
            if kind != 1 && kind != 0xFFFE {
                return None;
            }
            let f = Format { channels: short(body + 2)?, rate: long(body + 4)?, bits: short(body + 14)? };
            if f.channels == 0 || f.rate == 0 || !matches!(f.bits, 8 | 16 | 24 | 32) {
                return None;
            }
            format = Some(f);
        } else if name == b"data" {
            // A file cut short still plays what it has.
            return Some((format?, &file[body..(body + size).min(file.len())]));
        }
        // Chunks start on even offsets.
        at = body.checked_add(size + (size & 1))?;
    }
}

/// The samples as 48 kHz stereo, little-endian 16-bit. The first two channels are kept, one
/// channel is played on both sides, and another rate is met by straight lines between samples.
pub fn convert(format: Format, data: &[u8]) -> Vec<u8> {
    let frame = format.frame_bytes();
    let frames = data.len() / frame;
    let width = usize::from(format.bits / 8);
    let sample = |i: usize, channel: usize| -> i32 {
        let at = i * frame + channel.min(usize::from(format.channels) - 1) * width;
        match width {
            1 => (i32::from(data[at]) - 128) << 8,
            // The top two bytes of wider samples.
            _ => i32::from(i16::from_le_bytes([data[at + width - 2], data[at + width - 1]])),
        }
    };
    if frames == 0 {
        return Vec::new();
    }
    let out_frames = (frames as u64 * u64::from(RATE) / u64::from(format.rate)) as usize;
    let mut out = Vec::with_capacity(out_frames * CHANNELS * 2);
    for n in 0..out_frames {
        // Where this output frame falls in the input, in 1/65536ths of a frame.
        let at = n as u64 * u64::from(format.rate) * 65536 / u64::from(RATE);
        let (i, part) = ((at >> 16) as usize, (at & 0xFFFF) as i64);
        for channel in 0..CHANNELS {
            let a = i64::from(sample(i, channel));
            let b = i64::from(sample((i + 1).min(frames - 1), channel));
            out.extend_from_slice(&((a + ((b - a) * part >> 16)) as i16).to_le_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn file(format: Format, data: &[u8]) -> Vec<u8> {
        let mut f = vec![];
        f.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        f.extend_from_slice(&16u32.to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&format.channels.to_le_bytes());
        f.extend_from_slice(&format.rate.to_le_bytes());
        f.extend_from_slice(&(format.rate * format.frame_bytes() as u32).to_le_bytes());
        f.extend_from_slice(&(format.frame_bytes() as u16).to_le_bytes());
        f.extend_from_slice(&format.bits.to_le_bytes());
        f.extend_from_slice(b"LIST\x03\0\0\0abc\0data");
        f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        f.extend_from_slice(data);
        f
    }

    #[test]
    fn mono_at_half_the_rate_is_doubled_on_both_sides() {
        let format = Format { rate: 24_000, channels: 1, bits: 16 };
        let bytes = file(format, &[100i16.to_le_bytes(), 300i16.to_le_bytes()].concat());
        let (found, data) = parse(&bytes).unwrap();
        assert_eq!(found, format);
        let out: Vec<i16> = convert(found, data).chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(out, [100, 100, 200, 200, 300, 300, 300, 300]);
    }

    #[test]
    fn other_widths_and_rubbish() {
        let out = convert(Format { rate: RATE, channels: 2, bits: 8 }, &[255, 0]);
        assert_eq!(out, [0x00, 0x7F, 0x00, 0x80]);
        assert_eq!(convert(Format { rate: RATE, channels: 2, bits: 24 }, &[9, 2, 1, 9, 4, 3]), [2, 1, 4, 3]);
        assert!(parse(b"RIFF\0\0\0\0WAVEdata\0\0\0\0").is_none());
        assert!(parse(b"ID3\x04").is_none());
    }
}
