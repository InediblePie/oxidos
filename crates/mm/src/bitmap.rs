//! Bitmap physical frame allocator. One bit per frame: 1 = used, 0 = free.
//! Frame numbers are indices from physical address 0 (`frame * PAGE_SIZE`).

#[derive(Debug, PartialEq, Eq)]
pub enum FreeError {
    OutOfRange,
    DoubleFree,
}

pub struct FrameBitmap<'a> {
    bits: &'a mut [u64],
    frames: usize,
    free: usize,
    /// Word index where the next search starts (next-fit).
    hint: usize,
}

impl<'a> FrameBitmap<'a> {
    /// Number of `u64` words needed to track `frames` frames.
    pub const fn words_needed(frames: usize) -> usize {
        frames.div_ceil(64)
    }

    /// Create an allocator with every frame marked used. Panics if `storage` is too small.
    pub fn new(storage: &'a mut [u64], frames: usize) -> Self {
        assert!(storage.len() >= Self::words_needed(frames), "bitmap storage too small");
        let words = Self::words_needed(frames);
        let bits = &mut storage[..words];
        bits.fill(u64::MAX);
        Self { bits, frames, free: 0, hint: 0 }
    }

    pub fn total_frames(&self) -> usize {
        self.frames
    }

    pub fn free_frames(&self) -> usize {
        self.free
    }

    fn get(&self, f: usize) -> bool {
        self.bits[f / 64] & (1 << (f % 64)) != 0
    }

    fn set(&mut self, f: usize, used: bool) {
        if used {
            self.bits[f / 64] |= 1 << (f % 64);
        } else {
            self.bits[f / 64] &= !(1 << (f % 64));
        }
    }

    pub fn is_used(&self, f: usize) -> bool {
        f >= self.frames || self.get(f)
    }

    /// Mark `[start, start+count)` free (clamped to the tracked range). Used at init for usable regions.
    pub fn mark_free(&mut self, start: usize, count: usize) {
        let end = start.saturating_add(count).min(self.frames);
        for f in start..end {
            if self.get(f) {
                self.set(f, false);
                self.free += 1;
            }
        }
    }

    /// Mark `[start, start+count)` used (clamped). Used to carve out the bitmap itself, early tables, etc.
    pub fn mark_used(&mut self, start: usize, count: usize) {
        let end = start.saturating_add(count).min(self.frames);
        for f in start..end {
            if !self.get(f) {
                self.set(f, true);
                self.free -= 1;
            }
        }
    }

    /// Allocate one frame.
    pub fn alloc(&mut self) -> Option<usize> {
        if self.free == 0 {
            return None;
        }
        let n = self.bits.len();
        for i in 0..n {
            let w = (self.hint + i) % n;
            let word = self.bits[w];
            if word != u64::MAX {
                let f = w * 64 + (!word).trailing_zeros() as usize;
                if f < self.frames {
                    self.set(f, true);
                    self.free -= 1;
                    self.hint = w;
                    return Some(f);
                }
            }
        }
        None
    }

    /// Allocate the lowest free frame at or above `start` (used to reach memory above 4 GiB).
    pub fn alloc_from(&mut self, start: usize) -> Option<usize> {
        let f = (start..self.frames).find(|&f| !self.get(f))?;
        self.set(f, true);
        self.free -= 1;
        Some(f)
    }

    /// Allocate `count` physically contiguous frames whose first frame is a multiple of `align` (power of two).
    pub fn alloc_contiguous(&mut self, count: usize, align: usize) -> Option<usize> {
        self.alloc_contiguous_below(count, align, self.frames)
    }

    /// Like `alloc_contiguous`, but the run must end at or before frame `limit` (exclusive), e.g.
    /// `1 << 20` for memory below 4 GiB.
    pub fn alloc_contiguous_below(&mut self, count: usize, align: usize, limit: usize) -> Option<usize> {
        assert!(align.is_power_of_two());
        if count == 0 || count > self.free {
            return None;
        }
        let limit = limit.min(self.frames);
        let mut start = 0usize;
        while start + count <= limit {
            // Find the first used frame in the candidate window, if any.
            match (start..start + count).rev().find(|&f| self.get(f)) {
                None => {
                    self.mark_used(start, count);
                    return Some(start);
                }
                Some(used) => start = (used + 1).next_multiple_of(align),
            }
        }
        None
    }

    pub fn free(&mut self, f: usize) -> Result<(), FreeError> {
        if f >= self.frames {
            return Err(FreeError::OutOfRange);
        }
        if !self.get(f) {
            return Err(FreeError::DoubleFree);
        }
        self.set(f, false);
        self.free += 1;
        self.hint = self.hint.min(f / 64);
        Ok(())
    }

