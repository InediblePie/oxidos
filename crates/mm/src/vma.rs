//! Per-process virtual memory areas: an ordered map of non-overlapping, page-aligned
//! `[start, end)` ranges, each with a protection. Pure logic (no page tables), so the
//! kernel's `map`/`unmap`/`protect` syscalls can reuse address space and be host-tested.

extern crate alloc;
use alloc::{collections::BTreeMap, vec::Vec};

use crate::PAGE_SIZE;

/// What backs an area besides its protection (anonymous memory, a file range, ...).
pub trait Backing: Clone {
    /// The backing of the part of this area that starts `off` bytes in (after a split).
    fn split(&self, off: u64) -> Self;
    /// May this area (`len` bytes long) and the `next` one, directly after it, become one?
    fn can_merge(&self, len: u64, next: &Self) -> bool;
}

impl Backing for () {
    fn split(&self, _off: u64) -> Self {}
    fn can_merge(&self, _len: u64, _next: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vma<T = ()> {
    pub start: u64,
    pub end: u64,
    pub prot: u32,
    pub backing: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmaError {
    /// Misaligned, empty or wrapping range.
    BadRange,
    /// The range overlaps an existing area.
    Overlap,
    /// `protect` over a range that is not entirely mapped.
    NotMapped,
}

pub struct VmaMap<T: Backing = ()> {
    /// start -> (end, prot, backing)
    areas: BTreeMap<u64, (u64, u32, T)>,
}

impl<T: Backing> Default for VmaMap<T> {
    fn default() -> Self {
        Self::new()
    }
}

fn check(start: u64, len: u64) -> Result<u64, VmaError> {
    if len == 0 || start % PAGE_SIZE != 0 || len % PAGE_SIZE != 0 {
        return Err(VmaError::BadRange);
    }
    start.checked_add(len).ok_or(VmaError::BadRange)
}

impl<T: Backing> VmaMap<T> {
    pub const fn new() -> Self {
        Self { areas: BTreeMap::new() }
    }

    pub fn iter(&self) -> impl Iterator<Item = Vma<T>> + '_ {
        self.areas.iter().map(|(&start, (end, prot, b))| Vma { start, end: *end, prot: *prot, backing: b.clone() })
    }

    /// Total mapped bytes.
    pub fn bytes(&self) -> u64 {
        self.areas.iter().map(|(&s, (e, _, _))| *e - s).sum()
    }

    /// Is `[start, start+len)` free of any area?
    pub fn is_free(&self, start: u64, len: u64) -> bool {
        let Ok(end) = check(start, len) else { return false };
        if let Some((_, (e, _, _))) = self.areas.range(..end).next_back() {
            // The last area starting before `end` is the only one that can reach into the range.
            if *e > start {
                return false;
            }
        }
        true
    }

    /// Lowest address in `[lo, hi)` with `len` free bytes (first fit).
    pub fn find_free(&self, len: u64, lo: u64, hi: u64) -> Option<u64> {
        check(lo, len).ok()?;
        let mut cand = lo;
        // An area starting below `lo` may still cover it.
        if let Some((_, (e, _, _))) = self.areas.range(..lo).next_back() {
            cand = cand.max(*e);
        }
        for (&s, (e, _, _)) in self.areas.range(lo..) {
            if s.checked_sub(cand).is_some_and(|gap| gap >= len) {
                break;
            }
            cand = cand.max(*e);
        }
        (cand.checked_add(len)? <= hi).then_some(cand)
    }

    pub fn insert(&mut self, start: u64, len: u64, prot: u32, backing: T) -> Result<(), VmaError> {
        let end = check(start, len)?;
        if !self.is_free(start, len) {
            return Err(VmaError::Overlap);
        }
        self.areas.insert(start, (end, prot, backing));
        self.coalesce(start, end);
        Ok(())
    }

    /// Remove everything inside `[start, start+len)`, splitting areas that straddle the edges.
    /// Returns the sub-ranges that were actually mapped (the pages to free), with their backing.
    pub fn remove(&mut self, start: u64, len: u64) -> Result<Vec<Vma<T>>, VmaError> {
        let end = check(start, len)?;
        let mut removed = Vec::new();
        for (s, e, prot, b) in self.take_overlapping(start, end) {
            let (cs, ce) = (s.max(start), e.min(end));
            if s < start {
                self.areas.insert(s, (start, prot, b.clone()));
            }
            if e > end {
                self.areas.insert(end, (e, prot, b.split(end - s)));
            }
            removed.push(Vma { start: cs, end: ce, prot, backing: b.split(cs - s) });
        }
        Ok(removed)
    }

    /// Change the protection of `[start, start+len)`, which must be entirely mapped.
    pub fn protect(&mut self, start: u64, len: u64, prot: u32) -> Result<(), VmaError> {
        let end = check(start, len)?;
        let mut at = start;
        for v in self.overlapping(start, end) {
            if v.start > at {
                return Err(VmaError::NotMapped);
            }
            at = v.end;
        }
        if at < end {
            return Err(VmaError::NotMapped);
        }
        for (s, e, old, b) in self.take_overlapping(start, end) {
            let (cs, ce) = (s.max(start), e.min(end));
            if s < start {
                self.areas.insert(s, (start, old, b.clone()));
            }
            if e > end {
                self.areas.insert(end, (e, old, b.split(end - s)));
            }
            self.areas.insert(cs, (ce, prot, b.split(cs - s)));
        }
        self.coalesce(start, end);
        Ok(())
    }

    /// The area covering `addr`, if any.
    pub fn find(&self, addr: u64) -> Option<Vma<T>> {
        let (&start, (end, prot, b)) = self.areas.range(..=addr).next_back()?;
        (addr < *end).then(|| Vma { start, end: *end, prot: *prot, backing: b.clone() })
    }

    /// Merge neighbours that touch and agree on protection and backing, around `[start, end)`.
    fn coalesce(&mut self, start: u64, end: u64) {
        let from = self.areas.range(..start).next_back().map_or(start, |(&s, _)| s);
        let keys: Vec<u64> = self.areas.range(from..).take_while(|&(&s, _)| s <= end).map(|(&s, _)| s).collect();
        let mut cur: Option<u64> = None;
        for k in keys {
            let Some(c) = cur else {
                cur = Some(k);
                continue;
            };
            let (ce, cp, cb) = &self.areas[&c];
            let (_, p, b) = &self.areas[&k];
            if *ce == k && cp == p && cb.can_merge(k - c, b) {
                let (e, _, _) = self.areas.remove(&k).unwrap();
                self.areas.get_mut(&c).unwrap().0 = e;
            } else {
                cur = Some(k);
            }
        }
    }

    fn overlapping(&self, start: u64, end: u64) -> Vec<Vma<T>> {
        let from = self.areas.range(..start).next_back().map_or(start, |(&s, _)| s);
        self.areas
            .range(from..end)
            .filter(|&(_, (e, _, _))| *e > start)
            .map(|(&s, (e, p, b))| Vma { start: s, end: *e, prot: *p, backing: b.clone() })
            .collect()
    }

    /// Remove and return every area touching `[start, end)` as `(start, end, prot, backing)`.
    fn take_overlapping(&mut self, start: u64, end: u64) -> Vec<(u64, u64, u32, T)> {
        let hits = self.overlapping(start, end);
        hits.into_iter()
            .map(|v| {
                self.areas.remove(&v.start);
                (v.start, v.end, v.prot, v.backing)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: u64 = PAGE_SIZE;

    #[test]
    fn first_fit_and_reuse() {
        let mut m = VmaMap::<()>::new();
        let lo = 0x10_0000;
        let a = m.find_free(4 * P, lo, u64::MAX).unwrap();
        assert_eq!(a, lo);
        m.insert(a, 4 * P, 3, ()).unwrap();
        let b = m.find_free(2 * P, lo, u64::MAX).unwrap();
        assert_eq!(b, lo + 4 * P);
        m.insert(b, 2 * P, 3, ()).unwrap();
        // Free the first; a smaller request lands in the hole, a larger one goes after.
        assert_eq!(m.remove(a, 4 * P).unwrap().iter().map(|v| (v.start, v.end)).collect::<Vec<_>>(), [(a, a + 4 * P)]);
        assert_eq!(m.find_free(3 * P, lo, u64::MAX), Some(a));
        assert_eq!(m.find_free(5 * P, lo, u64::MAX), Some(b + 2 * P));
    }

    #[test]
    fn remove_splits() {
        let mut m = VmaMap::<()>::new();
        m.insert(0x10000, 8 * P, 1, ()).unwrap();
        let r = m.remove(0x10000 + 2 * P, 2 * P).unwrap();
        assert_eq!(r.iter().map(|v| (v.start, v.end)).collect::<Vec<_>>(), [(0x10000 + 2 * P, 0x10000 + 4 * P)]);
        let v: Vec<_> = m.iter().collect();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].end, 0x10000 + 2 * P);
        assert_eq!(v[1].start, 0x10000 + 4 * P);
        assert_eq!(m.bytes(), 6 * P);
        // Removing unmapped space reports nothing.
        assert!(m.remove(0x10000 + 2 * P, 2 * P).unwrap().is_empty());
        // A range spanning a hole and both neighbours.
        let r = m.remove(0x10000 + P, 6 * P).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(m.bytes(), 2 * P);
    }

    #[test]
    fn overlap_and_range_checks() {
        let mut m = VmaMap::<()>::new();
        m.insert(0x10000, 4 * P, 1, ()).unwrap();
        assert_eq!(m.insert(0x10000 + P, P, 1, ()), Err(VmaError::Overlap));
        assert_eq!(m.insert(0x10000 - P, 2 * P, 1, ()), Err(VmaError::Overlap));
        assert!(m.insert(0x10000 + 4 * P, P, 1, ()).is_ok());
        assert_eq!(m.insert(0x10001, P, 1, ()), Err(VmaError::BadRange));
        assert_eq!(m.insert(0x20000, 0, 1, ()), Err(VmaError::BadRange));
        assert_eq!(m.insert(u64::MAX - P + 1, 2 * P, 1, ()), Err(VmaError::BadRange));
    }

    #[test]
    fn protect_splits_and_requires_coverage() {
        let mut m = VmaMap::<()>::new();
        m.insert(0x10000, 4 * P, 3, ()).unwrap();
        m.insert(0x10000 + 4 * P, 2 * P, 1, ()).unwrap();
        m.protect(0x10000 + 3 * P, 2 * P, 5).unwrap();
        let v: Vec<_> = m.iter().map(|a| (a.start - 0x10000, a.end - 0x10000, a.prot)).collect();
        assert_eq!(v, [(0, 3 * P, 3), (3 * P, 5 * P, 5), (5 * P, 6 * P, 1)]);
        assert_eq!(m.protect(0x10000, 7 * P, 1), Err(VmaError::NotMapped));
        m.remove(0x10000 + 2 * P, P).unwrap();
        assert_eq!(m.protect(0x10000, 4 * P, 1), Err(VmaError::NotMapped));
        // A failed protect changes nothing.
        assert_eq!(m.bytes(), 5 * P);
    }

    #[test]
    fn find_and_hi_limit() {
        let mut m = VmaMap::<()>::new();
        m.insert(0x10000, 2 * P, 1, ()).unwrap();
        assert_eq!(m.find(0x10000 + P).unwrap().start, 0x10000);
        assert!(m.find(0x10000 + 2 * P).is_none());
        assert!(m.find(0xFFFF).is_none());
        assert_eq!(m.find_free(P, 0x10000, 0x10000 + 2 * P), None);
        assert_eq!(m.find_free(P, 0x10000, 0x10000 + 3 * P), Some(0x10000 + 2 * P));
        // `lo` inside an existing area starts after it.
        assert_eq!(m.find_free(P, 0x10000 + P, u64::MAX), Some(0x10000 + 2 * P));
    }

    /// A file-like backing: (file id, offset of this area's first byte).
    #[derive(Clone, Debug, PartialEq)]
    struct F(u32, u64);
    impl Backing for F {
        fn split(&self, off: u64) -> Self {
            F(self.0, self.1 + off)
        }
        fn can_merge(&self, len: u64, next: &Self) -> bool {
            self.0 == next.0 && self.1 + len == next.1
        }
    }

    #[test]
    fn file_backing_offsets_follow_splits_and_merges() {
        let mut m = VmaMap::<F>::new();
        m.insert(0x10000, 4 * P, 1, F(7, 0)).unwrap();
        // Contiguous offsets merge, a different file does not.
        m.insert(0x10000 + 4 * P, 2 * P, 1, F(7, 4 * P)).unwrap();
        m.insert(0x10000 + 6 * P, 2 * P, 1, F(8, 0)).unwrap();
        assert_eq!(m.iter().count(), 2);
        // Punch a hole: the right part's offset moves forward.
        let r = m.remove(0x10000 + P, P).unwrap();
        assert_eq!(r[0].backing, F(7, P));
        assert_eq!(m.find(0x10000 + 2 * P).unwrap().backing, F(7, 2 * P));
        assert_eq!(m.find(0x10000 + 2 * P).unwrap().start, 0x10000 + 2 * P);
        // Protect a middle piece, then restore it: pieces merge back with right offsets.
        m.protect(0x10000 + 3 * P, P, 3).unwrap();
        assert_eq!(m.find(0x10000 + 3 * P).unwrap().backing, F(7, 3 * P));
        m.protect(0x10000 + 3 * P, P, 1).unwrap();
        assert_eq!(m.find(0x10000 + 2 * P).unwrap().end, 0x10000 + 6 * P);
    }
}
