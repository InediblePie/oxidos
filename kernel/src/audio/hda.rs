//! Intel High Definition Audio controllers and their codecs: one output stream to the analog
//! outputs (speaker, headphone socket, line out). Capture and digital outputs are not driven.
//! Register and verb layouts are those of the HDA specification 1.0a.
//!
//! The codec is asked about its wiring and set up from that (`sound::hda`); nothing here knows a
//! particular codec.

use super::Backend;
use crate::dma::DmaBuf;
use crate::mem::phys_to_virt;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use sound::hda::{self, Jack, Kind, Path, Widget, param};

// Controller registers.
const GCAP: u32 = 0x00;
const GCTL: u32 = 0x08;
const WAKEEN: u32 = 0x0C;
const STATESTS: u32 = 0x0E;
const INTCTL: u32 = 0x20;
const CORBLBASE: u32 = 0x40;
const CORBUBASE: u32 = 0x44;
const CORBWP: u32 = 0x48;
const CORBRP: u32 = 0x4A;
const CORBCTL: u32 = 0x4C;
const CORBSIZE: u32 = 0x4E;
const RIRBLBASE: u32 = 0x50;
const RIRBUBASE: u32 = 0x54;
const RIRBWP: u32 = 0x58;
const RINTCNT: u32 = 0x5A;
const RIRBCTL: u32 = 0x5C;
const RIRBSTS: u32 = 0x5D;
const RIRBSIZE: u32 = 0x5E;
/// The stream descriptors: 32 bytes each, inputs first.
const STREAMS: u32 = 0x80;
const SD_CTL: u32 = 0x00;
const SD_LPIB: u32 = 0x04;
const SD_CBL: u32 = 0x08;
const SD_LVI: u32 = 0x0C;
const SD_FMT: u32 = 0x12;
const SD_BDPL: u32 = 0x18;
const SD_BDPU: u32 = 0x1C;
const SD_RESET: u32 = 1;
const SD_RUN: u32 = 2;

const BAR_BYTES: u64 = 16 * 1024;
/// The ring the hardware reads: 160 ms, a whole number of the mixer's periods.
const RING_FRAMES: usize = 7680;
const RING_BYTES: usize = RING_FRAMES * sound::FRAME_BYTES;
const BDL_ENTRIES: usize = 4;
const CORB_AT: usize = 0;
const RIRB_AT: usize = 2048;
/// The stream number the controller and the converters agree on (0 means none).
const STREAM_TAG: u8 = 1;

#[derive(Clone, Copy)]
struct Mmio(u64);

impl Mmio {
    fn at<T>(self, offset: u32) -> *mut T {
        assert!(u64::from(offset) + size_of::<T>() as u64 <= BAR_BYTES && offset as usize % size_of::<T>() == 0);
        (self.0 + u64::from(offset)) as *mut T
    }
    fn r8(self, o: u32) -> u8 {
        // SAFETY: an aligned register inside the mapped BAR.
        unsafe { self.at::<u8>(o).read_volatile() }
    }
    fn r16(self, o: u32) -> u16 {
        // SAFETY: as in `r8`.
        unsafe { self.at::<u16>(o).read_volatile() }
    }
    fn r32(self, o: u32) -> u32 {
        // SAFETY: as in `r8`.
        unsafe { self.at::<u32>(o).read_volatile() }
    }
    fn w8(self, o: u32, v: u8) {
        // SAFETY: as in `r8`; the callers write documented registers.
        unsafe { self.at::<u8>(o).write_volatile(v) }
    }
    fn w16(self, o: u32, v: u16) {
        // SAFETY: as in `w8`.
        unsafe { self.at::<u16>(o).write_volatile(v) }
    }
    fn w32(self, o: u32, v: u32) {
        // SAFETY: as in `w8`.
        unsafe { self.at::<u32>(o).write_volatile(v) }
    }
}

fn delay_us(us: u64) {
    let start = crate::time::monotonic_ns();
    while crate::time::monotonic_ns() - start < us * 1000 {
        core::hint::spin_loop();
    }
}

