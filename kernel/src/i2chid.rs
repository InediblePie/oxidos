//! Touchpads that speak HID over I2C (a Dell Latitude's ALPS pad on an Intel LPSS controller).
//! Found when the desktop first asks for input: the addresses below are asked for a HID
//! descriptor, and the first whose report descriptor is a Windows Precision Touchpad feeds
//! `gfxabi::touchpad::Gesture` (movement, taps, two-finger scrolling). Its attention line
//! interrupts when a report waits.
//!
//! On a Dell the embedded controller reads the same pad over the same wires, to pass it on as
//! a PS/2 mouse, until it is told that the OS has it (`hand_over`). Left alone, the two take
//! reports from each other: lifts, releases and second fingers go missing, and the pointer
//! gets both streams.
//!
//! The firmware describes where the pad is in ACPI (`TPD0`/`TPD1`: bus, address, descriptor
//! register); with no AML interpreter here, the addresses ACPI is known to use are tried
//! (`docs/HARDWARE.md`). `noi2chid` on the command line leaves the buses alone, `noectp` the
//! embedded controller, `noi2cirq` the interrupt (the pad is then polled).

use crate::i2c::{self, Bus};
use crate::sync::{IrqLock, Mutex, WaitQueue};
use alloc::format;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Once;
use gfxabi::hid::{self, Assembler, HidDescriptor, Layout, Mouse, Pad};
use gfxabi::touchpad::{Caps, Gesture};

static STARTED: AtomicBool = AtomicBool::new(false);
static LOG: Mutex<String> = Mutex::new(String::new());
static REPORTS: AtomicU32 = AtomicU32::new(0);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static IDLE: AtomicU32 = AtomicU32::new(0);
static ERRORS: AtomicU32 = AtomicU32::new(0);
static MOUSE_REPORTS: AtomicU32 = AtomicU32::new(0);
static ATTN_ASSERTED: AtomicU32 = AtomicU32::new(0);
static ATTN_SKIPPED: AtomicU32 = AtomicU32::new(0);

fn interrupt() {
    // Level triggered: it stays asserted until the report is read, which the task does.
    if let Some(line) = LINE.get() {
        line.set_masked(true);
    }
    IRQS.fetch_add(1, Ordering::Relaxed);
    FIRED.store(true, Ordering::Release);
    WAKE.wake_all();
}

/// Where the pad's attention line is: the DW0 register of its GPIO pad (`GPDI` in the firmware's
/// variables names it; the Dell DSDT turns that into a P2SB address with `GADR`), and the level
/// that means "a report is waiting" (low).
struct Attention {
    pad: u64,
}

impl Attention {
    /// Find the pin the way this machine's firmware does (Sunrise Point-LP: community and group
    /// tables from its DSDT). `None` if it does not look like what we know.
    fn find(bus: &Bus) -> Option<Attention> {
        // GPDI sits at this offset of the firmware variables in the DSDT of the Latitude 7490.
        const GPDI_OFFSET: u64 = 1065;
        // (community base, pad configuration offset) per group, Sunrise Point-LP (`GPCL`).
        const GROUPS: [(u64, u64); 8] = [
            (0xAF0000, 0x400), (0xAF0000, 0x4C0), (0xAE0000, 0x400), (0xAE0000, 0x4C0),
            (0xAE0000, 0x580), (0xAC0000, 0x400), (0xAC0000, 0x4C0), (0xAD0000, 0x400),
        ];
        const P2SB: u64 = 0xFD00_0000;
        // Sunrise Point-LP: the group table below is its.
        if !crate::acpi::oem_is_dell() || !(0x9d60..=0x9d65).contains(&bus.device) {
            return None;
        }
        let gnvs = crate::acpi::gnvs_base()?;
        crate::vmm::ensure_mapped(gnvs & !0xFFF, 0x2000, crate::vmm::NORMAL);
        // SAFETY: inside the region the DSDT declares, mapped just above.
        let gpdi = unsafe { (crate::mem::phys_to_virt(gnvs + GPDI_OFFSET) as *const u32).read_unaligned() };
        let (group, number) = ((gpdi >> 16 & 0xFF) as usize, u64::from(gpdi & 0xFFFF));
        let (base, cfg) = *GROUPS.get(group)?;
        note(format_args!("attention: GPDI {gpdi:#x} (group {group}, pad {number}), GNVS at {gnvs:#x}"));
        if number >= 24 {
            return None;
        }
        let pad = P2SB + base + cfg + number * 8;
        crate::vmm::ensure_mapped(pad & !0xFFF, 0x1000, crate::vmm::MMIO);
        let a = Attention { pad };
        // The second configuration word names the IO-APIC input the pin is wired to.
        // SAFETY: the next register of the same pad.
        let irq = unsafe { (crate::mem::phys_to_virt(pad + 4) as *const u32).read_volatile() } & 0xFF;
        let routed = a.dw0() & 1 << 20 != 0;
        note(format_args!("attention: interrupt {irq}, routed to the IO-APIC by the firmware: {routed}"));
        if routed && (24..120).contains(&irq) && !crate::boot::has_flag("noi2cirq") {
            crate::idt::register(VECTOR, |_| interrupt());
            if let Some(line) = crate::apic::route_level_low(irq, VECTOR, crate::keyboard::irq_cpu()) {
                LINE.call_once(|| line);
            }
        }
        note(format_args!("attention: pad register {pad:#x} = {:#010x}, level {}", a.dw0(), u8::from(a.asserted()) ^ 1));
        Some(a)
    }

