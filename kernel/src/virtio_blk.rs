//! virtio-blk driver for the modern (virtio 1.0) PCI transport, one request in flight, polled.
//!
//! Completion is detected by polling the used ring and yielding the CPU in between; interrupt
//! driven completion is a possible later improvement (docs/BACKLOG.md). All queue memory and the
//! request buffers are one physically contiguous DMA region obtained from the PMM and accessed
//! through the HHDM.

use crate::mem::phys_to_virt;
use crate::pci;
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};
use core::sync::atomic::{Ordering, fence};

const VIRTIO_VENDOR: u16 = 0x1AF4;
const DEV_BLK_TRANSITIONAL: u16 = 0x1001;
const DEV_BLK_MODERN: u16 = 0x1042;

// PCI capability layout (virtio 1.0 section 4.1.4).
const CAP_VENDOR: u8 = 0x09;
const CFG_COMMON: u8 = 1;
const CFG_NOTIFY: u8 = 2;
const CFG_DEVICE: u8 = 4;

// Common configuration offsets.
const C_DEV_FEATURE_SEL: usize = 0;
const C_DEV_FEATURE: usize = 4;
const C_DRV_FEATURE_SEL: usize = 8;
const C_DRV_FEATURE: usize = 12;
const C_NUM_QUEUES: usize = 18;
const C_STATUS: usize = 20;
const C_QUEUE_SELECT: usize = 22;
const C_QUEUE_SIZE: usize = 24;
const C_QUEUE_ENABLE: usize = 28;
const C_QUEUE_NOTIFY_OFF: usize = 30;
const C_QUEUE_DESC: usize = 32;
const C_QUEUE_DRIVER: usize = 40;
const C_QUEUE_DEVICE: usize = 48;

const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_FAILED: u8 = 0x80;

const F_VERSION_1_HI: u32 = 1; // bit 32 = bit 0 of the high feature word
const F_BLK_RO: u32 = 1 << 5;
const F_BLK_FLUSH: u32 = 1 << 9;

const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2; // device writes into this buffer

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;

/// Queue size we use (must be a power of two <= what the device offers).
const QSIZE: u16 = 64;
const SECTORS_PER_BLOCK: u64 = (BLOCK_SIZE / 512) as u64;
const REQUEST_TIMEOUT_MS: u64 = 10_000;

// Layout inside the DMA region (3 pages): page 0 = virtqueue, page 1 = request header + status,
// page 2 = data buffer.
const DESC_OFF: usize = 0;
const AVAIL_OFF: usize = 16 * QSIZE as usize;
const USED_OFF: usize = 2048;
const HDR_OFF: usize = 4096;
const STATUS_OFF: usize = 4096 + 16;
const DATA_OFF: usize = 8192;

pub struct VirtioBlk {
    common: u64,
    notify: u64,
    dma_phys: u64,
    dma_virt: u64,
    avail_idx: u16,
    last_used: u16,
    blocks: u64,
    read_only: bool,
    can_flush: bool,
}

// SAFETY: the raw addresses refer to device MMIO and to DMA memory owned exclusively by this
// driver; the struct is only used behind a lock.
unsafe impl Send for VirtioBlk {}

fn rd<T: Copy>(addr: u64) -> T {
    // SAFETY: callers pass addresses inside the mapped MMIO window or the DMA region, aligned for T.
    unsafe { (addr as *const T).read_volatile() }
}

fn wr<T: Copy>(addr: u64, v: T) {
    // SAFETY: as for `rd`.
    unsafe { (addr as *mut T).write_volatile(v) }
}

/// Where a virtio vendor capability points: (bar address, length, capability offset).
fn find_cap(dev: &pci::Device, cfg_type: u8) -> Option<(u64, u32, u16)> {
    for (off, id) in dev.capabilities() {
        if id != CAP_VENDOR || dev.addr.read8(off + 3) != cfg_type {
            continue;
        }
        let bar = dev.addr.read8(off + 4);
        let offset = dev.addr.read32(off + 8) as u64;
        let len = dev.addr.read32(off + 12);
        let base = dev.bar_mem(bar)?;
        return Some((base + offset, len, off));
    }
    None
}

fn map_mmio(phys: u64, len: u32) -> u64 {
    crate::vmm::ensure_mapped(phys, len as u64, crate::vmm::MMIO);
    phys_to_virt(phys)
}

