//! DMA memory for device drivers: zeroed, physically contiguous, page-aligned frames from the PMM,
//! accessed through the HHDM. x86 DMA is cache coherent, so no explicit cache maintenance.
//! (No IOMMU is programmed: if firmware left DMA remapping enabled for a device, DMA to these
//! addresses would be blocked; see docs/HARDWARE.md.)

use crate::mem::phys_to_virt;

pub struct DmaBuf {
    phys: u64,
    pages: usize,
}

impl DmaBuf {
    pub fn new(pages: usize) -> Option<DmaBuf> {
        let phys = crate::pmm::alloc_contiguous_dma(pages, 1)?;
        // SAFETY: freshly allocated frames, exclusively ours, mapped in the HHDM.
        unsafe { core::ptr::write_bytes(phys_to_virt(phys) as *mut u8, 0, pages * 4096) };
        Some(DmaBuf { phys, pages })
    }

    pub fn phys(&self) -> u64 {
        self.phys
    }

    pub fn virt(&self) -> u64 {
        phys_to_virt(self.phys)
    }

    pub fn len(&self) -> usize {
        self.pages * 4096
    }

    pub fn read<T: Copy>(&self, offset: usize) -> T {
        assert!(offset + core::mem::size_of::<T>() <= self.len());
        // SAFETY: in bounds; the device may write concurrently, hence volatile (T is plain data).
        unsafe { ((self.virt() + offset as u64) as *const T).read_volatile() }
    }

    pub fn write<T: Copy>(&self, offset: usize, v: T) {
        assert!(offset + core::mem::size_of::<T>() <= self.len());
        // SAFETY: in bounds and exclusively ours.
        unsafe { ((self.virt() + offset as u64) as *mut T).write_volatile(v) }
    }

    pub fn bytes(&self, offset: usize, len: usize) -> alloc::vec::Vec<u8> {
        assert!(offset + len <= self.len());
        let mut v = alloc::vec![0u8; len];
        // SAFETY: in bounds.
        unsafe { core::ptr::copy_nonoverlapping((self.virt() + offset as u64) as *const u8, v.as_mut_ptr(), len) };
        v
    }

    /// Copy `out.len()` bytes starting at `offset` into `out` (no allocation).
    pub fn read_into(&self, offset: usize, out: &mut [u8]) {
        assert!(offset + out.len() <= self.len());
        // SAFETY: in bounds; `out` is a distinct buffer.
        unsafe { core::ptr::copy_nonoverlapping((self.virt() + offset as u64) as *const u8, out.as_mut_ptr(), out.len()) };
    }

    pub fn write_bytes(&self, offset: usize, data: &[u8]) {
        assert!(offset + data.len() <= self.len());
        // SAFETY: in bounds and exclusively ours.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (self.virt() + offset as u64) as *mut u8, data.len()) };
    }

    pub fn zero(&self) {
        // SAFETY: the whole buffer is ours.
        unsafe { core::ptr::write_bytes(self.virt() as *mut u8, 0, self.len()) };
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        for i in 0..self.pages {
            crate::pmm::free_frame(self.phys + i as u64 * 4096);
        }
    }
}
