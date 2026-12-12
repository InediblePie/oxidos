//! Intel gigabit Ethernet of the e1000e family, polled, legacy descriptors, one queue each way.
//!
//! Two kinds of part share the data path:
//! - the discrete 82574L (QEMU's `e1000e`), and
//! - the PCH-integrated I217/I218/I219 MACs of Intel laptops (the Latitude 7490 has an I219),
//!   whose PHY is a separate chip reached over MDIO and shared with the management engine (ME).
//!
//! The register names and the PCH quirks follow Intel's datasheets and Linux's `e1000e` driver.
//! On PCH parts the MAC and the PHY are reset together (unless the ME forbids it), as the
//! interface between them can otherwise be left unable to transmit, and some workarounds run
//! each time the link comes up. Not handled: a PHY left in SMBus mode (reported at boot), the
//! NVM's extra PHY configuration, interrupts, checksum offload, jumbo frames, energy-efficient
//! Ethernet. `nophyreset` on the kernel command line keeps the firmware's PHY state.
//!
//! A PHY reset leaves a PCH PHY with "low-power link up" set, which negotiates the lowest common
//! speed. The gigabit setup ([`E1000e::enable_gigabit`] and part of `link_up`) undoes that; it is
//! tried first and given up if it does not carry traffic (`crates/linkguard`, `net/mod.rs`),
//! which leaves the 100 Mbit/s setup that is known to work. `nogigabit` skips the attempt.

use super::{LinkState, Nic};
use crate::dma::DmaBuf;
use crate::pci;
use core::sync::atomic::{Ordering, fence};

const CTRL: u32 = 0x0000;
const STATUS: u32 = 0x0008;
const CTRL_EXT: u32 = 0x0018;
/// Packet buffer allocation: how many KiB of the on-chip buffer receive gets (transmit the rest).
const PBA: u32 = 0x1000;
const TDFH: u32 = 0x3410;
const TDFT: u32 = 0x3418;
const FEXTNVM6: u32 = 0x0010;
const FEXTNVM4: u32 = 0x0024;
const FEXTNVM: u32 = 0x0028;
/// What the platform wants of the PHY: gigabit off, low-power link up.
const PHY_CTRL: u32 = 0x0F10;
const MDIC: u32 = 0x0020;
/// The register window onto the MAC-to-PHY interconnect ("Kumeran").
const KMRNCTRLSTA: u32 = 0x0034;
const ICR: u32 = 0x00C0;
/// Interrupt throttling: the least time between two interrupts, in units of 256 ns.
const ITR: u32 = 0x00C4;
const IMS: u32 = 0x00D0;
const IMC: u32 = 0x00D8;
const RCTL: u32 = 0x0100;
const TCTL: u32 = 0x0400;
const TIPG: u32 = 0x0410;
const EXTCNF_CTRL: u32 = 0x0F00;
const IOSFPC: u32 = 0x0F28;
const RDBAL: u32 = 0x2800;
const RDBAH: u32 = 0x2804;
const RDLEN: u32 = 0x2808;
const RDH: u32 = 0x2810;
const RDT: u32 = 0x2818;
const RDTR: u32 = 0x2820;
const RXDCTL: u32 = 0x2828;
const RADV: u32 = 0x282C;
const KABGTXD: u32 = 0x3004;
const TDBAL: u32 = 0x3800;
const TDBAH: u32 = 0x3804;
const TDLEN: u32 = 0x3808;
const TDH: u32 = 0x3810;
const TDT: u32 = 0x3818;
const TXDCTL0: u32 = 0x3828;
const TARC0: u32 = 0x3840;
const TXDCTL1: u32 = 0x3928;
const TARC1: u32 = 0x3940;
/// Statistics counters (all cleared by reading): see [`COUNTERS`].
const CRCERRS: u32 = 0x4000;
const MPC: u32 = 0x4010;
const GPRC: u32 = 0x4074;
const BPRC: u32 = 0x4078;
const GPTC: u32 = 0x4080;
const BPTC: u32 = 0x40F4;
const COUNTERS: [u32; 6] = [GPTC, BPTC, GPRC, BPRC, CRCERRS, MPC];
const RXCSUM: u32 = 0x5000;
const RFCTL: u32 = 0x5008;
const MTA: u32 = 0x5200;
const RAL0: u32 = 0x5400;
const RAH0: u32 = 0x5404;
/// Software semaphore on the 82574; the same offset is `H2ME` (driver -> ME messages) on PCH.
const H2ME: u32 = 0x5B50;
const FWSM: u32 = 0x5B54;
const FEXTNVM11: u32 = 0x5BBC;

const CTRL_GIO_MASTER_DISABLE: u32 = 1 << 2;
const CTRL_SLU: u32 = 1 << 6;
const CTRL_FRCSPD: u32 = 1 << 11;
const CTRL_FRCDPX: u32 = 1 << 12;
const CTRL_RST: u32 = 1 << 26;
const CTRL_PHY_RST: u32 = 1 << 31;
const STATUS_FD: u32 = 1 << 0;
const STATUS_LU: u32 = 1 << 1;
const STATUS_LAN_INIT_DONE: u32 = 1 << 9;
const STATUS_PHYRA: u32 = 1 << 10;
const STATUS_GIO_MASTER_ENABLE: u32 = 1 << 19;
const CTRL_EXT_RO_DIS: u32 = 1 << 17;
const CTRL_EXT_BIT22: u32 = 1 << 22;
const CTRL_EXT_PHYPDEN: u32 = 1 << 20;
const CTRL_EXT_DRV_LOAD: u32 = 1 << 28;
const RCTL_EN: u32 = 1 << 1;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const TCTL_RTLC: u32 = 1 << 24;
const TCTL_MULR: u32 = 1 << 28;
/// Transmit descriptor control: prefetch threshold 31, write every descriptor back (threshold 1),
/// thresholds counted in descriptors, and bit 22, which PCH parts want set.
const TXDCTL_VALUE: u32 = 0x1F | 1 << 16 | 1 << 22 | 1 << 24;
const EXTCNF_SWFLAG: u32 = 1 << 5;
/// Set when the ME allows a PHY reset.
const FWSM_RSPCIPHY: u32 = 1 << 6;
const FWSM_FW_VALID: u32 = 1 << 15;
const FEXTNVM6_REQ_PLL_CLK: u32 = 1 << 8;
const KABGTXD_BGSQLBIAS: u32 = 0x0005_0000;
const KMRN_READ: u32 = 1 << 21;
const KMRN_K1_CONFIG: u32 = 0x07;
const KMRN_K1_ENABLE: u16 = 1 << 1;
const FWSM_ULP_CFG_DONE: u32 = 1 << 10;
const FWSM_PCIM2PCI: u32 = 1 << 24;
const H2ME_ULP: u32 = 1 << 11;
const H2ME_ENFORCE: u32 = 1 << 12;
const RFCTL_NFSW_DIS: u32 = 1 << 6;
const RFCTL_NFSR_DIS: u32 = 1 << 7;
const RFCTL_EXSTEN: u32 = 1 << 15;

