//! Adding streams together and applying the master volume.

/// Add little-endian 16-bit samples to the sums. `bytes` may be shorter than the sums.
pub fn add(sums: &mut [i32], bytes: &[u8]) {
    for (sum, sample) in sums.iter_mut().zip(bytes.chunks_exact(2)) {
        *sum += i32::from(i16::from_le_bytes([sample[0], sample[1]]));
    }
}

/// The gain for a volume of 0 to 100, in 1/65536ths. The curve is a square, which is close to how
/// loudness is heard: the middle of the slider sounds like the middle.
pub fn gain(volume: u32) -> i64 {
    let v = i64::from(volume.min(100));
    v * v * 65536 / 10_000
}

/// Scale the sums by `gain` and clip them to samples.
pub fn finish(sums: &[i32], gain: i64, out: &mut [i16]) {
    for (out, &sum) in out.iter_mut().zip(sums) {
        *out = ((i64::from(sum) * gain) >> 16).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_add_and_clip() {
        let mut sums = [0i32; 4];
        add(&mut sums, &[0xff, 0x7f, 0x00, 0x80, 0x01, 0x00]);
        add(&mut sums, &[0x01, 0x00, 0xff, 0xff, 0x02, 0x00]);
        let mut out = [9i16; 4];
        finish(&sums, gain(100), &mut out);
        assert_eq!(out, [i16::MAX, i16::MIN, 3, 0]);
    }

    #[test]
    fn volume_is_a_square_curve() {
        assert_eq!((gain(0), gain(50), gain(100), gain(500)), (0, 16384, 65536, 65536));
        let mut out = [0i16; 1];
        finish(&[-1000], gain(50), &mut out);
        assert_eq!(out, [-250]);
    }
}
