//! xHCI (USB 3.x host controller) driver: polled, no interrupts, root-hub ports only (no external
//! hubs yet). One command ring, one event ring (interrupter 0) and one transfer ring per endpoint.
//!
//! Completions are matched by the physical address of the TRB that produced them: whoever submits
//! work remembers the TRB address and later calls `take_result`, which first drains the event
//! ring into a map. Any task may drain the ring, so the keyboard poller and the mass-storage
//! driver can share one controller.
//!
//! Spec references are to the xHCI specification 1.2.

use crate::dma::DmaBuf;
use crate::mem::phys_to_virt;
use crate::pci;
use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};
use core::sync::atomic::{Ordering, fence};

// Capability registers.
const CAP_HCSPARAMS1: u64 = 0x04;
const CAP_HCSPARAMS2: u64 = 0x08;
const CAP_HCCPARAMS1: u64 = 0x10;
const CAP_DBOFF: u64 = 0x14;
const CAP_RTSOFF: u64 = 0x18;
// Operational registers (offset from the operational base).
const OP_USBCMD: u64 = 0x00;
const OP_USBSTS: u64 = 0x04;
const OP_CRCR: u64 = 0x18;
const OP_DCBAAP: u64 = 0x30;
const OP_CONFIG: u64 = 0x38;
const OP_PORTSC: u64 = 0x400;
const CMD_RUN: u32 = 1 << 0;
const CMD_HCRST: u32 = 1 << 1;
const STS_HCH: u32 = 1 << 0;
const STS_CNR: u32 = 1 << 11;
// Port status/control bits.
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_PRC: u32 = 1 << 21;
/// Write-1-to-clear change bits (CSC, PEC, WRC, OCC, PRC, PLC, CEC); PED is also RW1C and must never be written back as 1.
const PORT_RW1C: u32 = (0x7F << 17) | PORT_PED;
// TRB types.
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const CMD_ENABLE_SLOT: u32 = 9;
const CMD_ADDRESS_DEVICE: u32 = 11;
const CMD_CONFIGURE_ENDPOINT: u32 = 12;
const CMD_EVALUATE_CONTEXT: u32 = 13;
const CMD_RESET_ENDPOINT: u32 = 14;
const CMD_SET_TR_DEQUEUE: u32 = 16;
const EVT_TRANSFER: u32 = 32;
const EVT_COMMAND: u32 = 33;
const TRB_IOC: u32 = 1 << 5;
const TRB_ISP: u32 = 1 << 2;
const TRB_IDT: u32 = 1 << 6;
const TRB_DIR_IN: u32 = 1 << 16;

pub const CC_SUCCESS: u8 = 1;
pub const CC_STALL: u8 = 6;
pub const CC_SHORT: u8 = 13;

const RING_TRBS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbError {
    NoMem,
    Timeout,
    /// The controller completed the request with this completion code.
    Failed(u8),
    NoDevice,
    Protocol,
}

#[derive(Debug, Clone, Copy)]
pub struct Completion {
    pub code: u8,
    /// Slot id (meaningful for command completions such as Enable Slot).
    pub slot: u8,
    /// Bytes *not* transferred.
    pub residual: u32,
}

impl Completion {
    pub fn ok(&self) -> bool {
        self.code == CC_SUCCESS || self.code == CC_SHORT
    }
}

/// A transfer or command ring (producer side). The last TRB is a link back to the start.
struct Ring {
    buf: DmaBuf,
    enq: usize,
    cycle: bool,
}

impl Ring {
    fn new() -> Option<Ring> {
        let buf = DmaBuf::new(1)?;
        let link = (RING_TRBS - 1) * 16;
        buf.write::<u64>(link, buf.phys());
        buf.write::<u32>(link + 12, (TRB_LINK << 10) | (1 << 1)); // toggle cycle
        Some(Ring { buf, enq: 0, cycle: true })
    }

    fn phys(&self) -> u64 {
        self.buf.phys()
    }

    /// Physical address of the next TRB to be written and the cycle bit to use with it.
    fn position(&self) -> (u64, bool) {
        (self.buf.phys() + self.enq as u64 * 16, self.cycle)
    }