    fn dw0(&self) -> u32 {
        // SAFETY: a GPIO pad register of the PCH, mapped in `find`.
        unsafe { (crate::mem::phys_to_virt(self.pad) as *const u32).read_volatile() }
    }

    /// The line is low: the pad has a report for us.
    fn asserted(&self) -> bool {
        self.dw0() & 2 == 0
    }
}
static LAST: Mutex<String> = Mutex::new(String::new());
/// The most recent reads of the pad, whatever they returned, for `/sys/touchpad`.
static CAPTURE: IrqLock<Capture> = IrqLock::new(Capture { reads: VecDeque::new(), total: 0 });
/// Reads kept: the last few seconds of touching.
const CAPTURE_LEN: usize = 2048;
/// Bytes kept of each read: the length word and the longest report of the pads known.
const CAPTURE_BYTES: usize = 14;

struct Capture {
    /// (microseconds since boot, the first bytes read).
    reads: VecDeque<(u64, [u8; CAPTURE_BYTES])>,
    total: u64,
}

impl Capture {
    fn push(&mut self, buf: &[u8]) {
        if self.reads.len() >= CAPTURE_LEN {
            self.reads.pop_front();
        }
        let mut kept = [0; CAPTURE_BYTES];
        let n = buf.len().min(CAPTURE_BYTES);
        kept[..n].copy_from_slice(&buf[..n]);
        self.reads.push_back((crate::time::monotonic_ns() / 1000, kept));
        self.total += 1;
    }
}
/// What undoes the mode switch: the bus and address of the pad and the feature reports that put it
/// back to a mouse. Taken by `restore_ec`, which also stops the polling.
static UNDO: Mutex<Option<(Bus, u8, HidDescriptor, Vec<u8>)>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
/// The pad's interrupt: the IO-APIC input its attention line is wired to, and the wake-up.
const VECTOR: u8 = 0x26;
static LINE: Once<crate::apic::Line> = Once::new();
static FIRED: AtomicBool = AtomicBool::new(false);
static WAKE: WaitQueue = WaitQueue::new();
static IRQS: AtomicU32 = AtomicU32::new(0);
/// The embedded controller's touchpad register as the firmware left it, once we changed it.
static EC_ORIGINAL: AtomicU32 = AtomicU32::new(u32::MAX);
/// The register that says who handles the touchpad (the firmware's `ECTP` method writes it).
const EC_TOUCHPAD: u8 = 0x20;

fn note(args: core::fmt::Arguments) {
    let _ = writeln!(LOG.lock(), "{args}");
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Start looking for the touchpad (once, in the background).
pub fn ensure_started() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if crate::boot::has_flag("noi2chid") {
        note(format_args!("i2c-hid: off (noi2chid)"));
        return;
    }
    crate::sched::spawn("i2c-hid", run);
}

