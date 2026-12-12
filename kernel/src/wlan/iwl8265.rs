//! The Intel 8265 (the "8000" family) as hardware: power up, one receive ring, the firmware copied
//! into the card, then one queue of commands to it. Register names and the order of things follow
//! OpenBSD's `iwm` driver. Everything is polled; the card's interrupts stay masked. What is said
//! over the queue is in `mvm` and `iwl::msg`.

use super::note;
use crate::dma::DmaBuf;
use crate::pci;
use crate::time::monotonic_ns;
use alloc::{format, string::String, vec::Vec};
use core::sync::atomic::{Ordering, fence};
use iwl::msg;
const BAR_LEN: u64 = 0x2000;
/// Receive buffers, 4 KiB each.
const RX_COUNT: usize = 256;
/// Entries of the command queue (a transmit ring, 128 bytes each).
const TX_COUNT: usize = 256;
const TFD: usize = 128;
/// The byte count table has this much for each of the 31 queues.
const BYTE_COUNTS: usize = (256 + 64) * 2;
/// Frames that may be on their way to the access point at once, each in a page of its own.
const TX_SLOTS: usize = 32;
/// Where in its page a frame's payload starts, after the command and the 802.11 header.
const TX_PAYLOAD: usize = 128;

// Control and status registers.
const HW_IF_CONFIG: u32 = 0x000;
const INT_COALESCING: u32 = 0x004;
const INT: u32 = 0x008;
const INT_MASK: u32 = 0x00C;
const FH_INT: u32 = 0x010;
const GPIO_IN: u32 = 0x018;
const RESET: u32 = 0x020;
const GP_CNTRL: u32 = 0x024;
const HW_REV: u32 = 0x028;
const GIO: u32 = 0x03C;
const UCODE_GP1: u32 = 0x054;
const UCODE_GP1_CLR: u32 = 0x05C;
const MBOX_SET: u32 = 0x088;
const MAC_SHADOW: u32 = 0x0A8;
const GIO_CHICKEN: u32 = 0x100;
const DBG_HPET_MEM: u32 = 0x240;
const DBG_LINK_PWR: u32 = 0x250;
// Windows into the card's memory, and the doorbell of the transmit queues.
const MEM_RADDR: u32 = 0x40C;
const MEM_WADDR: u32 = 0x410;
const MEM_WDAT: u32 = 0x418;
const MEM_RDAT: u32 = 0x41C;
const QUEUE_WPTR: u32 = 0x460;

// Access to the registers inside the chip ("periphery").
const PRPH_WADDR: u32 = 0x444;
const PRPH_RADDR: u32 = 0x448;
const PRPH_WDAT: u32 = 0x44C;
const PRPH_RDAT: u32 = 0x450;

// The DMA engine ("FH"), which is also behind the BAR.
const RX_CHUNK_TFDIB_CTRL0: u32 = 0x1900;
const KEEP_WARM: u32 = 0x197C;
const TX_RING_BASE: u32 = 0x19D0; // queues 0 to 15; 16 to 19 and up are unused here
const SERVICE_SRAM_ADDR: u32 = 0x19C8;
const RX_STATUS_WPTR: u32 = 0x1BC0;
const RX_DESC_BASE: u32 = 0x1BC4;
const RX_DESC_WPTR: u32 = 0x1BC8;
const RX_READ_PTR: u32 = 0x1BCC;
const RX_CONFIG: u32 = 0x1C00;
const RX_RBD_WPTR: u32 = 0x1C08;
const RX_FLUSH_REQ: u32 = 0x1C10;
const RX_IDLE_STATUS: u32 = 0x1C44;
const TX_CHANNEL: u32 = 0x1D00;
const TX_CHICKEN: u32 = 0x1E98;
const TX_IDLE_STATUS: u32 = 0x1EB0;
const LOAD_STATUS: u32 = 0x1AF0;
const SERVICE_CHANNEL: u32 = 9;

// Periphery registers: the transmit scheduler ("SCD"), with those of queue 0.
const SCD_SRAM_BASE: u32 = 0x00A0_2C00;
const SCD_DRAM_BASE: u32 = 0x00A0_2C08;
const SCD_TXFACT: u32 = 0x00A0_2C10;
const SCD_QUEUE0_RDPTR: u32 = 0x00A0_2C68;
const SCD_QUEUE0_STATUS: u32 = 0x00A0_2D0C;
const SCD_GP_CTRL: u32 = 0x00A0_2DA8;
const SCD_CHAINEXT_EN: u32 = 0x00A0_2E44;
const SCD_AGGR_SEL: u32 = 0x00A0_2E48;
const SCD_EN_CTRL: u32 = 0x00A0_2E54;
const RELEASE_CPU_RESET: u32 = 0x300C;
const LMPM_CHICK: u32 = 0x00A0_1FF8;
const SB_CPU_1_STATUS: u32 = 0x00A0_1E30;
const SB_CPU_2_STATUS: u32 = 0x00A0_1E34;
const WFPM_CTRL: u32 = 0x00A0_3030;
const AUX_MISC: u32 = 0x00A2_00B0;
const MAC_ADDRESS_0: u32 = 0x00A0_3080;
const MAC_ADDRESS_1: u32 = 0x00A0_3084;

