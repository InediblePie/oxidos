//! USB: xHCI host controllers, HID boot keyboards and bulk-only mass-storage disks.
//!
//! `init` runs at boot after the scheduler is up: it brings up every xHCI controller, enumerates
//! the devices already plugged into root ports (no hot-plug and no external hubs yet), starts a
//! polling task per keyboard and returns the mass-storage disks for the storage layer.
//! `noxhci` on the kernel command line (`cmdline:` in limine.conf) skips all of it.

pub mod xhci;

use crate::dma::DmaBuf;
use crate::pci;
use alloc::{sync::Arc, vec::Vec};
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};
use usb::descriptors::{CLASS_HID, CLASS_MASS_STORAGE};
use usb::msc;
use xhci::{CC_STALL, Controller, EpSpec, UsbError};

fn speed_name(speed: u8) -> &'static str {
    match speed {
        1 => "full-speed",
        2 => "low-speed",
        3 => "high-speed",
        4 => "SuperSpeed",
        5 => "SuperSpeed+",
        _ => "unknown speed",
    }
}

/// Start every xHCI controller; returns the USB mass-storage disks found.
pub fn init(devs: &[pci::Device]) -> Vec<UsbDisk> {
    let mut disks = Vec::new();
    if crate::boot::has_flag("noxhci") {
        info!("usb: disabled by the kernel command line (noxhci)");
        return disks;
    }
    for d in devs.iter().filter(|d| d.class == 0x0C && d.subclass == 0x03 && d.prog_if == 0x30) {
        let ctrl = match Controller::init(d) {
            Ok(c) => c,
            Err(e) => {
                warn!("usb: xhci {:02x}:{:02x}.{} ({:04x}:{:04x}): {e}", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device);
                continue;
            }
        };
        for e in ctrl.enumerate() {
            info!(
                "{}: port {} {} device, class {:#x}, {} interface(s)",
                ctrl.name,
                e.port,
                speed_name(e.speed),
                e.class,
                e.config.interfaces.len()
            );
            if let Some(i) = e.config.find(CLASS_HID, Some(1), Some(1)) {
                match start_keyboard(&ctrl, &e, i) {
                    Ok(()) => info!("{}: port {}: USB keyboard ready", ctrl.name, e.port),
                    Err(err) => warn!("{}: port {}: keyboard setup failed: {err:?}", ctrl.name, e.port),
                }
            } else if let Some(i) = e.config.find(CLASS_HID, Some(1), Some(2)) {
                match start_mouse(&ctrl, &e, i) {
                    Ok(()) => info!("{}: port {}: USB mouse ready", ctrl.name, e.port),
                    Err(err) => warn!("{}: port {}: mouse setup failed: {err:?}", ctrl.name, e.port),
                }
            } else if let Some(i) = e.config.find(CLASS_MASS_STORAGE, Some(msc::SUBCLASS_SCSI), Some(msc::PROTOCOL_BBB)) {
                match UsbDisk::new(&ctrl, &e, i) {
                    Ok(disk) => {
                        info!("{}: port {}: USB disk, {} MiB", ctrl.name, e.port, disk.blocks * 4096 / (1024 * 1024));
                        disks.push(disk);
                    }
                    Err(err) => warn!("{}: port {}: mass-storage setup failed: {err:?}", ctrl.name, e.port),
                }
            }
        }
    }
    disks
}

// ---- keyboard ---------------------------------------------------------------------------------

fn start_keyboard(ctrl: &Arc<Controller>, e: &xhci::Enumerated, i: &usb::descriptors::Interface) -> Result<(), UsbError> {
    let ep = i.endpoints.iter().find(|ep| ep.is_in() && ep.is_interrupt()).ok_or(UsbError::Protocol)?;
    ctrl.configure(
        e.slot,
        e.config.value,
        &[EpSpec { dci: ep.dci(), ep_type: 7, mps: ep.max_packet & 0x7FF, interval: xhci::interval_exponent(e.speed, ep.interval), max_burst: ep.max_burst }],
    )?;
    hid_boot_protocol(ctrl, e.slot, i.number);
    let (ctrl, slot, dci) = (ctrl.clone(), e.slot, ep.dci());
    crate::sched::spawn("usb-kbd", move || keyboard_task(ctrl, slot, dci));
    Ok(())
}

/// Boot protocol (0) and "report only on change" (idle 0); devices may legitimately STALL these.
fn hid_boot_protocol(ctrl: &Controller, slot: u8, interface: u8) {
    let _ = ctrl.control_nodata(slot, 0x21, 0x0B, 0, u16::from(interface));
    let _ = ctrl.control_nodata(slot, 0x21, 0x0A, 0, u16::from(interface));
}