/// A device that answered with a HID descriptor.
struct Found {
    bus: usize,
    addr: u8,
    desc: HidDescriptor,
}

fn read_descriptor(bus: &Bus, addr: u8, reg: u16) -> Option<HidDescriptor> {
    let mut d = [0u8; 30];
    bus.transfer(addr, &reg.to_le_bytes(), &mut d).ok()?;
    HidDescriptor::parse(&d)
}

/// Where the firmware's tables put touchpads (`TPD0` on I2C0, `TPD1` on I2C1) and the usual
/// alternatives. Only these are spoken to: an I2C write to some other chip's address could
/// change one of its registers.
const CANDIDATES: [(usize, u8); 6] = [(0, 0x20), (0, 0x2C), (0, 0x15), (1, 0x2C), (1, 0x20), (1, 0x15)];
/// The register ACPI names for the HID descriptor (`HID2`).
const DESCRIPTOR_REG: u16 = 0x0020;

fn run() {
    let buses = i2c::buses();
    if buses.is_empty() {
        note(format_args!("i2c-hid: no I2C controller"));
        return;
    }
    for bus in &buses {
        note(format_args!("i2c{}: pci {:02x}:{:02x}.{} id {:04x} dw version {:#x}", bus.device & 0xF, bus.pci.bus, bus.pci.dev, bus.pci.func, bus.device, bus.version));
    }
    let mut found: Vec<Found> = Vec::new();
    for &(n, addr) in &CANDIDATES {
        let Some(bus) = buses.iter().find(|b| usize::from(b.device & 0xF) == n) else { continue };
        let answers = bus.present(addr);
        if !answers {
            note(format_args!("i2c{n} {addr:#04x}: no answer"));
            continue;
        }
        match read_descriptor(bus, addr, DESCRIPTOR_REG) {
            Some(desc) => {
                note(format_args!("i2c{n} {addr:#04x}: HID device {desc:x?}"));
                found.push(Found { bus: n, addr, desc });
            }
            None => note(format_args!("i2c{n} {addr:#04x}: answers, but not with a HID descriptor")),
        }
    }
    if !found.is_empty() {
        hand_over();
    }
    for f in &found {
        let Some(bus) = buses.iter().find(|b| usize::from(b.device & 0xF) == f.bus) else { continue };
        if let Some((pad, mouse)) = bring_up(bus, f) {
            poll(bus, f, &pad, mouse.as_ref());
            return;
        }
    }
    note(format_args!("i2c-hid: no touchpad among {} HID device(s)", found.len()));
}

/// Take the pad from the embedded controller the way the firmware's own touchpad method does
/// (`ECTP(0)`, in the device's `_STA`): a write of 0 to the controller's register 0x20.
fn hand_over() {
    if crate::boot::has_flag("noectp") {
        note(format_args!("ec: hand-over off (noectp)"));
        return;
    }
    if !crate::acpi::oem_is_dell() || !crate::acpi::dsdt_mentions(b"ECTP") || !crate::ec::present() {
        note(format_args!("ec: not a Dell controller we know; PS/2 emulation stays"));
        return;
    }
    let before = crate::ec::read(EC_TOUCHPAD);
    if let Some(old) = before.filter(|&b| b != 0) {
        EC_ORIGINAL.store(u32::from(old), Ordering::Release);
    }
    // Written whatever the register reads as, as the firmware's method does: it reads 0 while
    // the controller is still reading the pad, and the write is what stops it.
    let ok = crate::ec::write(EC_TOUCHPAD, 0);
    crate::sched::sleep_ms(100);
    note(format_args!("ec: register {EC_TOUCHPAD:#04x} was {before:02x?}; wrote 0 ({})", if ok { "ok" } else { "failed" }));
}

/// Give the touchpad back to the controller's PS/2 emulation (before a reboot or power-off, so
/// that a system that does not know the pad still has a pointer).
pub fn restore_ec() {
    STOP.store(true, Ordering::Release);
    if let Some(line) = LINE.get() {
        line.set_masked(true);
    }
    let undo = UNDO.lock().take();
    if let Some((bus, addr, desc, ids)) = undo {
        // The task sees STOP before it reads again; let a read in progress finish.
        crate::time::sleep_ms(40);
        for id in ids {
            // The mode and switches back to zero: a mouse, as the controller expects to find it.
            let _ = bus.transfer(addr, &hid::set_feature(&desc, id, &[0]), &mut []);
        }
    }
    let old = EC_ORIGINAL.swap(u32::MAX, Ordering::AcqRel);
    if old <= 0xFF {
        crate::ec::write(EC_TOUCHPAD, old as u8);
    }
}