const MDIC_WRITE: u32 = 1 << 26;
const MDIC_READ: u32 = 2 << 26;
const MDIC_READY: u32 = 1 << 28;
const MDIC_ERROR: u32 = 1 << 30;
const PHY_BMCR: u32 = 0;
const PHY_ID1: u32 = 2;
const PHY_ID2: u32 = 3;
const PHY_BMSR: u32 = 1;
const PHY_ADVERTISE: u32 = 4;
const PHY_PARTNER: u32 = 5;
const PHY_GB_CONTROL: u32 = 9;
const PHY_GB_STATUS: u32 = 10;
const GB_ADVERTISE_FULL: u16 = 1 << 9;
/// Access to the PHY's extended ("EMI") registers.
const PHY_EMI_ADDR: u32 = 0x10;
const PHY_EMI_DATA: u32 = 0x11;
const EMI_I217_RX_CONFIG: u16 = 0xB20C;
/// Bits of the PHY's OEM register (page 768, register 25).
const OEM_LPLU: u16 = 1 << 2;
const OEM_GBE_DIS: u16 = 1 << 6;
const OEM_RESTART_AN: u16 = 1 << 10;
const PHY_CTRL_GBE_DISABLE: u32 = 1 << 6;
const FEXTNVM_SW_CONFIG: u32 = 1 << 27;
/// Page-select register of the PCH PHYs, used for registers above 15 of pages 768 and up.
const PHY_PAGE_SELECT: u32 = 31;
const BMCR_ANRESTART: u16 = 1 << 9;
const BMCR_ISOLATE: u16 = 1 << 10;
const BMCR_PDOWN: u16 = 1 << 11;
const BMCR_ANENABLE: u16 = 1 << 12;

const RX_STATUS_DD: u8 = 1 << 0;
const RX_STATUS_EOP: u8 = 1 << 1;
const TX_STATUS_DD: u8 = 1 << 0;
const TX_CMD_EOP: u8 = 1 << 0;
const TX_CMD_IFCS: u8 = 1 << 1;
const TX_CMD_RS: u8 = 1 << 3;

/// Config-space word telling that the descriptor rings need flushing before a reset (I219).
const PCICFG_DESC_RING_STATUS: u16 = 0xE4;
const FLUSH_DESC_REQUIRED: u16 = 1 << 8;

const BAR_LEN: u64 = 0x2_0000;
/// Ring lengths: the descriptor bytes (`n * 16`) must be a multiple of 128.
const RX_DESCS: usize = 256;
const TX_DESCS: usize = 32;
const BUF: usize = 2048;
/// At most 8000 interrupts a second.
const ITR_VALUE: u32 = 125_000 / 256;
/// What interrupts: link change, receive ring running low, overrun, and frames received.
const IRQ_CAUSES: u32 = 1 << 2 | 1 << 4 | 1 << 6 | 1 << 7;
/// A transmit queue that has not moved for this long is stuck.
const STALL_MS: u64 = 5000;

/// MAC registers that `/dev/netctl` may write: none of them can point the card's DMA anywhere.
const WRITABLE: [u32; 9] = [CTRL, CTRL_EXT, FEXTNVM, FEXTNVM4, FEXTNVM6, PHY_CTRL, TIPG, FEXTNVM11, KMRNCTRLSTA];

/// Which generation a device id belongs to; later ones need more care.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 82574L: a self-contained PCIe controller.
    Discrete,
    /// PCH LPT (I217/I218).
    Lpt,
    /// PCH SPT and Kaby Lake (I219): descriptor-ring flush and multi-queue quirks.
    Spt,
    /// PCH CNP and later (I219).
    Cnp,
}

fn identify(device: u16) -> Option<(Kind, &'static str)> {
    Some(match device {
        0x10D3 => (Kind::Discrete, "82574L"),
        0x153A => (Kind::Lpt, "I217-LM"),
        0x153B => (Kind::Lpt, "I217-V"),
        0x155A | 0x15A0 | 0x15A2 => (Kind::Lpt, "I218-LM"),
        0x1559 | 0x15A1 | 0x15A3 => (Kind::Lpt, "I218-V"),
        0x156F | 0x15B7 | 0x15B9 | 0x15D7 | 0x15E3 => (Kind::Spt, "I219-LM"),
        0x1570 | 0x15B8 | 0x15D8 | 0x15D6 => (Kind::Spt, "I219-V"),
        0x15BB | 0x15BD | 0x15DF | 0x15E1 | 0x0D4C | 0x0D4E | 0x0D53 => (Kind::Cnp, "I219-LM"),
        0x15BC | 0x15BE | 0x15E0 | 0x15E2 | 0x0D4D | 0x0D4F | 0x0D55 => (Kind::Cnp, "I219-V"),
        _ => return None,
    })
}

/// Which bring-up steps to apply. Normally all of them; the transmit diagnosis tries subsets,
/// for machines (so far: real PCH ones) where frames do not leave with the full set.
#[derive(Clone, Copy)]
struct Recipe {
    name: &'static str,
    phy_reset: bool,
    /// PCH hardware bits, packet buffer allocation, transmit bias.
    pch_setup: bool,
    txdctl: bool,
    link_fixes: bool,
}