/// Poll `done` until it holds; false after `timeout_us`.
fn wait(timeout_us: u64, mut done: impl FnMut() -> bool) -> bool {
    let start = crate::time::monotonic_ns();
    while !done() {
        if crate::time::monotonic_ns() - start > timeout_us * 1000 {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// The command and response rings by which codecs are asked things.
struct Link {
    regs: Mmio,
    rings: DmaBuf,
    write: u16,
    read: u16,
}

impl Link {
    fn new(regs: Mmio) -> Result<Link, &'static str> {
        let rings = DmaBuf::new(1).ok_or("out of memory")?;
        regs.w8(CORBCTL, 0);
        regs.w8(RIRBCTL, 0);
        if !wait(10_000, || regs.r8(CORBCTL) & 2 == 0 && regs.r8(RIRBCTL) & 2 == 0) {
            return Err("the command rings do not stop");
        }
        let corb = rings.phys() + CORB_AT as u64;
        let rirb = rings.phys() + RIRB_AT as u64;
        regs.w32(CORBLBASE, corb as u32);
        regs.w32(CORBUBASE, (corb >> 32) as u32);
        regs.w32(RIRBLBASE, rirb as u32);
        regs.w32(RIRBUBASE, (rirb >> 32) as u32);
        // 256 entries each.
        regs.w8(CORBSIZE, 2);
        regs.w8(RIRBSIZE, 2);
        // The read pointer is reset by setting and then clearing its top bit; some controllers
        // never show the bit as set.
        regs.w16(CORBRP, 0x8000);
        wait(1_000, || regs.r16(CORBRP) & 0x8000 != 0);
        regs.w16(CORBRP, 0);
        wait(1_000, || regs.r16(CORBRP) & 0x8000 == 0);
        regs.w16(CORBWP, 0);
        regs.w16(RIRBWP, 0x8000);
        regs.w16(RINTCNT, 0xFF);
        regs.w8(CORBCTL, 2);
        regs.w8(RIRBCTL, 2);
        Ok(Link { regs, rings, write: 0, read: 0 })
    }

    fn send(&mut self, verb: u32) -> Result<u32, &'static str> {
        self.write = (self.write + 1) % 256;
        self.rings.write(CORB_AT + self.write as usize * 4, verb);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.regs.w16(CORBWP, self.write);
        loop {
            if !wait(50_000, || self.regs.r16(RIRBWP) % 256 != self.read) {
                return Err("a codec did not answer");
            }
            self.read = (self.read + 1) % 256;
            let response: u32 = self.rings.read(RIRB_AT + self.read as usize * 8);
            let extra: u32 = self.rings.read(RIRB_AT + self.read as usize * 8 + 4);
            self.regs.w8(RIRBSTS, 5);
            // Skip what a codec sends unasked.
            if extra & 1 << 4 == 0 {
                return Ok(response);
            }
        }
    }
}

struct Codec {
    address: u8,
    vendor: u32,
    group: u8,
    widgets: Vec<Widget>,
    paths: Vec<Path>,
}

pub struct Hda {
    link: Link,
    regs: Mmio,
    /// The first output stream's descriptor.
    stream: u32,
    ring: DmaBuf,
    list: DmaBuf,
    codec: Codec,
    headphones: bool,
}

impl Link {
    fn parameter(&mut self, codec: u8, nid: u8, id: u8) -> Result<u32, &'static str> {
        self.send(hda::verb(codec, nid, hda::GET_PARAMETER, id))
    }

    /// (first node, how many) below `nid`.
    fn children(&mut self, codec: u8, nid: u8) -> Result<(u8, u8), &'static str> {
        let r = self.parameter(codec, nid, param::NODE_COUNT)?;
        Ok(((r >> 16) as u8, r as u8))
    }

    fn widget(&mut self, codec: u8, nid: u8) -> Result<Widget, &'static str> {
        let caps = self.parameter(codec, nid, param::WIDGET_CAPS)?;
        let mut w = Widget { nid, caps, pin_caps: 0, config: 0, out_amp: 0, in_amp: 0, connections: Vec::new() };
        if w.kind() == Kind::Pin {
            w.pin_caps = self.parameter(codec, nid, param::PIN_CAPS)?;
            w.config = self.send(hda::verb(codec, nid, hda::GET_CONFIG_DEFAULT, 0))?;
        }
        // Without the override bit a widget's amplifiers are those of its function group.
        if caps & 1 << 3 != 0 {
            w.out_amp = self.parameter(codec, nid, param::OUT_AMP_CAPS)?;
            w.in_amp = self.parameter(codec, nid, param::IN_AMP_CAPS)?;
        }
        if caps & 1 << 8 != 0 {
            let count = self.parameter(codec, nid, param::CONNECTION_COUNT)?;
            let mut failed = None;
            w.connections = hda::connections(count, |i| {
                self.send(hda::verb(codec, nid, hda::GET_CONNECTION_ENTRY, i)).unwrap_or_else(|why| {
                    failed = Some(why);
                    0
                })
            });
            if let Some(why) = failed {
                return Err(why);
            }
        }
        Ok(w)
    }

    /// The audio function of the codec at `address`, if it has one.
    fn codec(&mut self, address: u8) -> Result<Option<Codec>, &'static str> {
        let vendor = self.parameter(address, 0, param::VENDOR_ID)?;
        let (first, count) = self.children(address, 0)?;
        for group in first..first.saturating_add(count) {
            if self.parameter(address, group, param::FUNCTION_TYPE)? & 0xFF != 1 {
                continue;
            }
            self.send(hda::verb(address, group, hda::SET_POWER_STATE, 0))?;
            delay_us(10_000);
            let out_amp = self.parameter(address, group, param::OUT_AMP_CAPS)?;
            let in_amp = self.parameter(address, group, param::IN_AMP_CAPS)?;
            let (first, count) = self.children(address, group)?;
            let mut widgets = Vec::new();
            for nid in first..first.saturating_add(count) {
                let mut w = self.widget(address, nid)?;
                if w.caps & 1 << 3 == 0 {
                    (w.out_amp, w.in_amp) = (out_amp, in_amp);
                }
                widgets.push(w);
            }
            let paths = hda::outputs(&widgets);
            return Ok(Some(Codec { address, vendor, group, widgets, paths }));
        }
        Ok(None)
    }
}

