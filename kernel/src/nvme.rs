//! Minimal NVMe driver: one admin queue pair and one I/O queue pair, polled, one command at a
//! time, 4 KiB transfers (a single PRP). Exposes namespace 1 as a `BlockDevice`.
//! `nonvme` on the kernel command line disables it. No interrupts, no MSI, no multi-namespace.

use crate::dma::DmaBuf;
use crate::pci;
use alloc::vec::Vec;
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};

const REG_CAP: u64 = 0x00;
const REG_INTMS: u64 = 0x0C;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1C;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;

const QDEPTH: usize = 16;
const TIMEOUT_MS: u64 = 5_000;

fn rd32(a: u64) -> u32 {
    // SAFETY: `a` lies inside the mapped controller register window.
    unsafe { (a as *const u32).read_volatile() }
}
fn wr32(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { (a as *mut u32).write_volatile(v) }
}
fn rd64(a: u64) -> u64 {
    rd32(a) as u64 | (rd32(a + 4) as u64) << 32
}
fn wr64(a: u64, v: u64) {
    wr32(a, v as u32);
    wr32(a + 4, (v >> 32) as u32);
}

fn wait_until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = crate::time::uptime_ms() + ms;
    loop {
        if f() {
            return true;
        }
        if crate::time::uptime_ms() > end {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// A submission/completion queue pair.
struct Queue {
    sq: DmaBuf,
    cq: DmaBuf,
    sq_tail: usize,
    cq_head: usize,
    phase: bool,
    sq_db: u64,
    cq_db: u64,
    next_cid: u16,
}

impl Queue {
    fn new(sq_db: u64, cq_db: u64) -> Option<Queue> {
        let q = Queue { sq: DmaBuf::new(1)?, cq: DmaBuf::new(1)?, sq_tail: 0, cq_head: 0, phase: true, sq_db, cq_db, next_cid: 1 };
        q.sq.zero();
        q.cq.zero();
        Some(q)
    }

    /// Submit one command (`dw` = command dwords 0, 10..15 are filled by the caller via `cmd`) and
    /// wait for its completion. Returns the status field (0 = success).
    fn run(&mut self, mut cmd: [u32; 16]) -> Result<(), u16> {
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1).max(1);
        cmd[0] = (cmd[0] & 0xFFFF) | (cid as u32) << 16;
        for (i, d) in cmd.iter().enumerate() {
            self.sq.write::<u32>(self.sq_tail * 64 + i * 4, *d);
        }
        self.sq_tail = (self.sq_tail + 1) % QDEPTH;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        wr32(self.sq_db, self.sq_tail as u32);
        let phase = self.phase;
        let head = self.cq_head;
        let mut dw3 = 0u32;
        let ok = wait_until(TIMEOUT_MS, || {
            dw3 = self.cq.read::<u32>(head * 16 + 12);
            (dw3 >> 16) & 1 == phase as u32
        });
        if !ok {
            return Err(0xFFFF);
        }
        self.cq_head = (head + 1) % QDEPTH;
        if self.cq_head == 0 {
            self.phase = !self.phase;
        }
        wr32(self.cq_db, self.cq_head as u32);
        let status = (dw3 >> 17) as u16;
        if status == 0 { Ok(()) } else { Err(status) }
    }
}

pub struct Nvme {
    io: Queue,
    scratch: DmaBuf,
    blocks: u64,
    lba_shift: u32,
    _admin: Queue,
}

// SAFETY: the controller is only used through `&mut self`; DMA buffers are plain memory.
unsafe impl Send for Nvme {}

pub fn probe(devs: &[pci::Device]) -> Vec<Nvme> {
    let mut out = Vec::new();
    if crate::boot::has_flag("nonvme") {
        info!("nvme: disabled by the kernel command line (nonvme)");
        return out;
    }
    for d in devs.iter().filter(|d| d.class == 0x01 && d.subclass == 0x08 && d.prog_if == 0x02) {
        match Nvme::init(d) {
            Ok(n) => {
                info!("nvme {:02x}:{:02x}.{} ({:04x}:{:04x}): {} MiB, {}-byte sectors", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device, n.blocks * 4096 / (1024 * 1024), 1u32 << n.lba_shift);
                out.push(n);
            }
            Err(e) => warn!("nvme {:02x}:{:02x}.{} ({:04x}:{:04x}): {e}", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device),
        }
    }
    out
}

impl Nvme {
    fn init(dev: &pci::Device) -> Result<Nvme, &'static str> {
        let bar = dev.bar_mem(0).ok_or("no MMIO BAR")?;
        dev.enable_mem_and_dma();
        crate::vmm::ensure_mapped(bar, 0x4000, crate::vmm::MMIO);
        let regs = crate::mem::phys_to_virt(bar);
        let cap = rd64(regs + REG_CAP);
        let timeout_ms = ((cap >> 24) & 0xFF).max(1) * 500;
        let dstrd = ((cap >> 32) & 0xF) as u64;
        let mpsmin = (cap >> 48) & 0xF;
        if mpsmin > 0 {
            return Err("controller needs pages larger than 4 KiB");
        }
        let db = |q: u64, completion: bool| regs + 0x1000 + (2 * q + completion as u64) * (4 << dstrd);

        // Disable, configure the admin queues, enable.
        wr32(regs + REG_INTMS, 0xFFFF_FFFF);
        wr32(regs + REG_CC, 0);
        if !wait_until(timeout_ms, || rd32(regs + REG_CSTS) & 1 == 0) {
            return Err("controller did not stop");
        }
        let mut admin = Queue::new(db(0, false), db(0, true)).ok_or("out of memory")?;
        wr32(regs + REG_AQA, ((QDEPTH as u32 - 1) << 16) | (QDEPTH as u32 - 1));
        wr64(regs + REG_ASQ, admin.sq.phys());
        wr64(regs + REG_ACQ, admin.cq.phys());
        // IOCQES=4 (16 B), IOSQES=6 (64 B), 4 KiB pages, NVM command set, enable.
        wr32(regs + REG_CC, 1 | (6 << 16) | (4 << 20));
        if !wait_until(timeout_ms, || rd32(regs + REG_CSTS) & 3 != 0) {
            return Err("controller did not become ready");
        }
        if rd32(regs + REG_CSTS) & 2 != 0 {
            return Err("controller reports a fatal error");
        }

        let scratch = DmaBuf::new(1).ok_or("out of memory")?;
        // Identify namespace 1.
        scratch.zero();
        let mut c = [0u32; 16];
        c[0] = 0x06;
        c[1] = 1;
        c[6] = scratch.phys() as u32;
        c[7] = (scratch.phys() >> 32) as u32;
        c[10] = 0; // CNS 0: namespace
        admin.run(c).map_err(|_| "identify namespace failed")?;
        let nsze: u64 = scratch.read(0);
        let flbas: u8 = scratch.read(26);
        let lbaf: u32 = scratch.read(128 + 4 * (flbas & 0xF) as usize);
        let lba_shift = (lbaf >> 16) & 0xFF;
        if nsze == 0 || (lba_shift != 9 && lba_shift != 12) {
            return Err("unsupported namespace (size or sector format)");
        }
        let blocks = nsze << lba_shift >> 12;

        // I/O queue pair 1.
        let io = Queue::new(db(1, false), db(1, true)).ok_or("out of memory")?;
        let mut c = [0u32; 16];
        c[0] = 0x05; // create I/O completion queue
        c[6] = io.cq.phys() as u32;
        c[7] = (io.cq.phys() >> 32) as u32;
        c[10] = ((QDEPTH as u32 - 1) << 16) | 1;
        c[11] = 1; // physically contiguous, interrupts off
        admin.run(c).map_err(|_| "create I/O CQ failed")?;
        let mut c = [0u32; 16];
        c[0] = 0x01; // create I/O submission queue
        c[6] = io.sq.phys() as u32;
        c[7] = (io.sq.phys() >> 32) as u32;
        c[10] = ((QDEPTH as u32 - 1) << 16) | 1;
        c[11] = (1 << 16) | 1; // completion queue 1, contiguous
        admin.run(c).map_err(|_| "create I/O SQ failed")?;

        Ok(Nvme { io, scratch, blocks, lba_shift, _admin: admin })
    }

    fn rw(&mut self, opcode: u32, n: u64) -> Result<(), IoError> {
        let lbas = (BLOCK_SIZE >> self.lba_shift) as u64;
        let slba = n * lbas;
        let mut c = [0u32; 16];
        c[0] = opcode;
        c[1] = 1;
        c[6] = self.scratch.phys() as u32;
        c[7] = (self.scratch.phys() >> 32) as u32;
        c[10] = slba as u32;
        c[11] = (slba >> 32) as u32;
        c[12] = (lbas - 1) as u32;
        self.io.run(c).map_err(|_| IoError::Device)
    }
}

impl BlockDevice for Nvme {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.rw(0x02, n)?;
        buf.copy_from_slice(&self.scratch.bytes(0, BLOCK_SIZE));
        Ok(())
    }

    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.scratch.write_bytes(0, buf);
        self.rw(0x01, n)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        let mut c = [0u32; 16];
        c[0] = 0x00;
        c[1] = 1;
        // A volatile write cache may be absent, in which case Flush still succeeds.
        self.io.run(c).map_err(|_| IoError::Device)
    }
}
