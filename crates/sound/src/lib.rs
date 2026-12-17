//! What the kernel and userland share for sound (ADR 0028): the format and status of
//! `/dev/audio`, mixing, and the hardware-independent half of the Intel High Definition Audio
//! driver.
//!
//! `/dev/audio` takes interleaved stereo signed 16-bit little-endian samples at [`RATE`]. Every
//! open file is its own stream; the kernel mixes them. A `write` blocks while the stream's buffer
//! is full (or fails with `Again` if the file is non-blocking), and a `read` returns a [`Status`].

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod hda;
pub mod mix;
pub mod wav;

/// Frames a second.
pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// One frame is a sample for each channel.
pub const FRAME_BYTES: usize = CHANNELS * 2;
/// What a stream can hold that the mixer has not taken: 200 ms.
pub const STREAM_FRAMES: usize = RATE as usize / 5;

/// What a `read` of `/dev/audio` returns about that file's stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    /// Frames ever accepted by `write`.
    pub written: u64,
    /// Frames of this stream that have left the speaker.
    pub played: u64,
    /// Frames a `write` would take now without waiting.
    pub space: u64,
    pub rate: u32,
    pub channels: u32,
}

impl Status {
    pub const SIZE: usize = 32;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0; Self::SIZE];
        out[0..8].copy_from_slice(&self.written.to_le_bytes());
        out[8..16].copy_from_slice(&self.played.to_le_bytes());
        out[16..24].copy_from_slice(&self.space.to_le_bytes());
        out[24..28].copy_from_slice(&self.rate.to_le_bytes());
        out[28..32].copy_from_slice(&self.channels.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8; Self::SIZE]) -> Status {
        let long = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default());
        let short = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default());
        Status { written: long(0), played: long(8), space: long(16), rate: short(24), channels: short(28) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips() {
        let s = Status { written: 1 << 40, played: 7, space: 9600, rate: RATE, channels: 2 };
        assert_eq!(Status::decode(&s.encode()), s);
    }
}
