//! Minimal AHCI (SATA) driver: polled, one command slot, one 4 KiB transfer at a time.
//! Finds every port with an ATA disk behind it and exposes each as a `BlockDevice`.
//! `noahci` on the kernel command line disables it. Needs the BIOS to run the controller in AHCI
//! mode (not "IDE"/"Legacy" mode). No NCQ, no hot-plug, no ATAPI, no port multipliers, no interrupts.

use crate::dma::DmaBuf;
use crate::pci;
use alloc::{string::String, vec::Vec};
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};

const HBA_CAP: u64 = 0x00;
const HBA_GHC: u64 = 0x04;
const HBA_PI: u64 = 0x0C;
const GHC_AE: u32 = 1 << 31;
const GHC_IE: u32 = 1 << 1;

const P_CLB: u64 = 0x00;
const P_FB: u64 = 0x08;
const P_IS: u64 = 0x10;
const P_IE: u64 = 0x14;
const P_CMD: u64 = 0x18;
const P_TFD: u64 = 0x20;
const P_SIG: u64 = 0x24;
const P_SSTS: u64 = 0x28;
const P_SERR: u64 = 0x30;
const P_CI: u64 = 0x38;

const CMD_ST: u32 = 1;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;

const SIG_ATA: u32 = 0x0000_0101;
const TFD_ERR: u32 = 1;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
const IS_TFES: u32 = 1 << 30;

const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_EXT: u8 = 0xEA;
const ATA_IDENTIFY: u8 = 0xEC;

// Layout of the first DMA page: command list (1 KiB), received-FIS area (256 B), command table.
const OFF_FIS: usize = 1024;
const OFF_CT: usize = 2048;
const OFF_PRD: usize = OFF_CT + 0x80;
const DATA: usize = 4096;

fn rd32(a: u64) -> u32 {
    // SAFETY: `a` lies inside the mapped HBA register window.
    unsafe { (a as *const u32).read_volatile() }
}
fn wr32(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { (a as *mut u32).write_volatile(v) }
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

pub struct Ahci {
    port: u64,
    /// Page 0: command structures; page 1: the data block.
    buf: DmaBuf,
    pub model: String,
    sector_size: u32,
    blocks: u64,
    pub port_no: u32,
}

pub fn probe(devs: &[pci::Device]) -> Vec<Ahci> {
    let mut out = Vec::new();
    if crate::boot::has_flag("noahci") {
        info!("ahci: disabled by the kernel command line (noahci)");
        return out;
    }
    for d in devs.iter().filter(|d| d.class == 0x01 && d.subclass == 0x01) {
        warn!("ahci: SATA controller {:04x}:{:04x} is in IDE/legacy mode; set the SATA mode to AHCI in the firmware setup", d.vendor, d.device);
    }
    for d in devs.iter().filter(|d| d.class == 0x01 && d.subclass == 0x06 && d.prog_if == 0x01) {
        match init_controller(d, &mut out) {
            Ok(n) => info!("ahci {:02x}:{:02x}.{} ({:04x}:{:04x}): {n} disk(s)", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device),
            Err(e) => warn!("ahci {:02x}:{:02x}.{} ({:04x}:{:04x}): {e}", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device),
        }
    }
    out
}

fn init_controller(dev: &pci::Device, out: &mut Vec<Ahci>) -> Result<usize, &'static str> {
    let abar = dev.bar_mem(5).ok_or("no ABAR (BAR5)")?;
    dev.enable_mem_and_dma();
    crate::vmm::ensure_mapped(abar, 0x1100, crate::vmm::MMIO);
    let hba = crate::mem::phys_to_virt(abar);
    let cap = rd32(hba + HBA_CAP);
    let s64 = cap & (1 << 31) != 0;
    // Take over from firmware: AHCI mode on, interrupts off (everything is polled).
    wr32(hba + HBA_GHC, (rd32(hba + HBA_GHC) | GHC_AE) & !GHC_IE);
    let pi = rd32(hba + HBA_PI);
    let mut found = 0;
    for n in 0..32u32 {
        if pi & (1 << n) == 0 {
            continue;
        }
        let port = hba + 0x100 + 0x80 * n as u64;
        match init_port(port, n, s64) {
            Ok(Some(d)) => {
                info!("ahci: port {n}: {} ({} MiB, {}-byte sectors)", d.model, d.blocks * 4096 / (1024 * 1024), d.sector_size);
                out.push(d);
                found += 1;
            }
            Ok(None) => {}
            Err(e) => warn!("ahci: port {n}: {e}"),
        }
    }
    Ok(found)
}

fn stop_port(port: u64) -> bool {
    let cmd = rd32(port + P_CMD);
    wr32(port + P_CMD, cmd & !(CMD_ST | CMD_FRE));
    wait_until(500, || rd32(port + P_CMD) & (CMD_CR | CMD_FR) == 0)
}

fn start_port(port: u64) -> bool {
    if !wait_until(1000, || rd32(port + P_TFD) & (TFD_BSY | TFD_DRQ) == 0) {
        return false;
    }
    let cmd = rd32(port + P_CMD);
    wr32(port + P_CMD, cmd | CMD_FRE);
    wr32(port + P_CMD, rd32(port + P_CMD) | CMD_ST);
    true
}