const RECIPES: [Recipe; 4] = [
    Recipe { name: "full", phy_reset: true, pch_setup: true, txdctl: true, link_fixes: true },
    Recipe { name: "keep-phy", phy_reset: false, pch_setup: true, txdctl: true, link_fixes: true },
    Recipe { name: "minimal", phy_reset: false, pch_setup: false, txdctl: false, link_fixes: false },
    Recipe { name: "phy-only", phy_reset: true, pch_setup: false, txdctl: false, link_fixes: false },
];

pub struct E1000e {
    dev: pci::Device,
    recipe: Recipe,
    regs: u64,
    kind: Kind,
    name: &'static str,
    device: u16,
    mac: [u8; 6],
    /// PHY address and 32-bit identifier, if it answered over MDIO.
    phy: Option<(u32, u32)>,
    rx_ring: DmaBuf,
    rx_bufs: DmaBuf,
    tx_ring: DmaBuf,
    tx_bufs: DmaBuf,
    rx_next: usize,
    tx_next: usize,
    /// Set up for gigabit (PCH parts only; see the module comment).
    gigabit: bool,
    /// The PHY's OEM register before the gigabit setup changed it.
    oem_before: Option<u16>,
    /// Where the transmit queue's head was last seen moving, and when.
    stall: (u32, u64),
    /// What was done at reset and link-up, for `/sys/net`.
    phy_was_reset: bool,
    pointer_gap: Option<(u16, u16)>,
    /// Running totals of [`COUNTERS`].
    counted: [u64; COUNTERS.len()],
}

/// Busy-wait. With only the 10 ms tick clock this waits for at least one whole extra tick.
fn delay_us(us: u64) {
    let slack = if crate::time::has_precise_clock() { 0 } else { 10_000_000 };
    let end = crate::time::monotonic_ns() + us * 1000 + slack;
    while crate::time::monotonic_ns() < end {
        core::hint::spin_loop();
    }
}