/// Find and initialise the first virtio-blk device.
pub fn probe(devs: &[pci::Device]) -> Option<VirtioBlk> {
    let dev = devs
        .iter()
        .find(|d| d.vendor == VIRTIO_VENDOR && (d.device == DEV_BLK_MODERN || d.device == DEV_BLK_TRANSITIONAL))?;
    match VirtioBlk::init(dev) {
        Ok(d) => Some(d),
        Err(why) => {
            warn!("virtio-blk: init failed: {why}");
            None
        }
    }
}

impl VirtioBlk {
    fn init(dev: &pci::Device) -> Result<VirtioBlk, &'static str> {
        let (common_phys, common_len, _) = find_cap(dev, CFG_COMMON).ok_or("no common config capability")?;
        let (notify_phys, notify_len, notify_cap) = find_cap(dev, CFG_NOTIFY).ok_or("no notify capability")?;
        let (devcfg_phys, devcfg_len, _) = find_cap(dev, CFG_DEVICE).ok_or("no device config capability")?;
        let notify_mult = dev.addr.read32(notify_cap + 16) as u64;
        dev.enable_mem_and_dma();
        let common = map_mmio(common_phys, common_len);
        let notify = map_mmio(notify_phys, notify_len);
        let devcfg = map_mmio(devcfg_phys, devcfg_len);

        // Reset, then walk the initialisation state machine.
        wr::<u8>(common + C_STATUS as u64, 0);
        while rd::<u8>(common + C_STATUS as u64) != 0 {}
        wr::<u8>(common + C_STATUS as u64, STATUS_ACK);
        wr::<u8>(common + C_STATUS as u64, STATUS_ACK | STATUS_DRIVER);

        wr::<u32>(common + C_DEV_FEATURE_SEL as u64, 0);
        let lo = rd::<u32>(common + C_DEV_FEATURE as u64);
        wr::<u32>(common + C_DEV_FEATURE_SEL as u64, 1);
        let hi = rd::<u32>(common + C_DEV_FEATURE as u64);
        if hi & F_VERSION_1_HI == 0 {
            return Err("device does not offer VIRTIO_F_VERSION_1");
        }
        let want_lo = lo & (F_BLK_FLUSH | F_BLK_RO);
        wr::<u32>(common + C_DRV_FEATURE_SEL as u64, 0);
        wr::<u32>(common + C_DRV_FEATURE as u64, want_lo);
        wr::<u32>(common + C_DRV_FEATURE_SEL as u64, 1);
        wr::<u32>(common + C_DRV_FEATURE as u64, F_VERSION_1_HI);
        wr::<u8>(common + C_STATUS as u64, STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK);
        if rd::<u8>(common + C_STATUS as u64) & STATUS_FEATURES_OK == 0 {
            wr::<u8>(common + C_STATUS as u64, STATUS_FAILED);
            return Err("device rejected our features");
        }

        // DMA region: virtqueue page, request page, data page.
        let dma_phys = crate::pmm::alloc_contiguous(3, 1).ok_or("out of memory for DMA buffers")?;
        let dma_virt = phys_to_virt(dma_phys);
        // SAFETY: the 3 frames were just allocated for us and are mapped in the HHDM.
        unsafe { core::ptr::write_bytes(dma_virt as *mut u8, 0, 3 * 4096) };

        if rd::<u16>(common + C_NUM_QUEUES as u64) == 0 {
            return Err("device has no queues");
        }
        wr::<u16>(common + C_QUEUE_SELECT as u64, 0);
        let offered = rd::<u16>(common + C_QUEUE_SIZE as u64);
        if offered < QSIZE {
            return Err("queue smaller than expected");
        }
        wr::<u16>(common + C_QUEUE_SIZE as u64, QSIZE);
        wr::<u64>(common + C_QUEUE_DESC as u64, dma_phys + DESC_OFF as u64);
        wr::<u64>(common + C_QUEUE_DRIVER as u64, dma_phys + AVAIL_OFF as u64);
        wr::<u64>(common + C_QUEUE_DEVICE as u64, dma_phys + USED_OFF as u64);
        // Tell the device we don't want interrupts (we poll).
        wr::<u16>(dma_virt + AVAIL_OFF as u64, 1);
        let qnotify_off = rd::<u16>(common + C_QUEUE_NOTIFY_OFF as u64) as u64;
        wr::<u16>(common + C_QUEUE_ENABLE as u64, 1);
        wr::<u8>(common + C_STATUS as u64, STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);