fn init_port(port: u64, n: u32, s64: bool) -> Result<Option<Ahci>, &'static str> {
    let ssts = rd32(port + P_SSTS);
    // DET = 3: device present and PHY up; IPM = 1: active.
    if ssts & 0xF != 3 || (ssts >> 8) & 0xF != 1 {
        return Ok(None);
    }
    if rd32(port + P_SIG) != SIG_ATA {
        return Ok(None); // ATAPI (optical drives), port multipliers, enclosure management
    }
    if !stop_port(port) {
        return Err("port would not stop");
    }
    let buf = DmaBuf::new(2).ok_or("out of memory")?;
    if !s64 && buf.phys() + 2 * 4096 > 1 << 32 {
        return Err("controller is 32-bit only and DMA memory is above 4 GiB");
    }
    wr32(port + P_CLB, buf.phys() as u32);
    wr32(port + P_CLB + 4, (buf.phys() >> 32) as u32);
    wr32(port + P_FB, (buf.phys() + OFF_FIS as u64) as u32);
    wr32(port + P_FB + 4, ((buf.phys() + OFF_FIS as u64) >> 32) as u32);
    wr32(port + P_SERR, 0xFFFF_FFFF);
    wr32(port + P_IS, 0xFFFF_FFFF);
    wr32(port + P_IE, 0);
    if !start_port(port) {
        return Err("device stuck busy");
    }
    let mut d = Ahci { port, buf, model: String::new(), sector_size: 512, blocks: 0, port_no: n };
    d.command(ATA_IDENTIFY, 0, 0, false, 512).map_err(|_| "IDENTIFY failed")?;
    let id: Vec<u16> = (0..256).map(|i| d.buf.read::<u16>(DATA + i * 2)).collect();
    // Model: words 27..=46, two ASCII characters per word, high byte first.
    let mut model = String::new();
    for w in &id[27..47] {
        model.push((w >> 8) as u8 as char);
        model.push((w & 0xFF) as u8 as char);
    }
    d.model = model.split_whitespace().collect::<Vec<_>>().join(" ");
    let lba48 = id[83] & (1 << 10) != 0;
    let sectors: u64 = if lba48 {
        id[100] as u64 | (id[101] as u64) << 16 | (id[102] as u64) << 32 | (id[103] as u64) << 48
    } else {
        id[60] as u64 | (id[61] as u64) << 16
    };
    // Words 117-118 hold the logical sector size in words when word 106 bit 12 is set.
    let size = if id[106] & (1 << 14) != 0 && id[106] & (1 << 15) == 0 && id[106] & (1 << 12) != 0 {
        (id[117] as u32 | (id[118] as u32) << 16) * 2
    } else {
        512
    };
    if !lba48 || (size != 512 && size != 4096) || sectors == 0 {
        return Err("unsupported disk (needs 48-bit LBA and 512- or 4096-byte sectors)");
    }
    d.sector_size = size;
    d.blocks = sectors * size as u64 / BLOCK_SIZE as u64;
    Ok(Some(d))
}

impl Ahci {
    /// Run one command through slot 0. `len` bytes of the data page are the transfer (0 = none).
    fn command(&mut self, cmd: u8, lba: u64, sectors: u16, write: bool, len: usize) -> Result<(), IoError> {
        let port = self.port;
        let b = &self.buf;
        // Command header 0: 5-dword H2D FIS, optional write flag, one PRD entry.
        let prdtl = (len > 0) as u32;
        b.write::<u32>(0, 5 | if write { 1 << 6 } else { 0 } | prdtl << 16);
        b.write::<u32>(4, 0); // PRDBC
        b.write::<u32>(8, (b.phys() + OFF_CT as u64) as u32);
        b.write::<u32>(12, ((b.phys() + OFF_CT as u64) >> 32) as u32);
        // Command FIS.
        let mut fis = [0u8; 20];
        fis[0] = 0x27;
        fis[1] = 0x80;
        fis[2] = cmd;
        fis[4] = lba as u8;
        fis[5] = (lba >> 8) as u8;
        fis[6] = (lba >> 16) as u8;
        fis[7] = 0x40; // LBA mode
        fis[8] = (lba >> 24) as u8;
        fis[9] = (lba >> 32) as u8;
        fis[10] = (lba >> 40) as u8;
        fis[12] = sectors as u8;
        fis[13] = (sectors >> 8) as u8;
        b.write_bytes(OFF_CT, &fis);
        if len > 0 {
            let data = b.phys() + DATA as u64;
            b.write::<u32>(OFF_PRD, data as u32);
            b.write::<u32>(OFF_PRD + 4, (data >> 32) as u32);
            b.write::<u32>(OFF_PRD + 8, 0);
            b.write::<u32>(OFF_PRD + 12, (len - 1) as u32);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        wr32(port + P_IS, 0xFFFF_FFFF);
        wr32(port + P_CI, 1);
        let done = wait_until(10_000, || rd32(port + P_CI) & 1 == 0 || rd32(port + P_IS) & IS_TFES != 0);
        let failed = !done || rd32(port + P_IS) & IS_TFES != 0 || rd32(port + P_TFD) & TFD_ERR != 0;
        if failed {
            // Restart the port to clear the error state.
            wr32(port + P_SERR, 0xFFFF_FFFF);
            stop_port(port);
            wr32(port + P_IS, 0xFFFF_FFFF);
            start_port(port);
            return Err(IoError::Device);
        }
        Ok(())
    }

    fn lba_of(&self, n: u64) -> (u64, u16) {
        let per = BLOCK_SIZE as u64 / self.sector_size as u64;
        (n * per, per as u16)
    }
}

impl BlockDevice for Ahci {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        let (lba, count) = self.lba_of(n);
        self.command(ATA_READ_DMA_EXT, lba, count, false, BLOCK_SIZE)?;
        buf.copy_from_slice(&self.buf.bytes(DATA, BLOCK_SIZE));
        Ok(())
    }

    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.buf.write_bytes(DATA, buf);
        let (lba, count) = self.lba_of(n);
        self.command(ATA_WRITE_DMA_EXT, lba, count, true, BLOCK_SIZE)
    }

    fn flush(&mut self) -> Result<(), IoError> {
        self.command(ATA_FLUSH_EXT, 0, 0, false, 0)
    }
}