const GP_CLOCK_READY: u32 = 1 << 0;
const GP_INIT_DONE: u32 = 1 << 2;
const GP_ACCESS_REQ: u32 = 1 << 3;
const GP_GOING_TO_SLEEP: u32 = 1 << 4;
const GP_RF_KILL_NOT: u32 = 1 << 27;
const INT_SW_ERR: u32 = 1 << 25;
const INT_FH_TX: u32 = 1 << 27;
const INT_HW_ERR: u32 = 1 << 29;

fn delay_us(us: u64) {
    let end = monotonic_ns() + us * 1000;
    while monotonic_ns() < end {
        core::hint::spin_loop();
    }
}

/// One message from the card, copied out of its receive buffer.
pub struct Message {
    pub id: u16,
    pub index: u8,
    pub queue: u8,
    pub payload: Vec<u8>,
}

pub struct Card {
    dev: pci::Device,
    regs: u64,
    rx_desc: DmaBuf,
    rx_status: DmaBuf,
    rx_buffers: Vec<DmaBuf>,
    /// The next receive buffer the card will have filled.
    rx_next: usize,
    keep_warm: DmaBuf,
    /// The one ring all queues but the command queue point at; nothing is ever put there.
    tx_rings: DmaBuf,
    chunk: DmaBuf,
    commands: DmaBuf,
    /// The command being sent. One at a time: each is answered before the next.
    command: DmaBuf,
    command_next: usize,
    byte_counts: DmaBuf,
    /// Parts of the runtime firmware the card reads back while it runs.
    paging: Vec<DmaBuf>,
    data_ring: DmaBuf,
    slots: Vec<DmaBuf>,
    /// The next entry of the data ring, and the first not yet sent.
    data_next: usize,
    data_done: usize,
    /// Frames the card gave up on.
    pub tx_failed: u32,
    /// What the running firmware said when it started.
    alive: Option<msg::Alive>,
}