    /// Enqueue a TRB; returns its physical address. `control` must not contain the cycle bit.
    fn push(&mut self, param: u64, status: u32, control: u32) -> u64 {
        let at = self.enq * 16;
        let phys = self.buf.phys() + at as u64;
        self.buf.write::<u64>(at, param);
        self.buf.write::<u32>(at + 8, status);
        fence(Ordering::Release);
        self.buf.write::<u32>(at + 12, control | self.cycle as u32);
        self.enq += 1;
        if self.enq == RING_TRBS - 1 {
            // Hand the link TRB to the controller too, then wrap and flip the cycle state.
            let l = self.enq * 16 + 12;
            let c: u32 = self.buf.read(l);
            self.buf.write::<u32>(l, (c & !1) | self.cycle as u32);
            self.enq = 0;
            self.cycle = !self.cycle;
        }
        phys
    }
}

struct Device {
    out_ctx: DmaBuf,
    in_ctx: DmaBuf,
    rings: [Option<Ring>; 32],
}

struct Xhci {
    cap: u64,
    op: u64,
    rt: u64,
    db: u64,
    ctx_size: usize,
    max_ports: u8,
    dcbaa: DmaBuf,
    _scratch: Vec<DmaBuf>,
    cmd: Ring,
    evt: DmaBuf,
    evt_deq: usize,
    evt_ccs: bool,
    devs: Vec<Option<Device>>,
    results: BTreeMap<u64, Completion>,
    ctrl_buf: DmaBuf,
}