fn keyboard_task(ctrl: Arc<Controller>, slot: u8, dci: u8) {
    let Some(buf) = DmaBuf::new(1) else { return };
    let mut kb = usb::hid::Keyboard::new();
    let mut errors = 0;
    let mut pending = match ctrl.queue(slot, dci, buf.phys(), 8, true) {
        Ok(p) => p,
        Err(_) => return,
    };
    loop {
        crate::sched::sleep_ticks(1);
        let now = crate::time::uptime_ms();
        if let Some(c) = ctrl.take_result(pending) {
            if c.ok() {
                errors = 0;
                let report = buf.bytes(0, 8);
                let bytes = kb.update(&report, now);
                if usb::hid::emergency_chord(&report) && crate::keyboard::emergency() {
                    kb.stop_repeat();
                } else {
                    for b in bytes {
                        crate::keyboard::push(b);
                    }
                }
            } else {
                errors += 1;
                if errors > 20 {
                    warn!("usb-kbd: giving up after repeated errors (last code {})", c.code);
                    return;
                }
                if ctrl.recover_endpoint(slot, dci).is_err() {
                    return;
                }
            }
            pending = match ctrl.queue(slot, dci, buf.phys(), 8, true) {
                Ok(p) => p,
                Err(_) => return,
            };
        }
        if let Some(seq) = kb.repeat(now) {
            for &b in seq.as_slice() {
                crate::keyboard::push(b);
            }
        }
    }
}

// ---- mouse --------------------------------------------------------------------------------------

/// Bytes asked for per report: a boot mouse sends three or four.
const MOUSE_REPORT: u32 = 8;

fn start_mouse(ctrl: &Arc<Controller>, e: &xhci::Enumerated, i: &usb::descriptors::Interface) -> Result<(), UsbError> {
    let ep = i.endpoints.iter().find(|ep| ep.is_in() && ep.is_interrupt()).ok_or(UsbError::Protocol)?;
    ctrl.configure(
        e.slot,
        e.config.value,
        &[EpSpec { dci: ep.dci(), ep_type: 7, mps: ep.max_packet & 0x7FF, interval: xhci::interval_exponent(e.speed, ep.interval), max_burst: ep.max_burst }],
    )?;
    hid_boot_protocol(ctrl, e.slot, i.number);
    let (ctrl, slot, dci) = (ctrl.clone(), e.slot, ep.dci());
    crate::sched::spawn("usb-mouse", move || mouse_task(ctrl, slot, dci));
    Ok(())
}

fn mouse_task(ctrl: Arc<Controller>, slot: u8, dci: u8) {
    let Some(buf) = DmaBuf::new(1) else { return };
    let mut errors = 0;
    let Ok(mut pending) = ctrl.queue(slot, dci, buf.phys(), MOUSE_REPORT, true) else { return };
    loop {
        crate::sched::sleep_ticks(1);
        let Some(c) = ctrl.take_result(pending) else { continue };
        if c.ok() {
            errors = 0;
            if let Some(report) = gfxabi::input::usb_mouse(&buf.bytes(0, 4)) {
                crate::input::pointer(report);
            }
        } else {
            errors += 1;
            if errors > 20 || ctrl.recover_endpoint(slot, dci).is_err() {
                return;
            }
        }
        buf.zero();
        pending = match ctrl.queue(slot, dci, buf.phys(), MOUSE_REPORT, true) {
            Ok(p) => p,
            Err(_) => return,
        };
    }
}

// ---- mass storage -------------------------------------------------------------------------------

pub struct UsbDisk {
    ctrl: Arc<Controller>,
    slot: u8,
    interface: u8,
    in_ep: u8,
    out_ep: u8,
    in_dci: u8,
    out_dci: u8,
    /// Page 0: CBW at 0, CSW at 64. Page 1: one 4 KiB data block.
    buf: DmaBuf,
    tag: u32,
    sector_size: u32,
    blocks: u64,
}

const DATA_OFF: usize = 4096;
const CSW_OFF: usize = 64;
const IO_TIMEOUT_MS: u64 = 10_000;

enum Data {
    None,
    In(usize),
    Out(usize),
}

impl UsbDisk {
    fn new(ctrl: &Arc<Controller>, e: &xhci::Enumerated, i: &usb::descriptors::Interface) -> Result<UsbDisk, UsbError> {
        let bin = i.endpoints.iter().find(|ep| ep.is_in() && ep.is_bulk()).ok_or(UsbError::Protocol)?;
        let bout = i.endpoints.iter().find(|ep| !ep.is_in() && ep.is_bulk()).ok_or(UsbError::Protocol)?;
        ctrl.configure(
            e.slot,
            e.config.value,
            &[
                EpSpec { dci: bout.dci(), ep_type: 2, mps: bout.max_packet & 0x7FF, interval: 0, max_burst: bout.max_burst },
                EpSpec { dci: bin.dci(), ep_type: 6, mps: bin.max_packet & 0x7FF, interval: 0, max_burst: bin.max_burst },
            ],
        )?;
        let mut d = UsbDisk {
            ctrl: ctrl.clone(),
            slot: e.slot,
            interface: i.number,
            in_ep: bin.address,
            out_ep: bout.address,
            in_dci: bin.dci(),
            out_dci: bout.dci(),
            buf: DmaBuf::new(2).ok_or(UsbError::NoMem)?,
            tag: 0,
            sector_size: 512,
            blocks: 0,
        };
        // Sticks need a moment to spin up; the first commands often fail with "unit attention".
        let mut ready = false;
        for _ in 0..15 {
            match d.command(&msc::TEST_UNIT_READY, Data::None) {
                Ok(()) => {
                    ready = true;
                    break;
                }
                Err(_) => {
                    let _ = d.command(&msc::REQUEST_SENSE, Data::In(18));
                    crate::sched::sleep_ms(200);
                }
            }
        }
        if !ready {
            return Err(UsbError::Timeout);
        }
        d.command(&msc::READ_CAPACITY_10, Data::In(8)).map_err(|_| UsbError::Protocol)?;
        let (sectors, size) = msc::parse_capacity(&d.buf.bytes(DATA_OFF, 8)).ok_or(UsbError::Protocol)?;
        if size != 512 && size != 4096 {
            return Err(UsbError::Protocol);
        }
        d.sector_size = size;
        d.blocks = sectors * size as u64 / BLOCK_SIZE as u64;
        Ok(d)
    }