/// Poll `f` until it is true or `ms` milliseconds passed.
fn wait_ms(ms: u64, mut f: impl FnMut() -> bool) -> bool {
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

/// Put the function into power state D0 if firmware left it asleep.
fn wake_pci(dev: &pci::Device) {
    for (off, id) in dev.capabilities() {
        if id == 0x01 {
            let pmcsr = dev.addr.read32(off + 4);
            if pmcsr & 3 != 0 {
                dev.addr.write32(off + 4, pmcsr & !3);
                delay_us(10_000);
            }
        }
    }
}

/// Initialise the first supported controller.
pub fn probe(devs: &[pci::Device]) -> Option<E1000e> {
    for d in devs.iter().filter(|d| d.vendor == 0x8086 && d.class == 0x02) {
        let Some((kind, name)) = identify(d.device) else { continue };
        match E1000e::init(d, kind, name) {
            Ok(nic) => return Some(nic),
            Err(why) => warn!("e1000e: {name} (8086:{:04x}): {why}", d.device),
        }
    }
    None
}

impl E1000e {
    fn rd(&self, reg: u32) -> u32 {
        // SAFETY: `regs` maps the controller's 128 KiB register BAR; `reg` is an aligned offset in it.
        unsafe { ((self.regs + reg as u64) as *const u32).read_volatile() }
    }

    fn wr(&self, reg: u32, v: u32) {
        // SAFETY: as in `rd`.
        unsafe { ((self.regs + reg as u64) as *mut u32).write_volatile(v) }
    }

    fn set(&self, reg: u32, bits: u32) {
        self.wr(reg, self.rd(reg) | bits);
    }

    fn clear(&self, reg: u32, bits: u32) {
        self.wr(reg, self.rd(reg) & !bits);
    }

    fn flush_writes(&self) {
        let _ = self.rd(STATUS);
    }

    fn is_pch(&self) -> bool {
        self.kind != Kind::Discrete
    }

    fn init(dev: &pci::Device, kind: Kind, name: &'static str) -> Result<E1000e, &'static str> {
        let bar = dev.bar_mem(0).ok_or("no MMIO BAR")?;
        wake_pci(dev);
        dev.enable_mem_and_dma();
        crate::vmm::ensure_mapped(bar, BAR_LEN, crate::vmm::MMIO);
        let dma = |bytes: usize| DmaBuf::new(bytes.div_ceil(4096)).ok_or("out of memory for DMA buffers");
        let mut nic = E1000e {
            dev: *dev,
            recipe: RECIPES[0],
            regs: crate::mem::phys_to_virt(bar),
            kind,
            name,
            device: dev.device,
            mac: [0; 6],
            phy: None,
            rx_ring: dma(RX_DESCS * 16)?,
            rx_bufs: dma(RX_DESCS * BUF)?,
            tx_ring: dma(TX_DESCS * 16)?,
            tx_bufs: dma(TX_DESCS * BUF)?,
            rx_next: 0,
            tx_next: 0,
            counted: [0; COUNTERS.len()],
            gigabit: kind != Kind::Discrete && !crate::boot::has_flag("nogigabit"),
            oem_before: None,
            stall: (0, 0),
            phy_was_reset: false,
            pointer_gap: None,
        };
        if nic.rd(STATUS) == u32::MAX {
            return Err("registers read as all ones (device not responding)");
        }
        // The MAC address firmware programmed, in case a reset does not reload it.
        nic.mac = nic.read_mac().unwrap_or([0; 6]);
        nic.bring_up()?;
        Ok(nic)
    }

    /// Reset the controller and start it, following `self.recipe`.
    fn bring_up(&mut self) -> Result<(), &'static str> {
        self.pointer_gap = None;
        self.wr(IMC, u32::MAX);
        if matches!(self.kind, Kind::Spt | Kind::Cnp) {
            self.flush_stale_rings();
        }
        self.reset();
        if self.is_pch() {
            self.leave_ultra_low_power();
        }
        self.mac = self.read_mac().or(Some(self.mac).filter(|m| *m != [0; 6])).ok_or("no valid MAC address")?;
        self.write_mac();
        // Tell the management engine that a driver owns the interface.
        self.set(CTRL_EXT, CTRL_EXT_DRV_LOAD);
        if self.recipe.pch_setup && self.is_pch() {
            self.set_hardware_bits();
            self.wr(PBA, 26);
        }
        self.setup_rx();
        self.setup_tx();
        if self.gigabit && self.is_pch() {
            self.enable_gigabit();
        } else if !self.phy_was_reset {
            self.restore_oem();
        }
        self.start_link();
        Ok(())
    }

    /// Read or write PHY register `reg` of page `page`: page 0 (the standard registers and the
    /// first page of extended ones) or 768 and up. The caller holds the semaphore.
    fn phy_reg(&self, page: u16, reg: u32, write: Option<u16>) -> Option<u16> {
        // The standard registers answer at the PHY's own address, the pages from 768 up at 1,
        // which is also where the page is selected (768 itself as page 0).
        let own = self.phy.map_or(if self.is_pch() { 2 } else { 1 }, |p| p.0);
        let addr = if page >= 768 { 1 } else { own };
        if self.is_pch() && reg > 15 {
            let select = if page == 768 { 0 } else { page };
            self.mdio(1, PHY_PAGE_SELECT, Some(select << 5))?;
        }
        self.mdio(addr, reg, write)
    }

    /// Undo what the PHY reset left behind that keeps the link at 100: Linux's
    /// `e1000_oem_bits_config_ich8lan`, plus clearing low-power link up as it does at start.
    fn enable_gigabit(&mut self) {
        if !self.acquire_phy() {
            super::note("gigabit: the PHY semaphore is busy, nothing changed".into());
            return;
        }
        let (fextnvm, phy_ctrl) = (self.rd(FEXTNVM), self.rd(PHY_CTRL));
        let advertised = self.phy_reg(0, PHY_GB_CONTROL, None);
        if let Some(v) = advertised {
            self.phy_reg(0, PHY_GB_CONTROL, Some(v | GB_ADVERTISE_FULL));
        }
        let old = self.phy_reg(768, 25, None);
        self.oem_before = self.oem_before.or(old);
        let new = old.map(|old| {
            let mut new = old & !(OEM_GBE_DIS | OEM_LPLU);
            if phy_ctrl & PHY_CTRL_GBE_DISABLE != 0 {
                new |= OEM_GBE_DIS;
            }
            self.phy_reg(768, 25, Some(new | OEM_RESTART_AN));
            new
        });
        self.release_phy();
        super::note(alloc::format!(
            "gigabit: oem {old:x?} -> {new:x?} fextnvm {fextnvm:#x}{} phy_ctrl {phy_ctrl:#x} gbcr was {advertised:x?}",
            if fextnvm & FEXTNVM_SW_CONFIG == 0 { " (no sw config)" } else { "" },
        ));
    }

    /// Without a PHY reset, going back from the gigabit setup has to be done by hand.
    fn restore_oem(&mut self) {
        if let Some(old) = self.oem_before.filter(|_| self.acquire_phy()) {
            self.phy_reg(768, 25, Some(old | OEM_RESTART_AN));
            self.release_phy();
        }
    }

    /// The rest of Linux's link-up settings for a PCH PHY; the caller holds the semaphore.
    fn gigabit_link_up(&self, mbps: u32) {
        if self.phy_reg(0, PHY_EMI_ADDR, Some(EMI_I217_RX_CONFIG)).is_some() {
            self.phy_reg(0, PHY_EMI_DATA, Some(1));
        }
        if let Some(v) = self.phy_reg(772, 28, None) {
            self.phy_reg(772, 28, Some((v & !0x07FF) | if mbps == 1000 { 0x0FA } else { 0x3E8 }));
        }
        if mbps == 1000 {
            // Let the interconnect ask for its clock when it leaves power saving.
            if let Some(v) = self.phy_reg(770, 17, None) {
                self.phy_reg(770, 17, Some(v | 1 << 9));
            }
        }
        self.set(FEXTNVM4, 0x7); // beacon duration 8 us
    }

    /// The PHY's view of the link, for bug reports.
    fn phy_state(&self) -> alloc::string::String {
        if self.phy.is_none() || !self.acquire_phy() {
            return "unavailable".into();
        }
        let r = |page, reg| self.phy_reg(page, reg, None).map_or_else(|| "?".into(), |v| alloc::format!("{v:x}"));
        let mut text = alloc::format!(
            "bmcr {} bmsr {} adv {} partner {} gbcr {} gbsr {}",
            r(0, PHY_BMCR),
            r(0, PHY_BMSR),
            r(0, PHY_ADVERTISE),
            r(0, PHY_PARTNER),
            r(0, PHY_GB_CONTROL),
            r(0, PHY_GB_STATUS),
        );
        if self.is_pch() {
            text.push_str(&alloc::format!(" oem {} fextnvm {:x} phy_ctrl {:x}", r(768, 25), self.rd(FEXTNVM), self.rd(PHY_CTRL)));
        }
        self.release_phy();
        text
    }

    fn read_mac(&self) -> Option<[u8; 6]> {
        let (lo, hi) = (self.rd(RAL0), self.rd(RAH0));
        let l = lo.to_le_bytes();
        let h = hi.to_le_bytes();
        let mac = [l[0], l[1], l[2], l[3], h[0], h[1]];
        // Not all zero, not a multicast or broadcast address.
        (mac != [0; 6] && mac[0] & 1 == 0).then_some(mac)
    }

    fn write_mac(&self) {
        let m = self.mac;
        self.wr(RAL0, u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
        self.wr(RAH0, u16::from_le_bytes([m[4], m[5]]) as u32 | 1 << 31);
    }

    /// I219: firmware (a UEFI network driver) can leave descriptor rings that hang the PCI unit at
    /// reset. If the device says so, run one dummy descriptor through them first.
    fn flush_stale_rings(&mut self) {
        let dev = self.dev;
        self.set(FEXTNVM11, 1 << 13);
        let stuck = || dev.addr.read16(PCICFG_DESC_RING_STATUS) & FLUSH_DESC_REQUIRED != 0;
        if !stuck() || self.rd(TDLEN) == 0 {
            return;
        }
        info!("e1000e: flushing descriptor rings left by the firmware");
        self.program_tx_ring();
        self.set(TCTL, TCTL_EN);
        self.tx_ring.write::<u64>(0, self.tx_ring.phys());
        self.tx_ring.write::<u16>(8, 512);
        self.tx_ring.write::<u8>(11, TX_CMD_IFCS);
        fence(Ordering::SeqCst);
        self.wr(TDT, 1);
        delay_us(250);
        if stuck() {
            let rctl = self.rd(RCTL);
            self.wr(RCTL, rctl & !RCTL_EN);
            self.flush_writes();
            delay_us(150);
            // Prefetch threshold 31, host threshold 1, counted in descriptors.
            self.wr(RXDCTL, (self.rd(RXDCTL) & 0xFFFF_C000) | 0x1F | 1 << 8 | 1 << 24);
            self.wr(RCTL, rctl | RCTL_EN);
            self.flush_writes();
            delay_us(150);
            self.wr(RCTL, rctl & !RCTL_EN);
        }
    }

    /// Reset the MAC, and on PCH parts the PHY with it (see the module comment).
    fn reset(&mut self) {
        self.set(CTRL, CTRL_GIO_MASTER_DISABLE);
        if !wait_ms(100, || self.rd(STATUS) & STATUS_GIO_MASTER_ENABLE == 0) {
            warn!("e1000e: DMA requests still pending before reset");
        }
        self.wr(IMC, u32::MAX);
        self.wr(RCTL, 0);
        self.wr(TCTL, TCTL_PSP);
        self.flush_writes();
        delay_us(10_000);
        self.phy_was_reset = false;
        let phy_too = self.is_pch() && self.recipe.phy_reset && !crate::boot::has_flag("nophyreset") && wait_ms(300, || self.rd(FWSM) & FWSM_RSPCIPHY != 0);
        if self.is_pch() && self.recipe.phy_reset && !phy_too {
            warn!("e1000e: resetting without the PHY (forbidden by the management engine, or nophyreset)");
        }
        let owned = self.is_pch() && self.acquire_phy();
        self.set(CTRL, CTRL_RST | if phy_too { CTRL_PHY_RST } else { 0 });
        // No register access while the reset runs.
        delay_us(20_000);
        if owned {
            self.release_phy();
        }
        if phy_too {
            self.finish_phy_reset();
        }
        self.wr(IMC, u32::MAX);
        let _ = self.rd(ICR);
        if self.is_pch() && self.recipe.pch_setup {
            self.set(KABGTXD, KABGTXD_BGSQLBIAS);
        }
    }

    /// Wait for the hardware to reload the PHY's configuration after a reset.
    fn finish_phy_reset(&mut self) {
        if !wait_ms(500, || self.rd(STATUS) & STATUS_LAN_INIT_DONE != 0) {
            warn!("e1000e: the PHY did not report that it finished configuring");
        }
        self.clear(STATUS, STATUS_LAN_INIT_DONE);
        self.clear(STATUS, STATUS_PHYRA);
        delay_us(10_000);
        // The PHY must not stay in its "wake the host" mode.
        if self.acquire_phy() {
            if let Some(v) = self.phy_paged(769, 17, None) {
                self.phy_paged(769, 17, Some(v & !(1 << 4)));
            }
            self.release_phy();
        }
        self.phy_was_reset = true;
    }

    /// Read or write register `reg` (above 15) of PHY page `page` (769 or higher); the caller
    /// holds the PHY semaphore.
    fn phy_paged(&self, page: u16, reg: u32, write: Option<u16>) -> Option<u16> {
        self.mdio(1, PHY_PAGE_SELECT, Some(page << 5))?;
        self.mdio(1, reg, write)
    }

    /// Read or write a register of the MAC-to-PHY interconnect; the caller holds the semaphore.
    fn kmrn(&self, reg: u32, write: Option<u16>) -> u16 {
        let command = reg << 16 | write.map_or(KMRN_READ, |v| v as u32);
        self.wr(KMRNCTRLSTA, command);
        self.flush_writes();
        delay_us(2);
        self.rd(KMRNCTRLSTA) as u16
    }

    /// If the ME put the PHY into ultra-low-power mode (e.g. no cable at power-on), ask it to undo that.
    fn leave_ultra_low_power(&self) {
        if self.rd(FWSM) & FWSM_FW_VALID == 0 {
            return;
        }
        self.wr(H2ME, (self.rd(H2ME) & !H2ME_ULP) | H2ME_ENFORCE);
        if !wait_ms(500, || self.rd(FWSM) & FWSM_ULP_CFG_DONE == 0) {
            warn!("e1000e: the management engine did not leave ultra-low-power mode");
        }
        self.clear(H2ME, H2ME_ENFORCE);
    }

    fn set_hardware_bits(&self) {
        self.set(CTRL_EXT, CTRL_EXT_BIT22 | CTRL_EXT_PHYPDEN | CTRL_EXT_RO_DIS);
        self.set(TARC0, 1 << 23 | 1 << 24 | 1 << 26 | 1 << 27);
        if self.rd(TCTL) & TCTL_MULR != 0 {
            self.clear(TARC1, 1 << 28);
        } else {
            self.set(TARC1, 1 << 28);
        }
        self.set(TARC1, 1 << 24 | 1 << 26 | 1 << 30);
        self.set(RFCTL, RFCTL_NFSW_DIS | RFCTL_NFSR_DIS);
        if self.kind == Kind::Spt {
            self.set(IOSFPC, 1 << 16);
            self.wr(TARC0, (self.rd(TARC0) & !(3 << 28)) | 2 << 28);
        }
    }

    fn setup_rx(&mut self) {
        for i in 0..RX_DESCS {
            self.rx_ring.write::<u64>(i * 16, self.rx_bufs.phys() + (i * BUF) as u64);
            self.rx_ring.write::<u64>(i * 16 + 8, 0);
        }
        fence(Ordering::SeqCst);
        // PCH parts have a 32-entry multicast table, the 82574 128 entries. Empty: no multicast.
        for i in 0..if self.is_pch() { 32 } else { 128 } {
            self.wr(MTA + i * 4, 0);
        }
        self.clear(RFCTL, RFCTL_EXSTEN); // legacy descriptor write-back format
        self.wr(RXCSUM, 0);
        self.wr(RDTR, 0);
        self.wr(RADV, 0);
        self.wr(ITR, ITR_VALUE);
        self.wr(RDBAL, self.rx_ring.phys() as u32);
        self.wr(RDBAH, (self.rx_ring.phys() >> 32) as u32);
        self.wr(RDLEN, (RX_DESCS * 16) as u32);
        self.wr(RDH, 0);
        self.wr(RDT, 0);
        self.rx_next = 0;
        // 2048-byte buffers (size bits 0), accept broadcast, strip the CRC.
        self.wr(RCTL, RCTL_EN | RCTL_BAM | RCTL_SECRC);
        self.wait_arbiter();
        self.wr(RDT, (RX_DESCS - 1) as u32);
    }

    fn program_tx_ring(&mut self) {
        self.tx_ring.zero();
        self.wr(TDBAL, self.tx_ring.phys() as u32);
        self.wr(TDBAH, (self.tx_ring.phys() >> 32) as u32);
        self.wr(TDLEN, (TX_DESCS * 16) as u32);
        self.wr(TDH, 0);
        self.wr(TDT, 0);
        self.tx_next = 0;
    }

    fn setup_tx(&mut self) {
        self.program_tx_ring();
        // Every slot starts out "done", i.e. free.
        for i in 0..TX_DESCS {
            self.tx_ring.write::<u8>(i * 16 + 12, TX_STATUS_DD);
        }
        fence(Ordering::SeqCst);
        if self.recipe.txdctl {
            for reg in [TXDCTL0, TXDCTL1] {
                self.wr(reg, (self.rd(reg) & !0x013F_3F3F) | TXDCTL_VALUE);
            }
        }
        // Inter-packet gap for copper gigabit.
        self.wr(TIPG, 0x0060_2008);
        // Collision threshold 15, collision distance 63, retransmit on late collision. The other
        // bits keep their reset values: on I219 "multiple requests" (MULR) must not be cleared.
        let keep = self.rd(TCTL) & !(0xFF << 4 | 0x3FF << 12);
        self.wr(TCTL, keep | TCTL_EN | TCTL_PSP | TCTL_RTLC | 0x0F << 4 | 0x3F << 12);
    }

    /// PCH: wait while the ME's arbiter is busy before moving a ring tail.
    fn wait_arbiter(&self) {
        if self.is_pch() {
            wait_ms(2, || self.rd(FWSM) & FWSM_PCIM2PCI == 0);
        }
    }

    /// Take the PHY/NVM ownership flag shared with the firmware.
    fn acquire_phy(&self) -> bool {
        if !self.is_pch() {
            return true;
        }
        if !wait_ms(100, || self.rd(EXTCNF_CTRL) & EXTCNF_SWFLAG == 0) {
            warn!("e1000e: PHY semaphore is held by someone else");
            return false;
        }
        self.set(EXTCNF_CTRL, EXTCNF_SWFLAG);
        if !wait_ms(1000, || self.rd(EXTCNF_CTRL) & EXTCNF_SWFLAG != 0) {
            self.release_phy();
            warn!("e1000e: could not take the PHY semaphore");
            return false;
        }
        true
    }

    fn release_phy(&self) {
        if self.is_pch() {
            self.clear(EXTCNF_CTRL, EXTCNF_SWFLAG);
        }
    }

    /// One MDIO transaction; the caller holds the PHY semaphore.
    fn mdio(&self, phy: u32, reg: u32, write: Option<u16>) -> Option<u16> {
        let op = match write {
            Some(v) => MDIC_WRITE | v as u32,
            None => MDIC_READ,
        };
        self.wr(MDIC, op | reg << 16 | phy << 21);
        let mut v = 0;
        let done = wait_ms(10, || {
            v = self.rd(MDIC);
            v & MDIC_READY != 0
        });
        delay_us(50);
        (done && v & MDIC_ERROR == 0).then_some(v as u16)
    }

    /// Find the PHY, force the link up on the MAC side and, if there is no link yet, power the PHY
    /// up and restart auto-negotiation. Negotiation takes a few seconds; the stack watches for it.
    fn start_link(&mut self) {
        let ctrl = self.rd(CTRL);
        self.wr(CTRL, (ctrl | CTRL_SLU) & !(CTRL_FRCSPD | CTRL_FRCDPX));
        self.flush_writes();
        if !self.acquire_phy() {
            return;
        }
        // The IEEE registers answer at address 2 on PCH PHYs and 1 on the 82574's; try both.
        for addr in [2, 1] {
            if let (Some(a), Some(b)) = (self.mdio(addr, PHY_ID1, None), self.mdio(addr, PHY_ID2, None)) {
                if a != 0 && a != 0xFFFF {
                    self.phy = Some((addr, (a as u32) << 16 | b as u32));
                    break;
                }
            }
        }
        match self.phy {
            Some((addr, _)) if self.rd(STATUS) & STATUS_LU == 0 => {
                if let Some(bmcr) = self.mdio(addr, PHY_BMCR, None) {
                    let bmcr = (bmcr & !(BMCR_PDOWN | BMCR_ISOLATE)) | BMCR_ANENABLE | BMCR_ANRESTART;
                    self.mdio(addr, PHY_BMCR, Some(bmcr));
                }
            }
            Some(_) => {}
            None => warn!("e1000e: the PHY does not answer over MDIO; the link may stay down"),
        }
        self.release_phy();
    }
}

impl Nic for E1000e {
    fn describe(&self) -> alloc::string::String {
        let phy = match self.phy {
            Some((addr, id)) => alloc::format!("{id:#010x} at mdio {addr}"),
            None => "not responding".into(),
        };
        let reset = if self.phy_was_reset { "mac+phy" } else { "mac" };
        alloc::format!("driver e1000e\ndevice 8086:{:04x} {}\nphy {phy}\nreset {reset}\n", self.device, self.name)
    }

    fn registers(&self) -> alloc::string::String {
        let fwsm = if self.is_pch() { self.rd(FWSM) } else { 0 };
        let setup = if self.gigabit { "gigabit" } else { "safe" };
        alloc::format!(
            "ctrl {:#x} status {:#x} ctrl_ext {:#x} fwsm {fwsm:#x}\nrctl {:#x} tctl {:#x} txdctl {:#x} tarc0 {:#x}\nsetup {setup}\nphy_regs {}",
            self.rd(CTRL),
            self.rd(STATUS),
            self.rd(CTRL_EXT),
            self.rd(RCTL),
            self.rd(TCTL),
            self.rd(TXDCTL0),
            self.rd(TARC0),
            self.phy_state(),
        )
    }

    fn statistics(&mut self) -> alloc::string::String {
        for (i, reg) in COUNTERS.into_iter().enumerate() {
            self.counted[i] += self.rd(reg) as u64;
        }
        let [sent, sent_bc, received, received_bc, crc, missed] = self.counted;
        let unsent = (0..TX_DESCS).filter(|i| self.tx_ring.read::<u8>(i * 16 + 12) & TX_STATUS_DD == 0).count();
        let gap = self.pointer_gap.map_or_else(alloc::string::String::new, |(old, new)| alloc::format!("pointer_gap {old:#x} -> {new:#x}\n"));
        alloc::format!(
            "{gap}wire_sent {sent} broadcast {sent_bc}\nwire_received {received} broadcast {received_bc}\nwire_errors crc {crc} missed {missed}\ntx_ring head {} tail {} unsent {unsent}\n",
            self.rd(TDH),
            self.rd(TDT),
        )
    }

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link_up(&mut self) {
        let (Kind::Lpt | Kind::Spt, Some(link)) = (self.kind, self.link()) else { return };
        if !self.recipe.link_fixes {
            return;
        }
        // The inter-packet gap depends on the speed.
        let gap = match (link.mbps, link.full_duplex) {
            (10, false) => 0xFF,
            (10 | 100, true) if self.kind == Kind::Spt => 0x0C,
            _ => 0x08,
        };
        self.wr(TIPG, (self.rd(TIPG) & !0x3FF) | gap);
        if !self.acquire_phy() {
            return;
        }
        if link.mbps == 1000 {
            // Ask for the MAC's PLL clock, with the interconnect's power saving (K1) off while
            // doing so. Without the clock nothing may leave the MAC at gigabit speed.
            let k1 = self.kmrn(KMRN_K1_CONFIG, None);
            self.kmrn(KMRN_K1_CONFIG, Some(k1 & !KMRN_K1_ENABLE));
            delay_us(10);
            self.set(FEXTNVM6, FEXTNVM6_REQ_PLL_CLK);
            self.kmrn(KMRN_K1_CONFIG, Some(k1));
        }
        if self.kind == Kind::Spt {
            // I219: widen the PHY's transmit FIFO pointer gap at gigabit speed.
            if link.mbps == 1000 {
                if let Some(old) = self.phy_paged(776, 20, None) {
                    let mut new = old;
                    if (old >> 2) & 0x3FF < 0x18 {
                        new = (old & !(0x3FF << 2)) | 0x18 << 2;
                        self.phy_paged(776, 20, Some(new));
                    }
                    self.pointer_gap = Some((old, new));
                }
            } else {
                self.phy_paged(776, 20, Some(0xC023));
            }
        }
        if self.gigabit {
            self.gigabit_link_up(link.mbps);
        }
        self.release_phy();
    }

    fn restart(&mut self, gigabit: bool) -> Result<(), &'static str> {
        self.gigabit = gigabit;
        self.recipe = RECIPES[0];
        self.stall = (0, 0);
        self.bring_up()
    }

    fn on_trial(&self) -> bool {
        self.gigabit && self.is_pch()
    }

    fn stalled(&mut self, now_ms: u64) -> bool {
        if !self.on_trial() || self.link().is_none_or(|l| l.mbps != 1000) {
            self.stall = (0, 0);
            return false;
        }
        let (head, tail) = (self.rd(TDH), self.rd(TDT));
        if head == tail || head != self.stall.0 || self.stall.1 == 0 {
            self.stall = (head, now_ms);
        }
        now_ms - self.stall.1 > STALL_MS
    }

    fn debug(&mut self, words: &[&str]) -> Result<(alloc::string::String, bool), &'static str> {
        let number = |w: &str| match w.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => w.parse(),
        };
        let n = |w: &str| number(w).map_err(|_| "not a number");
        match *words {
            ["phy", page, reg, ref rest @ ..] if rest.len() <= 1 => {
                let (page, reg) = (n(page)?, n(reg)?);
                // Pages 1 to 767 and 800 are reached in other ways.
                if !(page == 0 || (768..2048).contains(&page) && page != 800) || reg > 31 {
                    return Err("page 0 or 768 and up (not 800), register 0 to 31");
                }
                let write = match rest.first() {
                    Some(&v) => Some(u16::try_from(n(v)?).map_err(|_| "a PHY register has 16 bits")?),
                    None => None,
                };
                if !self.acquire_phy() {
                    return Err("the PHY semaphore is busy");
                }
                let before = self.phy_reg(page as u16, reg, None);
                if write.is_some() {
                    self.phy_reg(page as u16, reg, write);
                }
                let after = self.phy_reg(page as u16, reg, None);
                self.release_phy();
                Ok((alloc::format!("phy {page} {reg}: {before:x?} -> {after:x?}"), write.is_some()))
            }
            ["mac", reg, ref rest @ ..] if rest.len() <= 1 => {
                let reg = n(reg)?;
                if reg as u64 >= BAR_LEN || reg % 4 != 0 {
                    return Err("no such register");
                }
                let before = self.rd(reg);
                if let Some(&v) = rest.first() {
                    if !WRITABLE.contains(&reg) {
                        return Err("that register may not be written");
                    }
                    self.wr(reg, n(v)?);
                    self.flush_writes();
                }
                Ok((alloc::format!("mac {reg:#x}: {before:#x} -> {:#x}", self.rd(reg)), !rest.is_empty()))
            }
            ["renegotiate"] => {
                if !self.acquire_phy() {
                    return Err("the PHY semaphore is busy");
                }
                let bmcr = self.phy_reg(0, PHY_BMCR, None);
                if let Some(v) = bmcr {
                    self.phy_reg(0, PHY_BMCR, Some(v | BMCR_ANENABLE | BMCR_ANRESTART));
                }
                self.release_phy();
                Ok((alloc::format!("renegotiating (bmcr was {bmcr:x?})"), true))
            }
            _ => Err("unknown command"),
        }
    }

    fn link(&self) -> Option<LinkState> {
        let s = self.rd(STATUS);
        (s & STATUS_LU != 0).then(|| LinkState {
            mbps: match (s >> 6) & 3 {
                0 => 10,
                1 => 100,
                _ => 1000,
            },
            full_duplex: s & STATUS_FD != 0,
        })
    }

    fn enable_interrupts(&mut self, apic_id: u32, vector: u8) -> bool {
        self.dev.enable_msi(apic_id, vector)
    }

    fn rearm_interrupts(&mut self) {
        // Masked while reading, so that the read clears every cause on all parts.
        self.wait_arbiter();
        self.wr(IMC, u32::MAX);
        let _ = self.rd(ICR);
        self.wait_arbiter();
        self.wr(IMS, IRQ_CAUSES);
    }

    fn rx_pending(&self) -> bool {
        self.rx_ring.read::<u8>(self.rx_next * 16 + 12) & RX_STATUS_DD != 0
    }

    fn receive(&mut self, out: &mut [u8]) -> Option<Result<usize, ()>> {
        if !self.rx_pending() {
            return None;
        }
        fence(Ordering::SeqCst);
        let i = self.rx_next;
        // A packet's arrival time is a little noise for the random generator (ADR 0022).
        crate::entropy::add_event(i as u64);
        let len = self.rx_ring.read::<u16>(i * 16 + 8) as usize;
        let status = self.rx_ring.read::<u8>(i * 16 + 12);
        let errors = self.rx_ring.read::<u8>(i * 16 + 13);
        // One descriptor holds any frame we accept; anything else is an error. The length comes
        // from the device, so check it before using it.
        let good = status & RX_STATUS_EOP != 0 && errors == 0 && len <= BUF.min(out.len());
        if good {
            self.rx_bufs.read_into(i * BUF, &mut out[..len]);
        }
        // Hand the descriptor back.
        self.rx_ring.write::<u64>(i * 16 + 8, 0);
        fence(Ordering::SeqCst);
        self.wait_arbiter();
        self.wr(RDT, i as u32);
        self.rx_next = (i + 1) % RX_DESCS;
        Some(if good { Ok(len) } else { Err(()) })
    }

    fn tx_ready(&self) -> bool {
        self.tx_ring.read::<u8>(self.tx_next * 16 + 12) & TX_STATUS_DD != 0
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        if frame.len() > BUF || !self.tx_ready() {
            return false;
        }
        let i = self.tx_next;
        self.tx_bufs.write_bytes(i * BUF, frame);
        self.tx_ring.write::<u64>(i * 16, self.tx_bufs.phys() + (i * BUF) as u64);
        self.tx_ring.write::<u32>(i * 16 + 8, frame.len() as u32 | ((TX_CMD_EOP | TX_CMD_IFCS | TX_CMD_RS) as u32) << 24);
        self.tx_ring.write::<u32>(i * 16 + 12, 0);
        fence(Ordering::SeqCst);
        self.tx_next = (i + 1) % TX_DESCS;
        self.wait_arbiter();
        self.wr(TDT, self.tx_next as u32);
        true
    }

    fn diagnose(&mut self, line: &mut dyn FnMut(alloc::string::String)) {
        self.gigabit = false;
        for recipe in RECIPES {
            self.recipe = recipe;
            if let Err(why) = self.bring_up() {
                line(alloc::format!("{}: {why}", recipe.name));
                continue;
            }
            for _ in 0..80 {
                if self.link().is_some() {
                    break;
                }
                crate::sched::sleep_ms(100);
            }
            self.link_up();
            crate::sched::sleep_ms(500);
            self.statistics(); // empty the hardware counters
            // Broadcast frames of the Ethertype reserved for local experiments.
            let mut frame = [0u8; 60];
            frame[..6].fill(0xFF);
            frame[6..12].copy_from_slice(&self.mac);
            frame[12..14].copy_from_slice(&[0x88, 0xB5]);
            let queued = (0..4).filter(|_| self.transmit(&frame)).count();
            crate::sched::sleep_ms(500);
            let sent = self.rd(GPTC) as u64;
            self.counted[0] += sent;
            let link = self.link().map_or(0, |l| l.mbps);
            line(alloc::format!("{}: link {link} queued {queued} head {} tail {} sent {sent}", recipe.name, self.rd(TDH), self.rd(TDT)));
            line(alloc::format!(
                " status {:x} tctl {:x} txdctl {:x} tarc0 {:x} pba {:x} fifo {:x}/{:x} fwsm {:x} pci {:04x}/{:04x} e4 {:x}",
                self.rd(STATUS),
                self.rd(TCTL),
                self.rd(TXDCTL0),
                self.rd(TARC0),
                self.rd(PBA),
                self.rd(TDFH),
                self.rd(TDFT),
                self.rd(FWSM),
                self.dev.addr.read16(0x04),
                self.dev.addr.read16(0x06),
                self.dev.addr.read16(PCICFG_DESC_RING_STATUS),
            ));
            // Did the ring registers take what was written to them?
            line(alloc::format!(
                " ring {:x} tdbal {:x}:{:x} len {:x} ctrl {:x} ctrl_ext {:x} tarc1 {:x} extcnf {:x}",
                self.tx_ring.phys(),
                self.rd(TDBAH),
                self.rd(TDBAL),
                self.rd(TDLEN),
                self.rd(CTRL),
                self.rd(CTRL_EXT),
                self.rd(TARC1),
                self.rd(EXTCNF_CTRL),
            ));
            if sent > 0 {
                line(alloc::format!("{} transmits; keeping it", recipe.name));
                return;
            }
        }
        line("no setup transmits".into());
        self.recipe = RECIPES[0];
        if let Err(why) = self.bring_up() {
            line(alloc::format!("restart failed: {why}"));
        }
    }

    fn stop(&mut self) {
        self.wr(IMC, u32::MAX);
        self.wr(RCTL, 0);
        self.wr(TCTL, TCTL_PSP);
        self.clear(CTRL_EXT, CTRL_EXT_DRV_LOAD);
        self.flush_writes();
    }
}