impl Card {
    pub fn new(dev: pci::Device) -> Result<Card, &'static str> {
        let bar = dev.bar_mem(0).ok_or("no memory BAR")?;
        crate::vmm::ensure_mapped(bar, BAR_LEN, crate::vmm::MMIO);
        let dma = |pages| DmaBuf::new(pages).ok_or("out of memory for DMA buffers");
        let mut rx_buffers = Vec::with_capacity(RX_COUNT);
        for _ in 0..RX_COUNT {
            rx_buffers.push(dma(1)?);
        }
        Ok(Card {
            dev,
            regs: crate::mem::phys_to_virt(bar),
            rx_desc: dma(1)?,
            rx_status: dma(1)?,
            rx_buffers,
            rx_next: 0,
            keep_warm: dma(1)?,
            tx_rings: dma(8)?,
            chunk: dma(iwl::CHUNK / 4096)?,
            commands: dma(TX_COUNT * TFD / 4096)?,
            command: dma(2)?,
            command_next: 0,
            byte_counts: dma((31 * BYTE_COUNTS).div_ceil(4096))?,
            paging: Vec::new(),
            data_ring: dma(TX_COUNT * TFD / 4096)?,
            slots: (0..TX_SLOTS).map(|_| dma(1)).collect::<Result<Vec<_>, _>>()?,
            data_next: 0,
            data_done: 0,
            tx_failed: 0,
            alive: None,
        })
    }

    fn r(&self, reg: u32) -> u32 {
        debug_assert!(u64::from(reg) < BAR_LEN);
        // SAFETY: a register inside the mapped BAR (`new`).
        unsafe { ((self.regs + u64::from(reg)) as *const u32).read_volatile() }
    }

    fn w(&self, reg: u32, value: u32) {
        debug_assert!(u64::from(reg) < BAR_LEN);
        // SAFETY: as in `r`.
        unsafe { ((self.regs + u64::from(reg)) as *mut u32).write_volatile(value) }
    }

    fn set(&self, reg: u32, bits: u32) {
        self.w(reg, self.r(reg) | bits);
    }

    fn clear(&self, reg: u32, bits: u32) {
        self.w(reg, self.r(reg) & !bits);
    }

    /// Wait until `reg & mask == value`.
    fn poll(&self, reg: u32, mask: u32, value: u32, timeout_us: u64) -> bool {
        let end = monotonic_ns() + timeout_us * 1000;
        loop {
            if self.r(reg) & mask == value {
                return true;
            }
            if monotonic_ns() >= end {
                return false;
            }
            delay_us(10);
        }
    }

    /// Run `f` with the chip held awake, which the periphery and DMA registers need.
    fn awake<T>(&self, f: impl FnOnce() -> T) -> Result<T, &'static str> {
        self.set(GP_CNTRL, GP_ACCESS_REQ);
        delay_us(2);
        let ok = self.poll(GP_CNTRL, GP_CLOCK_READY | GP_GOING_TO_SLEEP, GP_CLOCK_READY, 150_000);
        let out = ok.then(f);
        self.clear(GP_CNTRL, GP_ACCESS_REQ);
        out.ok_or("the chip does not wake up")
    }

    fn prph_read(&self, address: u32) -> u32 {
        self.w(PRPH_RADDR, (address & 0x000F_FFFF) | (3 << 24));
        self.r(PRPH_RDAT)
    }

    fn prph_write(&self, address: u32, value: u32) {
        self.w(PRPH_WADDR, (address & 0x000F_FFFF) | (3 << 24));
        self.w(PRPH_WDAT, value);
    }

    pub fn read_register(&self, offset: u32) -> Option<u32> {
        (u64::from(offset) + 4 <= BAR_LEN && offset.is_multiple_of(4)).then(|| self.r(offset))
    }

    pub fn read_periphery(&self, address: u32) -> Result<u32, &'static str> {
        self.awake(|| self.prph_read(address))
    }

    /// The registers that say where a start got to.
    pub fn dump(&self) {
        note(format!(
            "hw_rev {:#x} if_config {:#x} gp_cntrl {:#x} reset {:#x} int {:#x} fh_int {:#x}",
            self.r(HW_REV),
            self.r(HW_IF_CONFIG),
            self.r(GP_CNTRL),
            self.r(RESET),
            self.r(INT),
            self.r(FH_INT)
        ));
        note(format!("gpio_in {:#x} ucode_gp1 {:#x} load_status {:#x} tx_idle {:#x}", self.r(GPIO_IN), self.r(UCODE_GP1), self.r(LOAD_STATUS), self.r(TX_IDLE_STATUS)));
        match self.awake(|| (self.prph_read(SB_CPU_1_STATUS), self.prph_read(SB_CPU_2_STATUS), self.prph_read(RELEASE_CPU_RESET))) {
            Ok((one, two, released)) => note(format!("secure boot cpu1 {one:#x} cpu2 {two:#x} cpu_reset {released:#x}")),
            Err(e) => note(e.into()),
        }
        note(format!("rx closed {} next {}", self.closed(), self.rx_next));
        self.dump_firmware_errors();
        self.dump_pci("card", &self.dev);
        for bridge in self.dev.bridges() {
            self.dump_pci("bridge", &bridge);
        }
    }

    /// Why the firmware stopped, as it wrote it down (the second word is the error number).
    fn dump_firmware_errors(&self) {
        let Some(alive) = self.alive else { return };
        for (what, address) in [("lmac", alive.lmac_errors), ("umac", alive.umac_errors)] {
            let Ok(words) = self.awake(|| {
                self.w(MEM_RADDR, address);
                core::array::from_fn::<u32, 16, _>(|_| self.r(MEM_RDAT))
            }) else {
                return;
            };
            // The first word says whether there is anything.
            if words[0] == 0 {
                continue;
            }
            for (i, eight) in words.chunks(8).enumerate() {
                let text: Vec<String> = eight.iter().map(|w| format!("{w:08x}")).collect();
                note(format!("{what} error +{}: {}", i * 8, text.join(" ")));
            }
        }
    }

    /// PCI command and status (master aborts show there) and the PCIe error flags.
    fn dump_pci(&self, what: &str, d: &pci::Device) {
        let express = d.capabilities().into_iter().find(|c| c.1 == 0x10).map(|c| d.addr.read16(c.0 + 0x0A));
        // Byte 0x41 of the card was cleared at start, which may cut its capability list short.
        let express = express.map_or_else(|| String::from("?"), |v| format!("{v:#x}"));
        note(format!("{what} {:02x}:{:02x}.{} command/status {:#010x} pcie_status {express}", d.addr.bus, d.addr.dev, d.addr.func, d.addr.read32(0x04)));
    }

    /// Take the card from whoever had it (the management engine may), and give it power.
    fn take_ownership(&self) -> Result<(), &'static str> {
        const NIC_READY: u32 = 1 << 22;
        const PREPARE: u32 = 1 << 27;
        let ready = || {
            self.set(HW_IF_CONFIG, NIC_READY);
            let ok = self.poll(HW_IF_CONFIG, NIC_READY, NIC_READY, 50);
            if ok {
                self.set(MBOX_SET, 0x20); // the operating system is running
            }
            ok
        };
        if ready() {
            return Ok(());
        }
        self.set(DBG_LINK_PWR, 1 << 31);
        delay_us(1000);
        for _ in 0..10 {
            self.set(HW_IF_CONFIG, PREPARE);
            for _ in 0..750 {
                if ready() {
                    return Ok(());
                }
                delay_us(200);
            }
            crate::sched::sleep_ms(25);
        }
        Err("the card is not ready (owned by the management engine?)")
    }

    /// Basic operation after a reset.
    fn power_up(&self) -> Result<(), &'static str> {
        self.set(GIO_CHICKEN, 1 << 23); // L1-Active without L0s
        self.set(DBG_HPET_MEM, 0xFFFF_0000);
        self.set(HW_IF_CONFIG, 1 << 19); // wake the link from L1
        // With ASPM L1 on, L0s must be off; without it, on.
        let l1 = self.dev.capabilities().iter().find(|c| c.1 == 0x10).is_some_and(|c| self.dev.addr.read16(c.0 + 0x10) & 2 != 0);
        if l1 {
            self.set(GIO, 2);
        } else {
            self.clear(GIO, 2);
        }
        self.set(GP_CNTRL, GP_INIT_DONE);
        if !self.poll(GP_CNTRL, GP_CLOCK_READY, GP_CLOCK_READY, 25_000) {
            return Err("the clock does not become ready");
        }
        Ok(())
    }

    fn reset(&self) {
        self.w(RESET, 1 << 7);
        delay_us(5000);
    }

    /// The silicon revision in the form the radio configuration wants: the 8000 family moved the
    /// step into the low bits, and its C step is only known from a register inside.
    fn revision(&self) -> Result<u32, &'static str> {
        let raw = self.r(HW_REV);
        let mut rev = (raw & 0xFFF0) | ((((raw << 2) & 0xC) >> 2) << 2);
        self.awake(|| {
            self.prph_write(WFPM_CTRL, self.prph_read(WFPM_CTRL) | 0x8000_0000);
            if (self.prph_read(AUX_MISC) >> 24) & 0xF == 3 {
                rev = (rev & !0xC) | (2 << 2);
            }
        })?;
        Ok(rev)
    }

    /// Tell the chip which radio it has (from the firmware file) and which silicon it is.
    fn configure_radio(&self, rev: u32, phy: u32) {
        let value = (rev & 0xC)                  // MAC step
            | (rev & 0x3)                        // MAC dash
            | ((phy & 0x3) << 10)                // radio type
            | (((phy >> 2) & 0x3) << 14)         // radio step
            | (((phy >> 4) & 0x3) << 12); // radio dash
        let mask = 0x3 | 0xC | 0xC00 | 0x3000 | 0xC000 | 0x100 | 0x200;
        self.w(HW_IF_CONFIG, (self.r(HW_IF_CONFIG) & !mask) | value);
    }

    fn stop_rx_dma(&self) {
        let _ = self.awake(|| {
            self.w(RX_CONFIG, 0);
            self.poll(RX_IDLE_STATUS, 1 << 24, 1 << 24, 10_000);
        });
    }

    /// One receive queue of 4 KiB buffers.
    fn setup_rx(&mut self) -> Result<(), &'static str> {
        self.rx_status.zero();
        self.rx_next = 0;
        for (i, b) in self.rx_buffers.iter().enumerate() {
            b.zero();
            self.rx_desc.write::<u32>(i * 4, (b.phys() >> 8) as u32);
        }
        self.stop_rx_dma();
        self.awake(|| {
            self.w(RX_RBD_WPTR, 0);
            self.w(RX_FLUSH_REQ, 0);
            self.w(RX_READ_PTR, 0);
            self.w(RX_DESC_WPTR, 0);
            self.w(RX_DESC_BASE, (self.rx_desc.phys() >> 8) as u32);
            self.w(RX_STATUS_WPTR, (self.rx_status.phys() >> 4) as u32);
            // Enabled, interrupt to the host, ring of 2^8, 4 KiB buffers, ignore a full FIFO.
            self.w(RX_CONFIG, 0x8000_0000 | 0x4 | 0x1000 | (0x11 << 4) | (8 << 20));
            self.w(INT_COALESCING, 0x40);
        })?;
        // Buffers are handed over in eights.
        self.w(RX_DESC_WPTR, ((RX_COUNT - 1) & !7) as u32);
        Ok(())
    }

    /// The transmit side, with nothing queued: the card wants addresses before it starts.
    fn setup_tx(&mut self) -> Result<(), &'static str> {
        self.tx_rings.zero();
        self.keep_warm.zero();
        self.commands.zero();
        self.byte_counts.zero();
        self.command_next = 0;
        self.data_ring.zero();
        self.data_next = 0;
        self.data_done = 0;
        self.awake(|| {
            self.prph_write(SCD_TXFACT, 0);
            self.w(KEEP_WARM, (self.keep_warm.phys() >> 4) as u32);
            self.w(TX_RING_BASE, (self.commands.phys() >> 8) as u32);
            for queue in 1..16 {
                self.w(TX_RING_BASE + queue * 4, (self.tx_rings.phys() >> 8) as u32);
            }
            self.w(TX_RING_BASE + u32::from(msg::DATA_QUEUE) * 4, (self.data_ring.phys() >> 8) as u32);
            self.prph_write(SCD_GP_CTRL, self.prph_read(SCD_GP_CTRL) | (1 << 18) | 1);
        })
    }

    /// Copy one piece into the card's memory through the service DMA channel.
    fn upload_chunk(&self, address: u32, data: &[u8]) -> Result<(), &'static str> {
        let extended = (0x4_0000..=0x5_7FFF).contains(&address);
        if extended {
            self.awake(|| self.prph_write(LMPM_CHICK, self.prph_read(LMPM_CHICK) | 1))?;
        }
        self.chunk.write_bytes(0, data);
        self.w(FH_INT, 3);
        self.w(INT, INT_FH_TX);
        let channel = TX_CHANNEL + 0x20 * SERVICE_CHANNEL;
        self.awake(|| {
            self.w(channel, 0); // pause
            self.w(SERVICE_SRAM_ADDR + (SERVICE_CHANNEL - 9) * 4, address);
            self.w(RX_CHUNK_TFDIB_CTRL0 + 8 * SERVICE_CHANNEL, self.chunk.phys() as u32);
            self.w(RX_CHUNK_TFDIB_CTRL0 + 8 * SERVICE_CHANNEL + 4, (((self.chunk.phys() >> 32) as u32) << 28) | data.len() as u32);
            self.w(channel + 8, (1 << 20) | (1 << 12) | 3); // one buffer, valid
            self.w(channel, 0x8000_0000 | 0x0010_0000); // go, and say when done
        })?;
        let end = monotonic_ns() + 1_000_000_000;
        while self.r(INT) & INT_FH_TX == 0 {
            if monotonic_ns() > end {
                return Err("a firmware piece was not taken");
            }
            crate::sched::sleep_ms(1);
        }
        self.w(FH_INT, 3);
        self.w(INT, INT_FH_TX);
        if extended {
            self.awake(|| self.prph_write(LMPM_CHICK, self.prph_read(LMPM_CHICK) & !1))?;
        }
        Ok(())
    }

    fn upload(&self, image: &iwl::Image) -> Result<(), &'static str> {
        self.awake(|| self.prph_write(RELEASE_CPU_RESET, 0x0100_0000))?;
        for (processor, sections) in image.processors().into_iter().enumerate() {
            let shift = 16 * processor as u32;
            let mut loaded = 1u32;
            for s in sections {
                for (i, piece) in s.data.chunks(iwl::CHUNK).enumerate() {
                    self.upload_chunk(s.address + (i * iwl::CHUNK) as u32, piece)?;
                }
                // Tell the card which sections have arrived.
                self.awake(|| self.w(LOAD_STATUS, self.r(LOAD_STATUS) | (loaded << shift)))?;
                loaded = (loaded << 1) | 1;
            }
            self.awake(|| self.w(LOAD_STATUS, if processor == 0 { 0xFFFF } else { 0xFFFF_FFFF }))?;
        }
        Ok(())
    }

    /// How many receive buffers the card says it has finished, modulo the ring.
    fn closed(&self) -> usize {
        usize::from(self.rx_status.read::<u16>(0) & 0xFFF) % RX_COUNT
    }

    /// What has arrived since the last call. The buffers go back to the card.
    pub fn receive(&mut self) -> Vec<Message> {
        let mut out = Vec::new();
        let closed = self.closed();
        if self.rx_next == closed {
            return out;
        }
        fence(Ordering::Acquire);
        while self.rx_next != closed {
            let buffer = &self.rx_buffers[self.rx_next];
            let data = buffer.bytes(0, 4096);
            for p in iwl::packets(&data) {
                // What became of a frame sent through the data queue is dealt with here.
                if p.queue == msg::DATA_QUEUE && p.id() == msg::cmd::TRANSMIT {
                    self.data_done = (usize::from(p.index) + 1) % TX_COUNT;
                    self.tx_failed += u32::from(!msg::transmitted(p.payload));
                    continue;
                }
                out.push(Message { id: p.id(), index: p.index, queue: p.queue, payload: p.payload.to_vec() });
            }
            // So that what the card does not overwrite next time is not read again.
            buffer.zero();
            self.rx_next = (self.rx_next + 1) % RX_COUNT;
        }
        // Buffers are handed back in eights.
        self.w(RX_DESC_WPTR, (((self.rx_next + RX_COUNT - 1) % RX_COUNT) & !7) as u32);
        out
    }

    /// Put a command in the queue; the answer arrives by `receive` with the returned index.
    pub fn submit(&mut self, id: u16, payload: &[u8]) -> Result<u8, &'static str> {
        let index = self.command_next;
        let bytes = msg::command(id, index as u8, payload);
        if bytes.len() > self.command.len() {
            return Err("a command too long for the queue");
        }
        self.command.write_bytes(0, &bytes);
        // A descriptor: the number of pieces, then for each its address and length.
        let mut tfd = [0u8; TFD];
        for (i, start) in (0..bytes.len()).step_by(2048).enumerate() {
            let address = self.command.phys() + start as u64;
            let len = (bytes.len() - start).min(2048) as u16;
            let at = 4 + 6 * i;
            tfd[at..at + 4].copy_from_slice(&(address as u32).to_le_bytes());
            tfd[at + 4..at + 6].copy_from_slice(&(((address >> 32) as u16 & 0xF) | (len << 4)).to_le_bytes());
            tfd[3] = i as u8 + 1;
        }
        self.commands.write_bytes(index * TFD, &tfd);
        // The scheduler's byte count: check sum and delimiter only, in words, for station 0. The
        // first 64 entries are repeated after the last.
        self.byte_counts.write::<u16>(index * 2, 2);
        if index < 64 {
            self.byte_counts.write::<u16>((TX_COUNT + index) * 2, 2);
        }
        fence(Ordering::SeqCst);
        self.command_next = (index + 1) % TX_COUNT;
        self.w(QUEUE_WPTR, self.command_next as u32);
        Ok(index as u8)
    }

    /// Whether there is a free slot for another frame.
    pub fn tx_room(&self) -> bool {
        (self.data_next + TX_COUNT - self.data_done) % TX_COUNT < TX_SLOTS - 1
    }

    /// Send a frame to the access point: its 802.11 header and the rest. With `key`, `body`
    /// starts with the CCMP header and the card encrypts what follows. False if it was dropped.
    pub fn transmit(&mut self, header: &[u8], body: &[u8], kind: msg::Kind, key: Option<&[u8; 16]>, channel: u8) -> bool {
        let index = self.data_next;
        if !self.tx_room() || header.len() != 24 || body.len() > 4096 - TX_PAYLOAD {
            return false;
        }
        let slot = &self.slots[index % TX_SLOTS];
        let command = msg::transmit(index as u8, header, body.len(), kind, key, channel, slot.phys());
        slot.write_bytes(0, &command);
        slot.write_bytes(TX_PAYLOAD, body);
        // Three pieces: the start of the command (16 bytes, which holds what the card writes
        // back), its rest with the header, and the payload.
        let mut tfd = [0u8; TFD];
        let pieces = [(0, 16), (16, command.len() - 16), (TX_PAYLOAD, body.len())];
        for (i, &(start, len)) in pieces.iter().filter(|p| p.1 != 0).enumerate() {
            let address = slot.phys() + start as u64;
            let at = 4 + 6 * i;
            tfd[at..at + 4].copy_from_slice(&(address as u32).to_le_bytes());
            tfd[at + 4..at + 6].copy_from_slice(&(((address >> 32) as u16 & 0xF) | ((len as u16) << 4)).to_le_bytes());
            tfd[3] = i as u8 + 1;
        }
        self.data_ring.write_bytes(index * TFD, &tfd);
        // Byte count in words for the scheduler: the frame, the check sum and delimiter, and the
        // check the card appends when it encrypts.
        let length = header.len() + body.len() + 8 + if key.is_some() { 8 } else { 0 };
        let count = length.div_ceil(4) as u16; // station 0 in the upper bits
        let table = usize::from(msg::DATA_QUEUE) * BYTE_COUNTS;
        self.byte_counts.write::<u16>(table + index * 2, count);
        if index < 64 {
            self.byte_counts.write::<u16>(table + (TX_COUNT + index) * 2, count);
        }
        fence(Ordering::SeqCst);
        self.data_next = (index + 1) % TX_COUNT;
        self.w(QUEUE_WPTR, u32::from(msg::DATA_QUEUE) << 8 | self.data_next as u32);
        true
    }

    /// Whether the card has stopped with an error.
    pub fn failed(&self) -> bool {
        self.r(INT) & (INT_SW_ERR | INT_HW_ERR) != 0
    }

    /// The write pointer of another transmit queue, reset before the firmware is told of it.
    pub fn reset_queue(&self, queue: u8) {
        self.w(QUEUE_WPTR, u32::from(queue) << 8);
    }

    /// The address burnt into the card, for cards whose non-volatile memory has none.
    pub fn mac_registers(&self) -> Result<(u32, u32), &'static str> {
        self.awake(|| (self.prph_read(MAC_ADDRESS_0), self.prph_read(MAC_ADDRESS_1)))
    }

    fn wait_alive(&mut self) -> Result<msg::Alive, &'static str> {
        let end = monotonic_ns() + 2_000_000_000;
        loop {
            for m in self.receive() {
                if m.id == u16::from(iwl::ALIVE) {
                    let alive = msg::alive(&m.payload).ok_or("an alive message of an unknown form")?;
                    return if alive.ok { Ok(alive) } else { Err("the firmware reports a failed start") };
                }
                note(format!("received {:#x} ({} bytes) before the alive message", m.id, m.payload.len()));
            }
            if self.failed() {
                return Err("the firmware or the hardware reports an error");
            }
            if monotonic_ns() > end {
                return Err("no alive message from the firmware");
            }
            crate::sched::sleep_ms(5);
        }
    }

    /// Start the transmit scheduler and the command queue, which a freshly started firmware
    /// expects from the host.
    fn start_scheduler(&mut self, scheduler: u32) -> Result<(), &'static str> {
        /// The scheduler's per-queue state, in its part of the card's memory.
        const CONTEXT: u32 = 0x600;
        const CONTEXT_END: u32 = 0x808;
        self.awake(|| {
            let base = self.prph_read(SCD_SRAM_BASE);
            if base != scheduler {
                note(format!("scheduler memory {base:#x}, the alive message says {scheduler:#x}"));
            }
            // Clear the state (the write address counts up by itself).
            self.w(MEM_WADDR, scheduler + CONTEXT);
            for _ in 0..(CONTEXT_END - CONTEXT) / 4 {
                self.w(MEM_WDAT, 0);
            }
            self.prph_write(SCD_DRAM_BASE, (self.byte_counts.phys() >> 10) as u32);
            self.prph_write(SCD_CHAINEXT_EN, 0);

            // Queue 0, on the command FIFO (7).
            self.w(QUEUE_WPTR, 0);
            self.prph_write(SCD_QUEUE0_STATUS, 1 << 19);
            self.prph_write(SCD_AGGR_SEL, self.prph_read(SCD_AGGR_SEL) & !1);
            self.prph_write(SCD_QUEUE0_RDPTR, 0);
            self.w(MEM_WADDR, scheduler + CONTEXT);
            self.w(MEM_WDAT, 0);
            self.w(MEM_WDAT, 64 | 64 << 16); // window size and frame limit
            self.prph_write(SCD_QUEUE0_STATUS, 0x017F_0000 | 1 << 4 | 1 << 3 | 7);
            self.prph_write(SCD_EN_CTRL, self.prph_read(SCD_EN_CTRL) | 1);

            self.prph_write(SCD_TXFACT, 0xFF);
            for channel in 0..8 {
                self.w(TX_CHANNEL + 0x20 * channel, 0x8000_0008); // enabled, with credit
            }
            self.set(TX_CHICKEN, 2); // the scheduler retries by itself
        })
    }

    /// Set up the memory the runtime firmware pages its code from, after it has started:
    /// returns the number of pages and the address of each block (the first is one page, the
    /// others eight).
    pub fn setup_paging(&mut self, image: &iwl::Image, size: u32) -> Result<(u32, Vec<u64>), &'static str> {
        let pages = size / 4096;
        let count = pages.div_ceil(8) as usize;
        let separator = image.sections.iter().position(|s| s.address == iwl::PAGING_SEPARATOR).ok_or("no paged part in the firmware")?;
        let [header, code] = image.sections.get(separator + 1..separator + 3).and_then(|s| <&[iwl::Section; 2]>::try_from(s).ok()).ok_or("the paged part is incomplete")?;
        if count == 0 || count > 32 || header.data.len() > 4096 || code.data.len() > pages as usize * 4096 {
            return Err("the paged part does not fit");
        }
        // Kept for as long as the card may read it, and used again after a restart.
        while self.paging.len() < count + 1 {
            let pages = if self.paging.is_empty() { 1 } else { 8 };
            self.paging.push(DmaBuf::new(pages).ok_or("out of memory for firmware paging")?);
        }
        for block in &self.paging {
            block.zero();
        }
        self.paging[0].write_bytes(0, header.data);
        for (block, part) in self.paging[1..].iter().zip(code.data.chunks(8 * 4096)) {
            block.write_bytes(0, part);
        }
        fence(Ordering::SeqCst);
        Ok((pages, self.paging[..=count].iter().map(DmaBuf::phys).collect()))
    }

    /// Reset the card and start one of the two programs of the firmware file.
    pub fn boot(&mut self, fw: &iwl::Firmware, runtime: bool) -> Result<(), &'static str> {
        self.stop();
        self.alive = None;

        self.dev.enable_mem_and_dma();
        for bridge in self.dev.bridges() {
            let command = bridge.addr.read32(0x04) & 0xFFFF;
            if command & 4 == 0 {
                let a = bridge.addr;
                note(format!("enabling bus mastering on bridge {:02x}:{:02x}.{}", a.bus, a.dev, a.func));
                bridge.addr.write32(0x04, command | 4);
            }
        }
        // No PCI retry timeouts (they interfere with deep CPU sleep), and no legacy interrupt.
        self.dev.addr.write32(0x40, self.dev.addr.read32(0x40) & !0xFF00);
        let command = self.dev.addr.read32(0x04) & 0xFFFF;
        self.dev.addr.write32(0x04, command | (1 << 10));
        // Power state D0, in case the firmware of the machine left it lower.
        if let Some((cap, _)) = self.dev.capabilities().into_iter().find(|c| c.1 == 0x01) {
            let pmcsr = self.dev.addr.read32(cap + 4);
            if pmcsr & 3 != 0 {
                self.dev.addr.write32(cap + 4, pmcsr & !3);
                crate::sched::sleep_ms(10);
            }
        }
        if self.r(HW_REV) == 0xFFFF_FFFF {
            return Err("the card does not answer");
        }

        self.take_ownership()?;
        self.reset();
        self.power_up()?;
        self.w(INT_MASK, 0);
        self.w(INT, !0);
        self.w(FH_INT, !0);
        if self.r(GP_CNTRL) & GP_RF_KILL_NOT == 0 {
            note("the radio is switched off (hardware kill switch or BIOS setting)".into());
        }

        let rev = self.revision()?;
        self.configure_radio(rev, fw.phy_config);
        self.setup_rx()?;
        self.setup_tx()?;
        self.set(MAC_SHADOW, 0x800F_FFFF);

        self.w(INT, !0);
        self.w(UCODE_GP1_CLR, 0x2); // radio kill handshake
        self.w(UCODE_GP1_CLR, 0x4); // commands blocked
        self.upload(if runtime { &fw.runtime } else { &fw.init })?;
        let alive = self.wait_alive()?;
        self.alive = Some(alive);
        self.start_scheduler(alive.scheduler)?;
        note(format!("{} firmware is alive (card revision {rev:#x})", if runtime { "runtime" } else { "init" }));
        Ok(())
    }

    /// Stop all DMA and the card's processor. Safe whatever state it is in.
    pub fn stop(&mut self) {
        self.w(INT_MASK, 0);
        let _ = self.awake(|| {
            self.prph_write(SCD_TXFACT, 0);
            for channel in 0..8 {
                self.w(TX_CHANNEL + 0x20 * channel, 0);
                self.poll(TX_IDLE_STATUS, 1 << (16 + channel), 1 << (16 + channel), 4000);
            }
        });
        self.stop_rx_dma();
        self.clear(GP_CNTRL, GP_ACCESS_REQ);
        self.set(RESET, 1 << 9); // stop bus mastering
        self.poll(RESET, 1 << 8, 1 << 8, 100);
        self.reset();
        self.w(INT, !0);
        self.w(FH_INT, !0);
    }
}
