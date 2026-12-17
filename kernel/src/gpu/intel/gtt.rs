//! The two address translations the GPU uses: the global GTT (in BAR0; the display engine and
//! the engine's own ring and context are addressed through it) and one per-process GTT in
//! ordinary memory, where surfaces are mapped with their cache behaviour.

use super::regs::{GGTT_OFFSET, Regs};
use crate::dma::DmaBuf;
use crate::mem::phys_to_virt;
use alloc::vec::Vec;
use igpu::Cache;

/// Where in the global GTT this driver puts its objects: below the top of the address space,
/// far from what the firmware uses (at the bottom).
const GLOBAL_FROM_TOP: u64 = 128 * 1024 * 1024;
/// Unused entries after each object point at a harmless page: the engines read a little ahead.
const GUARD_PAGES: u64 = 64;
/// Tells the hardware that global GTT entries changed.
const GFX_FLSH_CNTL: u32 = 0x10_1008;

pub struct GlobalGtt {
    regs: Regs,
    table: u64,
    next: u64,
    end: u64,
    guard: DmaBuf,
}

impl GlobalGtt {
    pub fn new(regs: Regs, bar0: u64, table_bytes: u64) -> Option<GlobalGtt> {
        let space = table_bytes / 8 * 4096;
        if space < 2 * GLOBAL_FROM_TOP {
            return None;
        }
        // The table is 8 MiB at most, mapped uncached.
        crate::vmm::ensure_mapped(bar0 + GGTT_OFFSET, table_bytes, crate::vmm::MMIO);
        let top = space.min(1 << 32);
        Some(GlobalGtt {
            regs,
            table: phys_to_virt(bar0 + GGTT_OFFSET),
            next: top - GLOBAL_FROM_TOP,
            end: top - GLOBAL_FROM_TOP / 2,
            guard: DmaBuf::new(1)?,
        })
    }

    fn set(&self, address: u64, phys: u64) {
        // SAFETY: `address` is below `end`, inside the table (checked in `map`).
        unsafe { ((self.table + address / 4096 * 8) as *mut u64).write_volatile(igpu::ggtt_entry(phys)) };
    }

    /// Map `frames` at consecutive global addresses aligned to `align`; the first address.
    pub fn map(&mut self, frames: &[u64], align: u64) -> Option<u32> {
        let start = self.next.next_multiple_of(align);
        let end = start + (frames.len() as u64 + GUARD_PAGES) * 4096;
        if end > self.end {
            return None;
        }
        for (i, &f) in frames.iter().enumerate() {
            self.set(start + i as u64 * 4096, f);
        }
        for i in 0..GUARD_PAGES {
            self.set(start + (frames.len() as u64 + i) * 4096, self.guard.phys());
        }
        self.regs.write(GFX_FLSH_CNTL, 1);
        self.regs.read(GFX_FLSH_CNTL);
        self.next = end;
        Some(start as u32)
    }

    /// Map a contiguous buffer.
    pub fn map_buf(&mut self, buf: &DmaBuf) -> Option<u32> {
        let frames: Vec<u64> = (0..buf.len() / 4096).map(|i| buf.phys() + i as u64 * 4096).collect();
        self.map(&frames, 4096)
    }
}

/// Pages one page table covers.
const TABLE_PAGES: u64 = 512;
/// The address space: one page directory, 1 GiB.
const SPACE_PAGES: u64 = 512 * TABLE_PAGES;

/// A 32-bit per-process GTT of which only the first gigabyte is used.
pub struct Ppgtt {
    directory: DmaBuf,
    empty_directory: DmaBuf,
    /// Where entries without a mapping point: the engines read ahead past the end of a surface.
    scratch: DmaBuf,
    tables: Vec<Option<DmaBuf>>,
    /// Free ranges as (first page, pages), in order.
    free: Vec<(u64, u64)>,
}

impl Ppgtt {
    pub fn new() -> Option<Ppgtt> {
        let mut tables = Vec::new();
        tables.resize_with(512, || None);
        Some(Ppgtt {
            directory: DmaBuf::new(1)?,
            empty_directory: DmaBuf::new(1)?,
            scratch: DmaBuf::new(1)?,
            tables,
            // Page 0 stays unmapped.
            free: alloc::vec![(1, SPACE_PAGES - 1)],
        })
    }

    /// The four page-directory pointers for the context.
    pub fn directories(&self) -> [u64; 4] {
        let empty = self.empty_directory.phys();
        [self.directory.phys(), empty, empty, empty]
    }

    fn entry(&mut self, page: u64, value: u64) -> bool {
        let dir = (page / TABLE_PAGES) as usize;
        if self.tables[dir].is_none() {
            let Some(table) = DmaBuf::new(1) else { return false };
            let scratch = self.scratch_entry();
            (0..TABLE_PAGES as usize).for_each(|i| table.write(i * 8, scratch));
            self.directory.write(dir * 8, igpu::page_directory_entry(table.phys()));
            self.tables[dir] = Some(table);
        }
        let table = self.tables[dir].as_ref().expect("just made");
        table.write((page % TABLE_PAGES) as usize * 8, value);
        true
    }

    fn scratch_entry(&self) -> u64 {
        igpu::ppgtt_entry(self.scratch.phys(), Cache::Coherent)
    }

    /// Map `frames`; the address they are at.
    pub fn map(&mut self, frames: &[u64], cache: Cache) -> Option<u64> {
        let n = frames.len() as u64;
        let at = self.free.iter().position(|&(_, len)| len >= n)?;
        let (first, len) = self.free[at];
        for (i, &f) in frames.iter().enumerate() {
            if !self.entry(first + i as u64, igpu::ppgtt_entry(f, cache)) {
                self.unmap_pages(first, i as u64);
                return None;
            }
        }
        if len == n {
            self.free.remove(at);
        } else {
            self.free[at] = (first + n, len - n);
        }
        Some(first * 4096)
    }

    fn unmap_pages(&mut self, first: u64, n: u64) {
        let scratch = self.scratch_entry();
        for page in first..first + n {
            self.entry(page, scratch);
        }
    }

    /// Undo a `map` of `n` pages at `address`. The engine must be idle.
    pub fn unmap(&mut self, address: u64, n: u64) {
        let first = address / 4096;
        self.unmap_pages(first, n);
        let at = self.free.partition_point(|&(s, _)| s < first);
        self.free.insert(at, (first, n));
        // Join neighbours.
        if at + 1 < self.free.len() && first + n == self.free[at + 1].0 {
            self.free[at].1 += self.free.remove(at + 1).1;
        }
        if at > 0 && self.free[at - 1].0 + self.free[at - 1].1 == first {
            self.free[at - 1].1 += self.free.remove(at).1;
        }
    }
}