/// Power the device up, reset it, read its report descriptor.
fn bring_up(bus: &Bus, f: &Found) -> Option<(Pad, Option<Mouse>)> {
    let d = &f.desc;
    let tag = format!("i2c{} {:#04x}", f.bus, f.addr);
    if let Err(e) = bus.transfer(f.addr, &hid::command(d.command_reg, hid::opcode::SET_POWER, 0), &mut []) {
        note(format_args!("{tag}: power on failed: {e:?}"));
    }
    crate::sched::sleep_ms(20);
    if let Err(e) = bus.transfer(f.addr, &hid::command(d.command_reg, hid::opcode::RESET, 0), &mut []) {
        note(format_args!("{tag}: reset failed: {e:?}"));
    }
    // The reset answer is a report of length 0 (two zero bytes), sent when the device is ready.
    let mut buf = vec![0u8; usize::from(d.max_input_len)];
    let mut answered = false;
    for _ in 0..60 {
        crate::sched::sleep_ms(10);
        if bus.transfer(f.addr, &[], &mut buf).is_ok() && buf[0] == 0 && buf[1] == 0 {
            answered = true;
            break;
        }
    }
    note(format_args!("{tag}: reset answer {}", if answered { "seen" } else { "not seen" }));
    let mut desc = vec![0u8; usize::from(d.report_desc_len)];
    if let Err(e) = bus.transfer(f.addr, &d.report_desc_reg.to_le_bytes(), &mut desc) {
        note(format_args!("{tag}: report descriptor read failed: {e:?}"));
        return None;
    }
    note(format_args!("{tag}: report descriptor ({} bytes): {}", desc.len(), hex(&desc)));
    let layout = Layout::parse(&desc);
    // Such a pad starts as a mouse; switch it to its touchpad reports.
    let switched = layout.touchpad_mode();
    *UNDO.lock() = Some((bus.clone(), f.addr, *d, switched.iter().map(|s| s.0).collect()));
    for (id, payload) in switched {
        let result = bus.transfer(f.addr, &hid::set_feature(d, id, &payload), &mut []);
        note(format_args!("{tag}: feature report {id:#04x} = {payload:02x?}: {result:?}"));
        crate::sched::sleep_ms(10);
    }
    match Pad::from_layout(&layout) {
        Some(pad) => {
            let mouse = Mouse::from_layout(&layout);
            note(format_args!("{tag}: touchpad, report id {}, {} contact slots; mouse report {:?}", pad.report_id(), pad.slots(), mouse.as_ref().map(Mouse::report_id)));
            Some((pad, mouse))
        }
        None => {
            note(format_args!("{tag}: not a touchpad ({} input fields)", layout.fields.len()));
            None
        }
    }
}

