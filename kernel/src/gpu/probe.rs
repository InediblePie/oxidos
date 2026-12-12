//! What the firmware left the graphics hardware doing, read without changing anything
//! (the second half of `/sys/gpu`).

use super::intel::regs::Regs;
use alloc::string::String;
use core::fmt::Write;

/// The framebuffer and the display controllers.
pub fn report(out: &mut String, devices: &[crate::pci::Device]) {
    if let Some(s) = super::screen() {
        let _ = writeln!(out, "framebuffer: {}x{} pitch {} at {:#x} shifts {} {} {}", s.width, s.height, s.pitch, s.phys, s.shifts.0, s.shifts.1, s.shifts.2);
    }
    for d in devices {
        let _ = writeln!(out, "display {:02x}:{:02x}.{} {:04x}:{:04x}", d.addr.bus, d.addr.dev, d.addr.func, d.vendor, d.device);
        if d.vendor == 0x8086 {
            intel(out, d);
        }
    }
}

fn intel(out: &mut String, dev: &crate::pci::Device) {
    let (Some(bar0), Some(bar2)) = (dev.bar_mem(0), dev.bar_mem(2)) else {
        let _ = writeln!(out, "intel: no memory BARs");
        return;
    };
    let _ = writeln!(
        out,
        "intel: rev {:02x} bar0 {:#x} bar2 {:#x} gmch_ctl {:#06x} stolen_base {:#010x} command {:#06x}",
        dev.addr.read8(0x08),
        bar0,
        bar2,
        dev.addr.read16(0x50),
        dev.addr.read32(0x5C),
        dev.addr.read16(0x04),
    );
    let regs = Regs::map(bar0);
    let _ = writeln!(
        out,
        "power_well {:#010x} dc_state {:#010x} forcewake_ack gt {:#x} render {:#x}",
        regs.read(0x45404),
        regs.read(0x45504),
        regs.read(0x130044),
        regs.read(0x0D84)
    );
    for (pipe, name) in ["A", "B", "C"].iter().enumerate() {
        let p = pipe as u32 * 0x1000;
        let ctl = regs.read(0x70180 + p);
        let _ = writeln!(out, "pipe {name}: conf {:#010x} src {:#010x} frame {}", regs.read(0x70008 + p), regs.read(0x6001C + p), regs.read(0x70040 + p));
        if ctl == 0 {
            continue;
        }
        let _ = writeln!(
            out,
            "  plane ctl {:#010x} stride {:#x} pos {:#x} size {:#010x} surf {:#010x} live {:#010x} offset {:#x} buf_cfg {:#010x}",
            ctl,
            regs.read(0x70188 + p),
            regs.read(0x7018C + p),
            regs.read(0x70190 + p),
            regs.read(0x7019C + p),
            regs.read(0x701AC + p),
            regs.read(0x701A4 + p),
            regs.read(0x7027C + p),
        );
        let _ = write!(out, "  plane wm");
        for level in 0..8 {
            let _ = write!(out, " {:#x}", regs.read(0x70240 + p + level * 4));
        }
        let _ = write!(out, " trans {:#x}\n  cursor ctl {:#x} base {:#x} buf_cfg {:#010x} wm", regs.read(0x70268 + p), regs.read(0x70080 + p), regs.read(0x70084 + p), regs.read(0x7017C + p));
        for level in 0..8 {
            let _ = write!(out, " {:#x}", regs.read(0x70140 + p + level * 4));
        }
        let _ = writeln!(out);
        // Other planes on the pipe, which would share the display buffer.
        let _ = writeln!(out, "  plane2 ctl {:#x} buf_cfg {:#x} plane3 ctl {:#x} buf_cfg {:#x}", regs.read(0x70280 + p), regs.read(0x7037C + p), regs.read(0x70380 + p), regs.read(0x7047C + p));
    }
    let _ = writeln!(out, "pipe eDP transcoder: conf {:#010x} ddi {:#010x}", regs.read(0x7F008), regs.read(0x6F400));
    ggtt(out, &regs, dev, bar0);
}

fn ggtt(out: &mut String, regs: &Regs, dev: &crate::pci::Device, bar0: u64) {
    let ggms = (dev.addr.read16(0x50) >> 6) & 3;
    let bytes: u64 = if ggms == 0 { 0 } else { (1u64 << ggms) * 1024 * 1024 };
    let entries = bytes / 8;
    let _ = writeln!(out, "ggtt: table {} KiB, {} MiB of addresses", bytes / 1024, entries * 4 / 1024);
    if entries == 0 {
        return;
    }
    let base = bar0 + super::intel::regs::GGTT_OFFSET;
    crate::vmm::ensure_mapped(base, bytes, crate::vmm::MMIO);
    let virt = crate::mem::phys_to_virt(base);
    // SAFETY: `i < entries`, inside the mapped table; reads only.
    let pte = |i: u64| unsafe { ((virt + i * 8) as *const u64).read_volatile() };
    let surf = u64::from(regs.read(0x7019C)) / 4096;
    for i in [0, 1, surf, surf + 2025, entries / 2, entries - 32768, entries - 4096, entries - 1] {
        if i < entries {
            let _ = writeln!(out, "  pte[{i:#x}] = {:#x}", pte(i));
        }
    }
}
