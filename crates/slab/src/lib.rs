//! Slab allocator for small objects. Memory comes from a `PageSource` in 4 KiB pages; each page
//! holds objects of one size class and starts with a header, so `dealloc` finds the owning slab
//! by masking the pointer. A class keeps a list of slabs that still have free objects; a slab
//! that becomes completely free is handed back to the page source (one empty slab per class is
//! kept to avoid thrashing at a boundary).
//!
//! Objects are aligned to their class size (16 ... 1024). Bigger or more strictly aligned
//! requests are not served here (`alloc` returns null; the caller uses its general allocator).
#![no_std]

use core::ptr::null_mut;

pub const PAGE: usize = 4096;
pub const CLASSES: [usize; 7] = [16, 32, 64, 128, 256, 512, 1024];
/// Largest request a slab serves.
pub const MAX_SIZE: usize = 1024;

/// Provider of 4096-byte, 4096-aligned pages.
///
/// # Safety
/// `alloc_page` must return a unique, writable, page-aligned block (or null); `free_page` is only
/// given pages from `alloc_page`.
pub unsafe trait PageSource {
    fn alloc_page(&mut self) -> *mut u8;
    fn free_page(&mut self, page: *mut u8);
}

#[repr(C)]
struct Header {
    next: *mut Header,
    prev: *mut Header,
    free: *mut u8,
    used: u32,
    class: u32,
}

#[derive(Clone, Copy)]
struct Class {
    size: usize,
    /// Slabs with at least one free object.
    partial: *mut Header,
    /// Completely free slabs currently kept in `partial`.
    empty: usize,
}

pub struct Slab<S: PageSource> {
    classes: [Class; CLASSES.len()],
    src: S,
    pages: usize,
    /// Bytes handed out (rounded up to class sizes).
    allocated: usize,
}

// SAFETY: the raw pointers refer to memory owned by the allocator itself.
unsafe impl<S: PageSource + Send> Send for Slab<S> {}

/// Offset of the first object: the header, rounded up so objects stay aligned to their size.
const fn first_object(size: usize) -> usize {
    if size > 64 { size } else { 64 }
}

fn class_index(size: usize, align: usize) -> Option<usize> {
    let need = size.max(align).max(1);
    if need > MAX_SIZE {
        return None;
    }
    CLASSES.iter().position(|&c| c >= need)
}

impl<S: PageSource> Slab<S> {
    pub const fn new(src: S) -> Self {
        let mut classes = [Class { size: 0, partial: null_mut(), empty: 0 }; CLASSES.len()];
        let mut i = 0;
        while i < CLASSES.len() {
            classes[i].size = CLASSES[i];
            i += 1;
        }
        Slab { classes, src, pages: 0, allocated: 0 }
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    /// Pages currently held from the page source.
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// Bytes currently allocated (rounded up to the class size).
    pub fn allocated(&self) -> usize {
        self.allocated
    }

    /// Can this request be served by a slab?
    pub fn handles(size: usize, align: usize) -> bool {
        class_index(size, align).is_some()
    }

    /// # Safety
    /// Standard allocator contract; the returned memory is uninitialised.
    pub unsafe fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        let Some(ci) = class_index(size, align) else { return null_mut() };
        // SAFETY: all headers/objects below live in pages we own.
        unsafe {
            if self.classes[ci].partial.is_null() && !self.grow(ci) {
                return null_mut();
            }
            let h = self.classes[ci].partial;
            if (*h).used == 0 {
                self.classes[ci].empty -= 1;
            }
            let obj = (*h).free;
            (*h).free = *(obj as *mut *mut u8);
            (*h).used += 1;
            self.allocated += self.classes[ci].size;
            if (*h).free.is_null() {
                self.unlink(ci, h); // full
            }
            obj
        }
    }