fn rd32(a: u64) -> u32 {
    // SAFETY: `a` lies inside the mapped controller MMIO window.
    unsafe { (a as *const u32).read_volatile() }
}
fn wr32(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { (a as *mut u32).write_volatile(v) }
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

impl Xhci {
    fn op(&self, off: u64) -> u64 {
        self.op + off
    }

    fn ring_doorbell(&self, slot: u8, target: u32) {
        wr32(self.db + slot as u64 * 4, target);
    }

    /// Drain the event ring into `results`.
    fn poll(&mut self) {
        let mut any = false;
        loop {
            let at = self.evt_deq * 16;
            let ctrl: u32 = self.evt.read(at + 12);
            if (ctrl & 1 != 0) != self.evt_ccs {
                break;
            }
            fence(Ordering::Acquire);
            let param: u64 = self.evt.read(at);
            let status: u32 = self.evt.read(at + 8);
            self.evt_deq += 1;
            if self.evt_deq == RING_TRBS {
                self.evt_deq = 0;
                self.evt_ccs = !self.evt_ccs;
            }
            any = true;
            let ty = (ctrl >> 10) & 0x3F;
            if ty == EVT_TRANSFER || ty == EVT_COMMAND {
                if self.results.len() > 64 {
                    self.results.clear(); // nobody is waiting for these
                }
                self.results.insert(param & !0xF, Completion { code: (status >> 24) as u8, slot: (ctrl >> 24) as u8, residual: status & 0xFF_FFFF });
            }
        }
        if any {
            let erdp = self.evt.phys() + self.evt_deq as u64 * 16;
            wr64(self.rt + 0x20 + 0x18, erdp | (1 << 3)); // EHB: clear "event handler busy"
        }
    }

}

pub struct Controller {
    inner: crate::sync::SpinLock<Xhci>,
    /// Serialises control transfers (they share one bounce buffer).
    control_lock: crate::sync::Mutex<()>,
    pub name: alloc::string::String,
}

/// Endpoint description for `Controller::configure`.
pub struct EpSpec {
    pub dci: u8,
    /// xHCI endpoint type: 2 bulk OUT, 6 bulk IN, 3 interrupt OUT, 7 interrupt IN.
    pub ep_type: u8,
    pub mps: u16,
    /// xHCI interval exponent (already converted, see `interval_exponent`).
    pub interval: u8,
    pub max_burst: u8,
}

/// Result of enumerating one root-port device.
pub struct Enumerated {
    pub slot: u8,
    pub port: u8,
    pub speed: u8,
    pub class: u8,
    pub config: usb::descriptors::Config,
}

/// xHCI interval exponent (125 us units, 2^n) for an endpoint descriptor's `bInterval`.
pub fn interval_exponent(speed: u8, b_interval: u8) -> u8 {
    if speed >= 3 {
        b_interval.clamp(1, 16) - 1
    } else {
        // Full/low speed: bInterval is in ms = 8 microframes each; round down to a power of two.
        let frames = (b_interval.max(1) as u32) * 8;
        (31 - frames.leading_zeros()).clamp(3, 10) as u8
    }
}

impl Controller {
    /// Initialise the controller behind `dev`. Takes it over from the firmware, resets it and starts it.
    pub fn init(dev: &pci::Device) -> Result<Arc<Controller>, &'static str> {
        let bar = dev.bar_mem(0).ok_or("no MMIO BAR")?;
        dev.enable_mem_and_dma();
        crate::vmm::ensure_mapped(bar, 0x1_0000, crate::vmm::MMIO);
        let cap = phys_to_virt(bar);
        let hcs1 = rd32(cap + CAP_HCSPARAMS1);
        let hcs2 = rd32(cap + CAP_HCSPARAMS2);
        let hcc1 = rd32(cap + CAP_HCCPARAMS1);
        let op = cap + (rd32(cap) & 0xFF) as u64;
        let rt = cap + (rd32(cap + CAP_RTSOFF) & !0x1F) as u64;
        let db = cap + (rd32(cap + CAP_DBOFF) & !0x3) as u64;
        let max_slots = (hcs1 & 0xFF) as u8;
        let max_ports = (hcs1 >> 24) as u8;
        if max_slots == 0 || max_ports == 0 {
            return Err("controller reports no slots/ports (dead device?)");
        }
        // Ports and registers beyond the first page need mapping too.
        crate::vmm::ensure_mapped(bar, (db - cap + 4 * 256).max(OP_PORTSC + 0x10 * max_ports as u64 + (op - cap)).max(0x2000), crate::vmm::MMIO);

        // 1. Ask the BIOS to let go (USB legacy support extended capability, id 1).
        let mut xecp = ((hcc1 >> 16) & 0xFFFF) as u64 * 4;
        while xecp != 0 {
            let c = rd32(cap + xecp);
            if c & 0xFF == 1 {
                if c & (1 << 16) != 0 {
                    wr32(cap + xecp, c | (1 << 24)); // OS owned semaphore
                    if !wait_until(1000, || rd32(cap + xecp) & (1 << 16) == 0) {
                        warn!("xhci: BIOS did not release the controller; continuing anyway");
                    }
                }
                // Disable the SMI sources, acknowledge pending SMI events.
                let ctl = rd32(cap + xecp + 4);
                wr32(cap + xecp + 4, (ctl & ((0x3 << 1) | (0xFF << 5) | (0x7 << 17))) | (0x7 << 29));
            }
            let next = ((c >> 8) & 0xFF) as u64 * 4;
            if next == 0 {
                break;
            }
            xecp += next;
        }

        // 2. Stop and reset.
        if !wait_until(1000, || rd32(op + OP_USBSTS) & STS_CNR == 0) {
            return Err("controller never became ready");
        }
        wr32(op + OP_USBCMD, rd32(op + OP_USBCMD) & !CMD_RUN);
        if !wait_until(500, || rd32(op + OP_USBSTS) & STS_HCH != 0) {
            return Err("controller did not halt");
        }
        wr32(op + OP_USBCMD, CMD_HCRST);
        if !wait_until(1000, || rd32(op + OP_USBCMD) & CMD_HCRST == 0 && rd32(op + OP_USBSTS) & STS_CNR == 0) {
            return Err("controller reset timed out");
        }

        // 3. Memory structures.
        let dcbaa = DmaBuf::new(1).ok_or("out of memory")?;
        let mut scratch = Vec::new();
        let n_scratch = (((hcs2 >> 21) & 0x1F) << 5 | ((hcs2 >> 27) & 0x1F)) as usize;
        if n_scratch > 0 {
            let table = DmaBuf::new((n_scratch * 8).div_ceil(4096)).ok_or("out of memory")?;
            for i in 0..n_scratch {
                let page = DmaBuf::new(1).ok_or("out of memory")?;
                table.write::<u64>(i * 8, page.phys());
                scratch.push(page);
            }
            dcbaa.write::<u64>(0, table.phys());
            scratch.push(table);
        }
        let cmd = Ring::new().ok_or("out of memory")?;
        let evt = DmaBuf::new(1).ok_or("out of memory")?;
        let erst = DmaBuf::new(1).ok_or("out of memory")?;
        erst.write::<u64>(0, evt.phys());
        erst.write::<u32>(8, RING_TRBS as u32);

        wr32(op + OP_CONFIG, max_slots as u32);
        wr64(op + OP_DCBAAP, dcbaa.phys());
        wr64(op + OP_CRCR, cmd.phys() | 1); // RCS = 1
        let ir0 = rt + 0x20;
        wr32(ir0 + 0x08, 1); // ERSTSZ
        wr64(ir0 + 0x18, evt.phys()); // ERDP
        wr64(ir0 + 0x10, erst.phys()); // ERSTBA (last)
        // Interrupts stay disabled (IMAN.IE = 0, USBCMD.INTE = 0): we poll.
        core::mem::forget(erst); // the controller keeps reading the segment table

        let x = Xhci {
            cap,
            op,
            rt,
            db,
            ctx_size: if hcc1 & (1 << 2) != 0 { 64 } else { 32 },
            max_ports,
            dcbaa,
            _scratch: scratch,
            cmd,
            evt,
            evt_deq: 0,
            evt_ccs: true,
            devs: (0..=max_slots as usize).map(|_| None).collect(),
            results: BTreeMap::new(),
            ctrl_buf: DmaBuf::new(1).ok_or("out of memory")?,
        };
        wr32(op + OP_USBCMD, CMD_RUN);
        if !wait_until(500, || rd32(op + OP_USBSTS) & STS_HCH == 0) {
            return Err("controller did not start");
        }
        let ver = rd32(cap) >> 16;
        let name = alloc::format!("xhci {:02x}:{:02x}.{} v{:x}.{:02x}", dev.addr.bus, dev.addr.dev, dev.addr.func, ver >> 8, ver & 0xFF);
        info!("{name}: {max_ports} ports, {max_slots} slots, {}-byte contexts, {n_scratch} scratchpad page(s)", x.ctx_size);
        Ok(Arc::new(Controller { inner: crate::sync::SpinLock::new(x), control_lock: crate::sync::Mutex::new(()), name }))
    }

    // ---- completion handling -------------------------------------------------------------

    /// Take the completion of the TRB at `phys`, if it has arrived.
    pub fn take_result(&self, phys: u64) -> Option<Completion> {
        let mut x = self.inner.lock();
        x.poll();
        x.results.remove(&phys)
    }

    fn wait(&self, phys: u64, ms: u64) -> Result<Completion, UsbError> {
        let end = crate::time::uptime_ms() + ms;
        loop {
            if let Some(c) = self.take_result(phys) {
                return Ok(c);
            }
            if crate::time::uptime_ms() > end {
                return Err(UsbError::Timeout);
            }
            crate::sched::yield_now();
        }
    }

    // ---- commands --------------------------------------------------------------------------

    fn command(&self, ty: u32, param: u64, extra: u32) -> Result<Completion, UsbError> {
        let phys = {
            let mut x = self.inner.lock();
            let p = x.cmd.push(param, 0, (ty << 10) | extra);
            x.ring_doorbell(0, 0);
            p
        };
        let c = self.wait(phys, 2000)?;
        if c.code != CC_SUCCESS {
            return Err(UsbError::Failed(c.code));
        }
        Ok(c)
    }

    // ---- transfers ---------------------------------------------------------------------------

    /// Queue one Normal TRB on endpoint `dci` of `slot` and ring its doorbell. Returns the TRB address.
    pub fn queue(&self, slot: u8, dci: u8, buf_phys: u64, len: u32, isp: bool) -> Result<u64, UsbError> {
        let mut x = self.inner.lock();
        let dev = x.devs[slot as usize].as_mut().ok_or(UsbError::NoDevice)?;
        let ring = dev.rings[dci as usize].as_mut().ok_or(UsbError::NoDevice)?;
        let phys = ring.push(buf_phys, len, (TRB_NORMAL << 10) | TRB_IOC | if isp { TRB_ISP } else { 0 });
        x.ring_doorbell(slot, dci as u32);
        Ok(phys)
    }

    /// Queue a bulk/interrupt transfer and wait for it.
    pub fn transfer(&self, slot: u8, dci: u8, buf_phys: u64, len: u32, ms: u64) -> Result<Completion, UsbError> {
        let t = self.queue(slot, dci, buf_phys, len, false)?;
        self.wait(t, ms)
    }

    /// After a stall or error: reset the endpoint and point its ring at the next free TRB.
    pub fn recover_endpoint(&self, slot: u8, dci: u8) -> Result<(), UsbError> {
        self.command(CMD_RESET_ENDPOINT, 0, ((slot as u32) << 24) | ((dci as u32) << 16))?;
        let (pos, cycle) = {
            let mut x = self.inner.lock();
            let dev = x.devs[slot as usize].as_mut().ok_or(UsbError::NoDevice)?;
            dev.rings[dci as usize].as_ref().ok_or(UsbError::NoDevice)?.position()
        };
        self.command(CMD_SET_TR_DEQUEUE, pos | cycle as u64, ((slot as u32) << 24) | ((dci as u32) << 16))?;
        Ok(())
    }

    /// Control transfer on endpoint 0. `data_in`: `Some(len)` reads `len` bytes, `None` has no data
    /// stage (OUT data stages are not needed yet).
    pub fn control(&self, slot: u8, setup: [u8; 8], data_in: Option<usize>) -> Result<Vec<u8>, UsbError> {
        let _serial = self.control_lock.lock();
        let (status_trb, buf_phys) = {
            let mut x = self.inner.lock();
            let buf_phys = x.ctrl_buf.phys();
            let dev = x.devs[slot as usize].as_mut().ok_or(UsbError::NoDevice)?;
            let ring = dev.rings[1].as_mut().ok_or(UsbError::NoDevice)?;
            let trt = if data_in.is_some() { 3 } else { 0 };
            ring.push(u64::from_le_bytes(setup), 8, (TRB_SETUP << 10) | TRB_IDT | (trt << 16));
            if let Some(len) = data_in {
                ring.push(buf_phys, len as u32, (TRB_DATA << 10) | TRB_DIR_IN);
            }
            let status_dir = if data_in.is_some() { 0 } else { TRB_DIR_IN };
            let t = ring.push(0, 0, (TRB_STATUS << 10) | TRB_IOC | status_dir);
            x.ring_doorbell(slot, 1);
            (t, buf_phys)
        };
        let _ = buf_phys;
        let c = self.wait(status_trb, 2000)?;
        if !c.ok() {
            return Err(UsbError::Failed(c.code));
        }
        Ok(match data_in {
            Some(len) => self.inner.lock().ctrl_buf.bytes(0, len),
            None => Vec::new(),
        })
    }

    fn get_descriptor(&self, slot: u8, ty: u8, len: usize) -> Result<Vec<u8>, UsbError> {
        let mut s = [0x80, 6, 0, ty, 0, 0, 0, 0];
        s[6..8].copy_from_slice(&(len as u16).to_le_bytes());
        self.control(slot, s, Some(len))
    }

    /// Class request / standard request without a data stage.
    pub fn control_nodata(&self, slot: u8, request_type: u8, request: u8, value: u16, index: u16) -> Result<(), UsbError> {
        let mut s = [request_type, request, 0, 0, 0, 0, 0, 0];
        s[2..4].copy_from_slice(&value.to_le_bytes());
        s[4..6].copy_from_slice(&index.to_le_bytes());
        self.control(slot, s, None).map(|_| ())
    }

    // ---- enumeration -------------------------------------------------------------------------

    fn portsc(&self, port: u8) -> u64 {
        let x = self.inner.lock();
        x.op(OP_PORTSC + 0x10 * (port as u64 - 1))
    }

    fn reset_port(&self, port: u8) -> Option<u32> {
        let reg = self.portsc(port);
        let v = rd32(reg);
        wr32(reg, (v & !PORT_RW1C) | PORT_PR);
        if !wait_until(600, || rd32(reg) & PORT_PRC != 0) {
            return None;
        }
        let v = rd32(reg);
        wr32(reg, (v & !PORT_RW1C) | (v & PORT_RW1C & !PORT_PED)); // acknowledge change bits
        let v = rd32(reg);
        (v & PORT_PED != 0).then_some(v)
    }

    /// Find connected root-port devices, address them and read their descriptors.
    pub fn enumerate(self: &Arc<Self>) -> Vec<Enumerated> {
        let max_ports = self.inner.lock().max_ports;
        let mut found = Vec::new();
        let mut done = alloc::vec![false; max_ports as usize + 1];
        // Link training can take a while, so look twice.
        for pass in 0..2 {
            crate::sched::sleep_ms(if pass == 0 { 300 } else { 700 });
            for port in 1..=max_ports {
                if done[port as usize] {
                    continue;
                }
                let reg = self.portsc(port);
                let v = rd32(reg);
                if v & PORT_CCS == 0 {
                    continue;
                }
                if v & PORT_PP == 0 {
                    wr32(reg, (v & !PORT_RW1C) | PORT_PP);
                    crate::sched::sleep_ms(30);
                }
                done[port as usize] = true;
                let v = if rd32(reg) & PORT_PED != 0 { rd32(reg) } else { match self.reset_port(port) {
                    Some(v) => v,
                    None => {
                        warn!("{}: port {port}: reset failed", self.name);
                        continue;
                    }
                } };
                let speed = ((v >> 10) & 0xF) as u8;
                match self.setup_device(port, speed) {
                    Ok(d) => found.push(d),
                    Err(e) => warn!("{}: port {port}: device setup failed: {e:?}", self.name),
                }
            }
        }
        found
    }

    fn setup_device(&self, port: u8, speed: u8) -> Result<Enumerated, UsbError> {
        let slot = self.command(CMD_ENABLE_SLOT, 0, 0)?.slot;
        if slot == 0 {
            return Err(UsbError::Protocol);
        }
        // Initial EP0 max packet size by speed (1 full, 2 low, 3 high, 4+ super); full speed is
        // corrected below once the device has told us.
        let mps0: u16 = match speed {
            1 | 2 => 8,
            3 => 64,
            _ => 512,
        };
        let in_phys = {
            let mut x = self.inner.lock();
            let cs = x.ctx_size;
            let out_ctx = DmaBuf::new(1).ok_or(UsbError::NoMem)?;
            let in_ctx = DmaBuf::new(1).ok_or(UsbError::NoMem)?;
            let ring = Ring::new().ok_or(UsbError::NoMem)?;
            in_ctx.write::<u32>(4, 0b11); // add slot + EP0 contexts
            in_ctx.write::<u32>(cs, ((speed as u32) << 20) | (1 << 27)); // speed, 1 context entry
            in_ctx.write::<u32>(cs + 4, (port as u32) << 16); // root hub port number
            let ep0 = 2 * cs;
            in_ctx.write::<u32>(ep0 + 4, (3 << 1) | (4 << 3) | ((mps0 as u32) << 16)); // CErr 3, control, mps
            in_ctx.write::<u64>(ep0 + 8, ring.phys() | 1);
            in_ctx.write::<u32>(ep0 + 16, 8);
            x.dcbaa.write::<u64>(slot as usize * 8, out_ctx.phys());
            let in_phys = in_ctx.phys();
            let mut rings: [Option<Ring>; 32] = core::array::from_fn(|_| None);
            rings[1] = Some(ring);
            x.devs[slot as usize] = Some(Device { out_ctx, in_ctx, rings });
            in_phys
        };
        self.command(CMD_ADDRESS_DEVICE, in_phys, (slot as u32) << 24)?;
        crate::sched::sleep_ms(10); // address recovery time

        if speed <= 2 {
            let d = self.get_descriptor(slot, 1, 8)?;
            let mps = d[7] as u16;
            if mps >= 8 && mps != mps0 {
                let in_phys = {
                    let x = self.inner.lock();
                    let cs = x.ctx_size;
                    let dev = x.devs[slot as usize].as_ref().ok_or(UsbError::NoDevice)?;
                    dev.in_ctx.zero();
                    dev.in_ctx.write::<u32>(4, 1 << 1); // evaluate EP0 only
                    for i in 0..8 {
                        let v: u32 = dev.out_ctx.read(cs + i * 4);
                        dev.in_ctx.write::<u32>(2 * cs + i * 4, v);
                    }
                    let dw1: u32 = dev.in_ctx.read(2 * cs + 4);
                    dev.in_ctx.write::<u32>(2 * cs + 4, (dw1 & 0xFFFF) | ((mps as u32) << 16));
                    dev.in_ctx.phys()
                };
                self.command(CMD_EVALUATE_CONTEXT, in_phys, (slot as u32) << 24)?;
            }
        }
        let dd = self.get_descriptor(slot, 1, 18)?;
        let hdr = self.get_descriptor(slot, 2, 9)?;
        let total = usb::descriptors::total_length(&hdr).ok_or(UsbError::Protocol)?.clamp(9, 4096);
        let full = self.get_descriptor(slot, 2, total)?;
        let config = usb::descriptors::parse_config(&full).ok_or(UsbError::Protocol)?;
        Ok(Enumerated { slot, port, speed, class: dd[4], config })
    }

    /// SET_CONFIGURATION, then add the given endpoints to the device (Configure Endpoint command).
    pub fn configure(&self, slot: u8, config_value: u8, specs: &[EpSpec]) -> Result<(), UsbError> {
        self.control_nodata(slot, 0x00, 9, config_value as u16, 0)?;
        let in_phys = {
            let mut x = self.inner.lock();
            let cs = x.ctx_size;
            let dev = x.devs[slot as usize].as_mut().ok_or(UsbError::NoDevice)?;
            dev.in_ctx.zero();
            let max_dci = specs.iter().map(|s| s.dci).max().unwrap_or(1).max(1) as u32;
            let add = specs.iter().fold(1u32, |a, s| a | (1 << s.dci));
            dev.in_ctx.write::<u32>(4, add);
            for i in 0..8 {
                let v: u32 = dev.out_ctx.read(i * 4);
                dev.in_ctx.write::<u32>(cs + i * 4, v);
            }
            let dw0: u32 = dev.in_ctx.read(cs);
            dev.in_ctx.write::<u32>(cs, (dw0 & !(0x1F << 27)) | (max_dci << 27));
            for s in specs {
                let ring = Ring::new().ok_or(UsbError::NoMem)?;
                let off = (s.dci as usize + 1) * cs;
                dev.in_ctx.write::<u32>(off, (s.interval as u32) << 16);
                dev.in_ctx.write::<u32>(off + 4, (3 << 1) | ((s.ep_type as u32) << 3) | ((s.max_burst as u32) << 8) | ((s.mps as u32) << 16));
                dev.in_ctx.write::<u64>(off + 8, ring.phys() | 1);
                let esit = s.mps as u32 * (s.max_burst as u32 + 1);
                dev.in_ctx.write::<u32>(off + 16, s.mps as u32 | if s.ep_type == 7 || s.ep_type == 3 { esit << 16 } else { 0 });
                dev.rings[s.dci as usize] = Some(ring);
            }
            dev.in_ctx.phys()
        };
        self.command(CMD_CONFIGURE_ENDPOINT, in_phys, (slot as u32) << 24).map(|_| ())
    }
}