        let capacity_sectors = rd::<u64>(devcfg);
        let blocks = capacity_sectors / SECTORS_PER_BLOCK;
        Ok(VirtioBlk {
            common,
            notify: notify + qnotify_off * notify_mult,
            dma_phys,
            dma_virt,
            avail_idx: 0,
            last_used: 0,
            blocks,
            read_only: want_lo & F_BLK_RO != 0,
            can_flush: want_lo & F_BLK_FLUSH != 0,
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn desc(&self, i: u64, addr: u64, len: u32, flags: u16, next: u16) {
        let d = self.dma_virt + DESC_OFF as u64 + i * 16;
        wr::<u64>(d, addr);
        wr::<u32>(d + 8, len);
        wr::<u16>(d + 12, flags);
        wr::<u16>(d + 14, next);
    }

    /// Submit one request and wait for it. `data` is `Some(true)` if the device reads our buffer
    /// (write request), `Some(false)` if it fills it (read request), `None` for no data (flush).
    fn request(&mut self, typ: u32, sector: u64, data: Option<bool>) -> Result<(), IoError> {
        let hdr = self.dma_virt + HDR_OFF as u64;
        wr::<u32>(hdr, typ);
        wr::<u32>(hdr + 4, 0);
        wr::<u64>(hdr + 8, sector);
        wr::<u8>(self.dma_virt + STATUS_OFF as u64, 0xFF);

        self.desc(0, self.dma_phys + HDR_OFF as u64, 16, DESC_NEXT, if data.is_some() { 1 } else { 2 });
        if let Some(device_reads) = data {
            let flags = DESC_NEXT | if device_reads { 0 } else { DESC_WRITE };
            self.desc(1, self.dma_phys + DATA_OFF as u64, BLOCK_SIZE as u32, flags, 2);
        }
        self.desc(2, self.dma_phys + STATUS_OFF as u64, 1, DESC_WRITE, 0);

        let avail = self.dma_virt + AVAIL_OFF as u64;
        wr::<u16>(avail + 4 + (self.avail_idx % QSIZE) as u64 * 2, 0);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        wr::<u16>(avail + 2, self.avail_idx);
        fence(Ordering::SeqCst);
        wr::<u16>(self.notify, 0);

        let used = self.dma_virt + USED_OFF as u64;
        let deadline = crate::time::uptime_ms() + REQUEST_TIMEOUT_MS;
        loop {
            fence(Ordering::SeqCst);
            if rd::<u16>(used + 2) != self.last_used {
                break;
            }
            if crate::time::uptime_ms() > deadline {
                error!("virtio-blk: request timed out");
                return Err(IoError::Device);
            }
            crate::sched::yield_now();
        }
        self.last_used = self.last_used.wrapping_add(1);
        fence(Ordering::SeqCst);
        match rd::<u8>(self.dma_virt + STATUS_OFF as u64) {
            0 => Ok(()),
            _ => Err(IoError::Device),
        }
    }

    #[allow(dead_code)]
    fn device_status(&self) -> u8 {
        rd::<u8>(self.common + C_STATUS as u64)
    }
}

impl BlockDevice for VirtioBlk {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.request(T_IN, n * SECTORS_PER_BLOCK, Some(false))?;
        // SAFETY: the data page is part of our DMA region; the device has finished writing it.
        unsafe { core::ptr::copy_nonoverlapping((self.dma_virt + DATA_OFF as u64) as *const u8, buf.as_mut_ptr(), BLOCK_SIZE) };
        Ok(())
    }

    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        if self.read_only {
            return Err(IoError::Device);
        }
        // SAFETY: the data page is part of our DMA region and no request is in flight.
        unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), (self.dma_virt + DATA_OFF as u64) as *mut u8, BLOCK_SIZE) };
        self.request(T_OUT, n * SECTORS_PER_BLOCK, Some(true))
    }

    fn flush(&mut self) -> Result<(), IoError> {
        if self.can_flush { self.request(T_FLUSH, 0, None) } else { Ok(()) }
    }
}