/// Settings in PCI configuration space that Intel's controllers want.
fn prepare_intel(dev: &crate::pci::Device, gating: bool) {
    // Traffic class 0 (TCSEL).
    let tcsel = dev.addr.read32(0x44);
    dev.addr.write32(0x44, tcsel & !7);
    // DMA that looks in the CPU's caches: clear "no snoop" in the device control register.
    let devc = dev.addr.read32(0x78);
    dev.addr.write32(0x78, devc & !(1 << 11));
    // Skylake and later: the controller's clock must not be gated while it is reset.
    if matches!(dev.device, 0x9d70 | 0x9d71 | 0xa170 | 0xa171 | 0xa2f0 | 0x9dc8 | 0xa348 | 0x02c8 | 0x06c8) {
        let cgctl = dev.addr.read32(0x48);
        dev.addr.write32(0x48, if gating { cgctl | 1 << 6 } else { cgctl & !(1 << 6) });
    }
}

impl Hda {
    pub fn new(dev: &crate::pci::Device) -> Result<Hda, &'static str> {
        let bar = dev.bar_mem(0).ok_or("no memory BAR")?;
        dev.enable_mem_and_dma();
        if dev.vendor == 0x8086 {
            prepare_intel(dev, false);
        }
        crate::vmm::ensure_mapped(bar, BAR_BYTES, crate::vmm::MMIO);
        let regs = Mmio(phys_to_virt(bar));

        // Reset the controller and the link; the codecs announce themselves afterwards.
        regs.w32(INTCTL, 0);
        regs.w16(WAKEEN, 0);
        regs.w16(STATESTS, 0x7FFF);
        regs.w32(GCTL, regs.r32(GCTL) & !1);
        if !wait(100_000, || regs.r32(GCTL) & 1 == 0) {
            return Err("the controller does not enter reset");
        }
        delay_us(200);
        regs.w32(GCTL, regs.r32(GCTL) | 1);
        if !wait(100_000, || regs.r32(GCTL) & 1 != 0) {
            return Err("the controller does not leave reset");
        }
        if dev.vendor == 0x8086 {
            prepare_intel(dev, true);
        }
        delay_us(2_000);
        let present = regs.r16(STATESTS) & 0x7FFF;
        if present == 0 {
            return Err("no codec");
        }