    /// # Safety
    /// `ptr` must come from `alloc` with the same `size`/`align`.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, size: usize, align: usize) {
        let ci = class_index(size, align).expect("slab dealloc of a size it does not serve");
        // SAFETY: `ptr` lies in a slab page whose header we wrote.
        unsafe {
            let h = ((ptr as usize) & !(PAGE - 1)) as *mut Header;
            debug_assert_eq!((*h).class as usize, ci);
            let was_full = (*h).free.is_null();
            *(ptr as *mut *mut u8) = (*h).free;
            (*h).free = ptr;
            (*h).used -= 1;
            self.allocated -= self.classes[ci].size;
            if was_full {
                self.push_front(ci, h);
            }
            if (*h).used == 0 {
                if self.classes[ci].empty >= 1 {
                    self.unlink(ci, h);
                    self.src.free_page(h as *mut u8);
                    self.pages -= 1;
                } else {
                    self.classes[ci].empty += 1;
                }
            }
        }
    }

    unsafe fn grow(&mut self, ci: usize) -> bool {
        let page = self.src.alloc_page();
        if page.is_null() {
            return false;
        }
        self.pages += 1;
        let size = self.classes[ci].size;
        let h = page as *mut Header;
        // SAFETY: a fresh page we exclusively own.
        unsafe {
            let first = first_object(size);
            let mut free: *mut u8 = null_mut();
            let mut off = (PAGE - first) / size * size + first;
            while off > first {
                off -= size;
                let obj = page.add(off);
                *(obj as *mut *mut u8) = free;
                free = obj;
            }
            h.write(Header { next: null_mut(), prev: null_mut(), free, used: 0, class: ci as u32 });
            self.push_front(ci, h);
        }
        self.classes[ci].empty += 1;
        true
    }

    unsafe fn push_front(&mut self, ci: usize, h: *mut Header) {
        // SAFETY: `h` is a valid header not currently in a list.
        unsafe {
            let old = self.classes[ci].partial;
            (*h).prev = null_mut();
            (*h).next = old;
            if !old.is_null() {
                (*old).prev = h;
            }
            self.classes[ci].partial = h;
        }
    }

    unsafe fn unlink(&mut self, ci: usize, h: *mut Header) {
        // SAFETY: `h` is in class `ci`'s list.
        unsafe {
            let (p, n) = ((*h).prev, (*h).next);
            if p.is_null() {
                self.classes[ci].partial = n;
            } else {
                (*p).next = n;
            }
            if !n.is_null() {
                (*n).prev = p;
            }
            (*h).next = null_mut();
            (*h).prev = null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::alloc::{Layout, alloc, dealloc};
    use std::collections::BTreeSet;
    use std::vec::Vec;

    #[derive(Default)]
    struct Host {
        live: BTreeSet<usize>,
        limit: usize,
    }
    // SAFETY: pages come from the host allocator with the right layout.
    unsafe impl PageSource for Host {
        fn alloc_page(&mut self) -> *mut u8 {
            if self.limit != 0 && self.live.len() >= self.limit {
                return null_mut();
            }
            // SAFETY: valid layout.
            let p = unsafe { alloc(Layout::from_size_align(PAGE, PAGE).unwrap()) };
            self.live.insert(p as usize);
            p
        }
        fn free_page(&mut self, page: *mut u8) {
            assert!(self.live.remove(&(page as usize)), "freeing a page that is not live");
            // SAFETY: allocated above with this layout.
            unsafe { dealloc(page, Layout::from_size_align(PAGE, PAGE).unwrap()) };
        }
    }

    #[test]
    fn objects_are_aligned_distinct_and_writable() {
        let mut s = Slab::new(Host::default());
        let mut v: Vec<(*mut u8, usize)> = Vec::new();
        for i in 0..5000usize {
            let size = [1, 8, 16, 24, 48, 100, 200, 500, 1000, 1024][i % 10];
            // SAFETY: standard contract.
            let p = unsafe { s.alloc(size, 1) };
            assert!(!p.is_null());
            let class = CLASSES.iter().copied().find(|&c| c >= size).unwrap();
            assert_eq!(p as usize % class, 0, "object of class {class} misaligned");
            // SAFETY: the object is at least `size` bytes.
            unsafe { core::ptr::write_bytes(p, i as u8, size) };
            v.push((p, size));
        }
        let set: BTreeSet<_> = v.iter().map(|x| x.0 as usize).collect();
        assert_eq!(set.len(), v.len());
        for (i, &(p, size)) in v.iter().enumerate() {
            // SAFETY: still allocated.
            let s = unsafe { core::slice::from_raw_parts(p, size) };
            assert!(s.iter().all(|&b| b == i as u8), "object {i} was overwritten");
        }
        for (p, size) in v {
            // SAFETY: allocated above.
            unsafe { s.dealloc(p, size, 1) };
        }
        // Everything is back except at most one cached empty slab per class.
        assert_eq!(s.allocated(), 0);
        assert!(s.pages() <= CLASSES.len(), "{} pages still held", s.pages());
        assert_eq!(s.source().live.len(), s.pages());
    }

    #[test]
    fn alignment_picks_a_bigger_class_and_big_requests_are_refused() {
        let mut s = Slab::new(Host::default());
        // SAFETY: standard contract.
        unsafe {
            let p = s.alloc(8, 64);
            assert_eq!(p as usize % 64, 0);
            s.dealloc(p, 8, 64);
            assert!(s.alloc(2000, 1).is_null());
            assert!(s.alloc(16, 4096).is_null());
        }
        assert!(Slab::<Host>::handles(1024, 1024) && !Slab::<Host>::handles(1025, 1));
    }

    #[test]
    fn out_of_pages_returns_null_and_recovers() {
        let mut s = Slab::new(Host { limit: 2, ..Default::default() });
        let mut v = Vec::new();
        loop {
            // SAFETY: standard contract.
            let p = unsafe { s.alloc(1024, 1) };
            if p.is_null() {
                break;
            }
            v.push(p);
        }
        assert_eq!(v.len(), 6, "3 objects per 1 KiB slab, 2 slabs");
        // SAFETY: allocated above.
        unsafe { s.dealloc(v.pop().unwrap(), 1024, 1) };
        let p = unsafe { s.alloc(1024, 1) };
        assert!(!p.is_null());
    }

    #[test]
    fn random_churn_returns_pages() {
        let mut s = Slab::new(Host::default());
        let mut rng = 0x2545F4914F6CDD1Du64;
        let mut live: Vec<(*mut u8, usize, u8)> = Vec::new();
        for _ in 0..200_000 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            if live.len() < 3000 && rng % 5 < 3 {
                let size = 1 + (rng >> 8) as usize % 1024;
                // SAFETY: standard contract.
                let p = unsafe { s.alloc(size, 1) };
                let tag = (rng >> 20) as u8;
                // SAFETY: at least `size` bytes.
                unsafe { core::ptr::write_bytes(p, tag, size) };
                live.push((p, size, tag));
            } else if !live.is_empty() {
                let k = (rng >> 12) as usize % live.len();
                let (p, size, tag) = live.swap_remove(k);
                // SAFETY: still allocated.
                unsafe {
                    assert!(core::slice::from_raw_parts(p, size).iter().all(|&b| b == tag));
                    s.dealloc(p, size, 1);
                }
            }
        }
        for (p, size, _) in live {
            // SAFETY: allocated above.
            unsafe { s.dealloc(p, size, 1) };
        }
        assert!(s.pages() <= CLASSES.len());
    }
}