    fn clear_halt(&self, dci: u8, ep_addr: u8) {
        let _ = self.ctrl.recover_endpoint(self.slot, dci);
        let _ = self.ctrl.control_nodata(self.slot, 0x02, 1, 0, ep_addr as u16);
    }

    /// Bulk-only reset recovery (spec 5.3.4).
    fn reset_recovery(&self) {
        let _ = self.ctrl.control_nodata(self.slot, 0x21, 0xFF, 0, self.interface as u16);
        self.clear_halt(self.in_dci, self.in_ep);
        self.clear_halt(self.out_dci, self.out_ep);
    }

    /// One bulk transfer; stalls are cleared and reported as `Err(true)`, other failures `Err(false)`.
    fn bulk(&self, dci: u8, ep_addr: u8, off: usize, len: usize) -> Result<(), bool> {
        match self.ctrl.transfer(self.slot, dci, self.buf.phys() + off as u64, len as u32, IO_TIMEOUT_MS) {
            Ok(c) if c.ok() => Ok(()),
            Ok(c) if c.code == CC_STALL => {
                self.clear_halt(dci, ep_addr);
                Err(true)
            }
            _ => Err(false),
        }
    }

    /// Run one SCSI command: command block, optional data stage, status.
    fn command(&mut self, cdb: &[u8], data: Data) -> Result<(), IoError> {
        self.tag = self.tag.wrapping_add(1);
        let (len, data_in) = match data {
            Data::None => (0, false),
            Data::In(n) => (n, true),
            Data::Out(n) => (n, false),
        };
        self.buf.write_bytes(0, &msc::cbw(self.tag, len as u32, data_in, cdb));
        self.bulk(self.out_dci, self.out_ep, 0, msc::CBW_LEN).map_err(|_| {
            self.reset_recovery();
            IoError::Device
        })?;
        let mut data_ok = true;
        if len > 0 {
            let (dci, ep) = if data_in { (self.in_dci, self.in_ep) } else { (self.out_dci, self.out_ep) };
            match self.bulk(dci, ep, DATA_OFF, len) {
                Ok(()) => {}
                Err(true) => data_ok = false, // stalled: the status stage still follows
                Err(false) => {
                    self.reset_recovery();
                    return Err(IoError::Device);
                }
            }
        }
        let mut status = self.bulk(self.in_dci, self.in_ep, CSW_OFF, msc::CSW_LEN);
        if status == Err(true) {
            status = self.bulk(self.in_dci, self.in_ep, CSW_OFF, msc::CSW_LEN); // one retry after clearing the halt
        }
        if status.is_err() {
            self.reset_recovery();
            return Err(IoError::Device);
        }
        match msc::parse_csw(&self.buf.bytes(CSW_OFF, msc::CSW_LEN), self.tag) {
            Ok(_) if data_ok => Ok(()),
            Ok(_) | Err(msc::CswError::Failed) => Err(IoError::Device),
            Err(_) => {
                self.reset_recovery();
                Err(IoError::Device)
            }
        }
    }

    fn lba_of(&self, n: u64) -> Result<(u32, u16), IoError> {
        let per = BLOCK_SIZE as u64 / self.sector_size as u64;
        let lba = n.checked_mul(per).filter(|&l| l + per <= u32::MAX as u64).ok_or(IoError::OutOfRange)?;
        Ok((lba as u32, per as u16))
    }
}

impl BlockDevice for UsbDisk {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        let (lba, count) = self.lba_of(n)?;
        self.command(&msc::read10(lba, count), Data::In(BLOCK_SIZE))?;
        buf.copy_from_slice(&self.buf.bytes(DATA_OFF, BLOCK_SIZE));
        Ok(())
    }

    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        let (lba, count) = self.lba_of(n)?;
        self.buf.write_bytes(DATA_OFF, buf);
        self.command(&msc::write10(lba, count), Data::Out(BLOCK_SIZE))
    }

    fn flush(&mut self) -> Result<(), IoError> {
        // Not every stick implements SYNCHRONIZE CACHE; a failure there is not an error.
        let _ = self.command(&msc::SYNCHRONIZE_CACHE_10, Data::None);
        Ok(())
    }
}