    pub fn free_contiguous(&mut self, start: usize, count: usize) -> Result<(), FreeError> {
        if start.checked_add(count).is_none_or(|e| e > self.frames) {
            return Err(FreeError::OutOfRange);
        }
        if (start..start + count).any(|f| !self.get(f)) {
            return Err(FreeError::DoubleFree);
        }
        for f in start..start + count {
            self.free(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    fn make(frames: usize) -> (std::vec::Vec<u64>, usize) {
        (vec![0; FrameBitmap::words_needed(frames)], frames)
    }

    #[test]
    fn starts_all_used() {
        let (mut s, n) = make(100);
        let mut b = FrameBitmap::new(&mut s, n);
        assert_eq!(b.free_frames(), 0);
        assert_eq!(b.alloc(), None);
    }

    #[test]
    fn mark_free_and_alloc_all() {
        let (mut s, n) = make(130);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(10, 100);
        assert_eq!(b.free_frames(), 100);
        let mut got = std::collections::BTreeSet::new();
        while let Some(f) = b.alloc() {
            assert!((10..110).contains(&f));
            assert!(got.insert(f), "frame {f} handed out twice");
        }
        assert_eq!(got.len(), 100);
        assert_eq!(b.free_frames(), 0);
    }

    #[test]
    fn tail_bits_beyond_range_never_allocated() {
        let (mut s, n) = make(65);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(0, 1000); // clamped
        assert_eq!(b.free_frames(), 65);
        for _ in 0..65 {
            assert!(b.alloc().unwrap() < 65);
        }
        assert_eq!(b.alloc(), None);
    }

    #[test]
    fn mark_is_idempotent() {
        let (mut s, n) = make(64);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(0, 32);
        b.mark_free(16, 32);
        assert_eq!(b.free_frames(), 48);
        b.mark_used(0, 8);
        b.mark_used(4, 8);
        assert_eq!(b.free_frames(), 36);
    }

    #[test]
    fn free_errors() {
        let (mut s, n) = make(64);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(0, 64);
        let f = b.alloc().unwrap();
        assert_eq!(b.free(f), Ok(()));
        assert_eq!(b.free(f), Err(FreeError::DoubleFree));
        assert_eq!(b.free(64), Err(FreeError::OutOfRange));
    }

    #[test]
    fn freed_frame_is_reused() {
        let (mut s, n) = make(256);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(0, 256);
        let a: std::vec::Vec<_> = (0..200).map(|_| b.alloc().unwrap()).collect();
        b.free(a[3]).unwrap();
        // Drain; the freed frame must come back eventually.
        let rest: std::vec::Vec<_> = core::iter::from_fn(|| b.alloc()).collect();
        assert!(rest.contains(&a[3]));
        assert_eq!(rest.len(), 56 + 1);
    }

    #[test]
    fn contiguous_respects_alignment_and_holes() {
        let (mut s, n) = make(128);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(1, 127);
        b.mark_used(20, 1); // hole
        let r = b.alloc_contiguous(16, 16).unwrap();
        assert_eq!(r % 16, 0);
        assert!(r >= 32 || r + 16 <= 20);
        for f in r..r + 16 {
            assert!(b.is_used(f));
        }
        assert_eq!(b.free_frames(), 127 - 1 - 16);
        b.free_contiguous(r, 16).unwrap();
        assert_eq!(b.free_frames(), 127 - 1);
        assert_eq!(b.free_contiguous(r, 16), Err(FreeError::DoubleFree));
    }

    #[test]
    fn alloc_from_skips_low_frames() {
        let mut storage = [0u64; 4];
        let mut bm = FrameBitmap::new(&mut storage, 256);
        bm.mark_free(0, 256);
        assert_eq!(bm.alloc_from(200), Some(200));
        assert_eq!(bm.alloc_from(200), Some(201));
        bm.mark_used(202, 54);
        assert_eq!(bm.alloc_from(200), None);
        assert_eq!(bm.free_frames(), 200);
    }

    #[test]
    fn contiguous_below_a_limit() {
        let mut storage = [0u64; 4];
        let mut bm = FrameBitmap::new(&mut storage, 256);
        bm.mark_free(0, 256);
        bm.mark_used(0, 100);
        assert_eq!(bm.alloc_contiguous_below(10, 1, 128), Some(100));
        assert_eq!(bm.alloc_contiguous_below(30, 1, 128), None, "only 18 frames left below the limit");
        assert_eq!(bm.alloc_contiguous(30, 1), Some(110), "without the limit the run may cross it");
    }

    #[test]
    fn contiguous_fails_when_fragmented() {
        let (mut s, n) = make(64);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(0, 64);
        for f in (0..64).step_by(4) {
            b.mark_used(f, 1);
        }
        assert_eq!(b.alloc_contiguous(4, 1), None);
        assert!(b.alloc_contiguous(3, 1).is_some());
    }

    #[test]
    fn contiguous_across_word_boundary() {
        let (mut s, n) = make(192);
        let mut b = FrameBitmap::new(&mut s, n);
        b.mark_free(60, 10);
        assert_eq!(b.alloc_contiguous(10, 1), Some(60));
    }
}