        let caps = regs.r16(GCAP);
        let (outputs, inputs) = (u32::from(caps >> 12 & 0xF), u32::from(caps >> 8 & 0xF));
        if outputs == 0 {
            return Err("no output stream");
        }

        let mut link = Link::new(regs)?;
        let mut chosen = None;
        for address in 0..15 {
            if present & 1 << address == 0 {
                continue;
            }
            // A codec that cannot be read (a screen's, say) must not hide the others.
            match link.codec(address) {
                Ok(Some(c)) if !c.paths.is_empty() => {
                    chosen = Some(c);
                    break;
                }
                Ok(_) => {}
                Err(why) => crate::warn!("audio: codec {address}: {why}"),
            }
        }
        let codec = chosen.ok_or("no codec with an analog output")?;

        let ring = DmaBuf::new(RING_BYTES.div_ceil(4096)).ok_or("out of memory")?;
        let list = DmaBuf::new(1).ok_or("out of memory")?;
        let per_entry = RING_BYTES / BDL_ENTRIES;
        for i in 0..BDL_ENTRIES {
            list.write(i * 16, ring.phys() + (i * per_entry) as u64);
            list.write(i * 16 + 8, per_entry as u32);
            list.write(i * 16 + 12, 0u32);
        }
        let mut hda = Hda { link, regs, stream: STREAMS + inputs * 0x20, ring, list, codec, headphones: false };
        hda.configure()?;
        Ok(hda)
    }

    fn command(&mut self, nid: u8, verb: u16, payload: u8) -> Result<u32, &'static str> {
        self.link.send(hda::verb(self.codec.address, nid, verb, payload))
    }

    fn long_command(&mut self, nid: u8, verb: u8, payload: u16) -> Result<u32, &'static str> {
        self.link.send(hda::long_verb(self.codec.address, nid, verb, payload))
    }

    /// Wake and open every path, and point the converters at our stream.
    fn configure(&mut self) -> Result<(), &'static str> {
        let paths = self.codec.paths.clone();
        for path in &paths {
            for (i, &(nid, index)) in path.steps.iter().enumerate() {
                let Some(w) = self.codec.widgets.iter().find(|w| w.nid == nid).cloned() else { continue };
                if w.has_power_control() {
                    self.command(nid, hda::SET_POWER_STATE, 0)?;
                }
                let last = i + 1 == path.steps.len();
                if !last && w.connections.len() > 1 && w.kind() != Kind::Mixer {
                    self.command(nid, hda::SET_CONNECTION, index)?;
                }
                if w.has_out_amp() {
                    self.long_command(nid, hda::SET_AMP, hda::amp(true, 0, hda::zero_db(w.out_amp)))?;
                }
                if !last && w.has_in_amp() {
                    self.long_command(nid, hda::SET_AMP, hda::amp(false, index, hda::zero_db(w.in_amp)))?;
                }
                if w.kind() == Kind::Pin {
                    let headphones = path.jack == Jack::Headphone && w.can_drive_headphones();
                    let control = hda::PIN_OUT_ENABLE | if headphones { hda::PIN_HEADPHONE_AMP } else { 0 };
                    self.command(nid, hda::SET_PIN_CONTROL, control)?;
                    if w.has_eapd() {
                        // The external amplifier on: what drives a laptop's speakers.
                        self.command(nid, hda::SET_EAPD, 0x02)?;
                    }
                }
            }
            let converter = path.converter();
            self.long_command(converter, hda::SET_FORMAT, hda::FORMAT_48K_16_STEREO)?;
            self.command(converter, hda::SET_STREAM_CHANNEL, STREAM_TAG << 4)?;
        }
        Ok(())
    }

    fn reset_stream(&self) -> Result<(), &'static str> {
        let (regs, sd) = (self.regs, self.stream);
        regs.w32(sd + SD_CTL, regs.r32(sd + SD_CTL) & !SD_RUN & 0x00FF_FFFF);
        if !wait(10_000, || regs.r32(sd + SD_CTL) & SD_RUN == 0) {
            return Err("the stream does not stop");
        }
        regs.w32(sd + SD_CTL, SD_RESET);
        if !wait(10_000, || regs.r32(sd + SD_CTL) & SD_RESET != 0) {
            return Err("the stream does not enter reset");
        }
        regs.w32(sd + SD_CTL, 0);
        if !wait(10_000, || regs.r32(sd + SD_CTL) & SD_RESET == 0) {
            return Err("the stream does not leave reset");
        }
        Ok(())
    }
}