/// Read input reports for ever and turn them into pointer events: when the pad interrupts, or
/// (without its interrupt) every tick.
fn poll(bus: &Bus, f: &Found, pad: &Pad, mouse: Option<&Mouse>) {
    // Like any driver of such a device, read only when it says it has something: a read at a
    // random moment can catch it half way through its own update and leave the bus hanging.
    let attention = if crate::boot::has_flag("noattn") { None } else { Attention::find(bus) };
    let mut gesture = Gesture::new(Caps::default());
    gesture.set_tap(!crate::boot::has_flag("notap"));
    let mut assembler = Assembler::default();
    let mut buf = vec![0u8; usize::from(f.desc.max_input_len)];
    let mut last: Vec<u8> = Vec::new();
    // The physical buttons (they come in the mouse report), merged into everything we send.
    let mut held = 0u8;
    while !STOP.load(Ordering::Acquire) {
        match LINE.get() {
            // Sleep until the pad says it has something: it must be taken at once, or the
            // pad drops it (lifts and button releases are sent only once).
            Some(line) => {
                FIRED.store(false, Ordering::Release);
                line.set_masked(false);
                let deadline = crate::time::ticks() + crate::time::TICK_HZ;
                WAKE.wait_until_deadline(|| FIRED.load(Ordering::Acquire), deadline);
                if STOP.load(Ordering::Acquire) {
                    break;
                }
            }
            None => crate::sched::sleep_ms(10),
        }
        // Several reports may be waiting (one per finger of a state): take them all.
        for _ in 0..8 {
            if let Some(a) = &attention {
                if !a.asserted() {
                    ATTN_SKIPPED.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                ATTN_ASSERTED.fetch_add(1, Ordering::Relaxed);
            }
            if let Err(e) = bus.transfer(f.addr, &[], &mut buf) {
                let n = ERRORS.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 3 || n % 200 == 0 {
                    note(format_args!("poll error {n}: {e:?}; status, raw, abort, txflr, rxflr, enable, param, con = {:x?}", bus.diagnose()));
                }
                // A transfer that cannot finish: set the controller up again, and wait a little.
                bus.recover(f.addr);
                crate::sched::sleep_ms(30);
                break;
            }
            CAPTURE.lock().push(&buf);
            let len = usize::from(u16::from_le_bytes([buf[0], buf[1]]));
            if len <= 2 || len > buf.len() {
                IDLE.fetch_add(1, Ordering::Relaxed);
                break;
            }
            let report = &buf[2..len];
            // A device that is read when it has nothing new may repeat its last report.
            if attention.is_none() && report == last.as_slice() {
                break;
            }
            last.clear();
            last.extend_from_slice(report);
            REPORTS.fetch_add(1, Ordering::Relaxed);
            *LAST.lock() = format!("raw {}", hex(&report[..report.len().min(40)]));
            let now_ms = crate::time::monotonic_ns() / 1_000_000;
            if let Some(m) = mouse.and_then(|m| m.decode(report)) {
                MOUSE_REPORTS.fetch_add(1, Ordering::Relaxed);
                held = m.buttons;
                crate::input::pointer(gfxabi::input::Report { buttons: m.buttons | gesture.buttons(), ..m });
            } else if let Some(frame) = pad.decode(&mut assembler, report) {
                FRAMES.fetch_add(1, Ordering::Relaxed);
                for r in gesture.update_frame(frame, now_ms).as_slice() {
                    crate::input::pointer(gfxabi::input::Report { buttons: r.buttons | held, ..*r });
                }
            }
        }
        // A line that stays asserted would interrupt again at once: not in a tight loop.
        if attention.as_ref().is_some_and(Attention::asserted) {
            crate::sched::sleep_ms(1);
        }
    }
}

pub fn report() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "i2c-hid: {} interrupts", IRQS.load(Ordering::Relaxed));
    let _ = writeln!(
        out,
        "i2c-hid: attention asserted {} times, idle {}; {} reports ({} mouse), {} frames, {} empty reads, {} bus errors; last {}",
        ATTN_ASSERTED.load(Ordering::Relaxed),
        ATTN_SKIPPED.load(Ordering::Relaxed),
        REPORTS.load(Ordering::Relaxed),
        MOUSE_REPORTS.load(Ordering::Relaxed),
        FRAMES.load(Ordering::Relaxed),
        IDLE.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
        *LAST.lock()
    );
    out.push_str(&LOG.lock());
    out
}

/// `/sys/touchpad`: the latest reads of the pad, one a line: its number, the time in
/// microseconds and the bytes (the length word first).
pub fn capture() -> String {
    // Copied out first: formatting is too long to keep interrupts off for.
    let mut reads = Vec::with_capacity(CAPTURE_LEN);
    let first = {
        let capture = CAPTURE.lock();
        reads.extend(capture.reads.iter().copied());
        capture.total - reads.len() as u64
    };
    let mut out = String::with_capacity(reads.len() * 48);
    for (i, (at, bytes)) in reads.iter().enumerate() {
        let _ = write!(out, "{} {at} ", first + i as u64);
        for b in bytes {
            let _ = write!(out, "{b:02x}");
        }
        out.push('\n');
    }
    out
}