impl Backend for Hda {
    fn name(&self) -> &'static str {
        "intel-hda"
    }

    fn ring_frames(&self) -> usize {
        RING_FRAMES
    }

    fn start(&mut self) -> Result<(), &'static str> {
        self.reset_stream()?;
        let (regs, sd) = (self.regs, self.stream);
        regs.w32(sd + SD_CBL, RING_BYTES as u32);
        regs.w16(sd + SD_LVI, BDL_ENTRIES as u16 - 1);
        regs.w16(sd + SD_FMT, hda::FORMAT_48K_16_STEREO);
        regs.w32(sd + SD_BDPL, self.list.phys() as u32);
        regs.w32(sd + SD_BDPU, (self.list.phys() >> 32) as u32);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let tag = u32::from(STREAM_TAG) << 20;
        regs.w32(sd + SD_CTL, tag);
        regs.w32(sd + SD_CTL, tag | SD_RUN);
        Ok(())
    }

    fn stop(&mut self) {
        let (regs, sd) = (self.regs, self.stream);
        regs.w32(sd + SD_CTL, regs.r32(sd + SD_CTL) & !SD_RUN & 0x00FF_FFFF);
    }

    fn position(&mut self) -> usize {
        self.regs.r32(self.stream + SD_LPIB) as usize % RING_BYTES / sound::FRAME_BYTES
    }

    fn write(&mut self, at: usize, samples: &[i16]) {
        assert!(at * sound::FRAME_BYTES + samples.len() * 2 <= RING_BYTES);
        // SAFETY: in bounds of the ring, which is ours; the hardware only reads it, and samples
        // have no invalid values.
        unsafe {
            let to = (self.ring.virt() as usize + at * sound::FRAME_BYTES) as *mut i16;
            core::ptr::copy_nonoverlapping(samples.as_ptr(), to, samples.len());
        }
    }

    fn poll_jack(&mut self) {
        let pins: Vec<(u8, Jack, bool)> = self
            .codec
            .paths
            .iter()
            .map(|p| (p.pin(), p.jack, self.codec.widgets.iter().any(|w| w.nid == p.pin() && w.can_sense())))
            .collect();
        let mut plugged = false;
        for &(pin, jack, sense) in &pins {
            if jack == Jack::Headphone && sense {
                plugged |= self.command(pin, hda::GET_PIN_SENSE, 0).is_ok_and(|r| r & 1 << 31 != 0);
            }
        }
        if plugged == self.headphones {
            return;
        }
        self.headphones = plugged;
        for &(pin, jack, _) in &pins {
            if jack == Jack::Speaker {
                let _ = self.command(pin, hda::SET_PIN_CONTROL, if plugged { 0 } else { hda::PIN_OUT_ENABLE });
            }
        }
    }

    fn report(&mut self, out: &mut String) {
        let _ = writeln!(
            out,
            "intel-hda: codec {} vendor {:04x}:{:04x}, headphones {}",
            self.codec.address,
            self.codec.vendor >> 16,
            self.codec.vendor & 0xFFFF,
            if self.headphones { "plugged" } else { "not plugged" }
        );
        for p in &self.codec.paths {
            let _ = write!(out, "  {:?}:", p.jack);
            for (nid, _) in &p.steps {
                let _ = write!(out, " {nid:#04x}");
            }
            out.push('\n');
        }
        let _ = writeln!(
            out,
            "  stream ctl {:#x} position {} of {RING_FRAMES} frames",
            self.regs.r32(self.stream + SD_CTL),
            self.position()
        );
        let _ = writeln!(out, "  function group {:#04x}; widgets (nid kind caps pincaps config connections):", self.codec.group);
        for w in &self.codec.widgets {
            let _ = write!(out, "  {:#04x} {:?} {:#x} {:#x} {:#010x}", w.nid, w.kind(), w.caps, w.pin_caps, w.config);
            for c in &w.connections {
                let _ = write!(out, " {c:#04x}");
            }
            out.push('\n');
        }
    }
}
