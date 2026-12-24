//! The pointing device on the PS/2 controller's second port: a mouse, or a laptop's touchpad and
//! pointing stick, which speak the same protocol until a driver switches them to their own. It is
//! set up when `/dev/input` is first read, so a machine that never starts the GUI is left as the
//! firmware had it.

use crate::arch::{inb, outb};
use crate::sync::{IrqLock, Mutex};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use alloc::string::String;
use core::fmt::Write;
use gfxabi::input::Ps2Mouse;
use gfxabi::touchpad::{self, Synaptics};

pub const MOUSE_VECTOR: u8 = 0x22;
const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const OUTPUT_FULL: u8 = 1;
const INPUT_FULL: u8 = 2;
const FROM_AUX: u8 = 0x20;
const ACK: u8 = 0xFA;

/// Who is on the port: a mouse, or a Synaptics touchpad switched to its absolute mode (which
/// gives two-finger scrolling and taps; `gfxabi::touchpad`).
enum Decoder {
    Mouse(Ps2Mouse),
    Pad(Synaptics),
}

static DECODER: IrqLock<Decoder> = IrqLock::new(Decoder::Mouse(Ps2Mouse::new(false)));
/// What the probing found, for `/sys/input`.
static PROBE: Mutex<String> = Mutex::new(String::new());
static STARTED: Mutex<Option<Result<(), &'static str>>> = Mutex::new(None);
/// The controller is being talked to by polling: the interrupt handlers keep their hands off.
static CONFIGURING: AtomicBool = AtomicBool::new(false);
static BYTES: AtomicU32 = AtomicU32::new(0);
static ID: AtomicU32 = AtomicU32::new(0);

/// Take whatever the controller holds: keyboard bytes and pointer bytes come through one port,
/// told apart by a status bit. Both interrupts lead here; they run on one CPU.
pub fn service_controller() {
    if CONFIGURING.load(Ordering::Acquire) {
        return;
    }
    // Bounded: a missing controller reads as all ones for ever.
    for _ in 0..16 {
        // SAFETY: the PS/2 status and data ports; reading data acknowledges the byte.
        let (status, byte) = unsafe {
            let status = inb(STATUS);
            if status == 0xFF || status & OUTPUT_FULL == 0 {
                return;
            }
            (status, inb(DATA))
        };
        crate::entropy::add_event(u64::from(byte));
        if status & FROM_AUX != 0 {
            BYTES.fetch_add(1, Ordering::Relaxed);
            // The reports are delivered once the decoder is let go: delivery wakes tasks.
            let reports = match &mut *DECODER.lock() {
                Decoder::Mouse(m) => m.push(byte).map(touchpad::Reports::from).unwrap_or_default(),
                Decoder::Pad(p) => p.push(byte, crate::time::monotonic_ns() / 1_000_000),
            };
            for r in reports.as_slice() {
                crate::input::pointer(*r);
            }
        } else {
            crate::keyboard::scancode(byte);
        }
    }
}

fn wait(mask: u8, want: u8) -> bool {
    let start = crate::time::monotonic_ns();
    loop {
        // SAFETY: the status port.
        if unsafe { inb(STATUS) } & mask == want {
            return true;
        }
        if crate::time::monotonic_ns() - start > 50_000_000 {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn command(cmd: u8) -> Result<(), &'static str> {
    if !wait(INPUT_FULL, 0) {
        return Err("the PS/2 controller does not take commands");
    }
    // SAFETY: the command port.
    unsafe { outb(STATUS, cmd) };
    Ok(())
}

fn data(byte: u8) -> Result<(), &'static str> {
    if !wait(INPUT_FULL, 0) {
        return Err("the PS/2 controller does not take data");
    }
    // SAFETY: the data port.
    unsafe { outb(DATA, byte) };
    Ok(())
}

fn read() -> Result<u8, &'static str> {
    if !wait(OUTPUT_FULL, OUTPUT_FULL) {
        return Err("no answer from the PS/2 controller");
    }
    // SAFETY: the data port.
    Ok(unsafe { inb(DATA) })
}

fn drain() {
    for _ in 0..64 {
        // SAFETY: status and data ports.
        unsafe {
            if inb(STATUS) & OUTPUT_FULL == 0 {
                break;
            }
            inb(DATA);
        }
    }
}

/// Send a byte to the device on the second port and take its acknowledgement.
fn to_mouse(byte: u8) -> Result<(), &'static str> {
    command(0xD4)?;
    data(byte)?;
    // Skip bytes that were on their way (movement, a key).
    for _ in 0..16 {
        if read()? == ACK {
            return Ok(());
        }
    }
    Err("the pointing device does not answer")
}

fn sample_rate(rate: u8) -> Result<(), &'static str> {
    to_mouse(0xF3)?;
    to_mouse(rate)
}

/// A command made of the four two-bit pieces of `byte` (how a Synaptics pad is spoken to).
fn sliced(byte: u8) -> Result<(), &'static str> {
    to_mouse(0xE6)?;
    for shift in [6, 4, 2, 0] {
        to_mouse(0xE8)?;
        to_mouse(byte >> shift & 3)?;
    }
    Ok(())
}

/// Three bytes answering a status request, after `sliced(query)` if there is one.
fn status(query: Option<u8>) -> Result<[u8; 3], &'static str> {
    if let Some(q) = query {
        sliced(q)?;
    }
    to_mouse(0xE9)?;
    Ok([read()?, read()?, read()?])
}

fn note(text: core::fmt::Arguments) {
    let _ = writeln!(PROBE.lock(), "{text}");
}

/// Look for a Synaptics pad and, if there is one, switch it to absolute mode. `Ok(false)` is
/// not one (it is left as it was).
fn try_synaptics() -> Result<bool, &'static str> {
    if crate::boot::has_flag("nosynaptics") {
        note(format_args!("synaptics: off (nosynaptics)"));
        return Ok(false);
    }
    let plain = status(None)?;
    let id = status(Some(0))?;
    note(format_args!("status {plain:02x?}, synaptics identify {id:02x?}"));
    if !touchpad::is_synaptics(id) {
        // (A laptop whose pad is on I2C answers like a plain mouse, in a firmware's own order;
        // `i2chid` looks for that pad.)
        return Ok(false);
    }
    let (major, minor) = (id[2] & 0x0F, id[0]);
    let capabilities = status(Some(0x02))?;
    let extended = touchpad::Caps::has_extended(capabilities);
    let requests = touchpad::Caps::extended_queries(capabilities);
    let modes = status(Some(0x01))?;
    let model = status(Some(0x03))?;
    note(format_args!("synaptics {major}.{minor}: modes {modes:02x?} capabilities {capabilities:02x?} model {model:02x?} extended queries {requests}"));
    let mut ext_0c = None;
    if extended {
        for (q, name) in [(0x09, "ext 09"), (0x0A, "board id 0a"), (0x08, "resolution 08"), (0x0C, "ext 0c"), (0x0D, "max 0d"), (0x0F, "min 0f")] {
            let answer = status(Some(q))?;
            note(format_args!("  {name}: {answer:02x?}"));
            if q == 0x0C && requests >= 4 {
                ext_0c = Some(answer);
            }
        }
    }
    let caps = touchpad::Caps::from_queries(capabilities, ext_0c);
    // Absolute mode, high packet rate, the pad's own gestures off (ours replace them), and the
    // width of the contact in every packet (it tells the number of fingers).
    let mode = 0x80 | 0x40 | if major >= 4 { 0x04 } else { 0 } | if extended { 0x01 } else { 0 };
    sliced(mode)?;
    to_mouse(0xF3)?;
    to_mouse(0x14)?;
    note(format_args!("  absolute mode {mode:#04x}; {caps:?}"));
    let mut pad = Synaptics::new(caps);
    pad.gesture.set_tap(!crate::boot::has_flag("notap"));
    *DECODER.lock() = Decoder::Pad(pad);
    ID.store(0x47, Ordering::Relaxed);
    Ok(true)
}

fn configure_device() -> Result<(), &'static str> {
    to_mouse(0xF6)?; // defaults, reporting off
    PROBE.lock().clear();
    match try_synaptics() {
        Ok(true) => return to_mouse(0xF4),
        Ok(false) => {}
        // Whatever went wrong, carry on as with any mouse.
        Err(e) => note(format_args!("synaptics probe failed: {e}")),
    }
    to_mouse(0xF6)?;
    // Asking for these rates in turn switches a mouse with a wheel to four-byte packets.
    sample_rate(200)?;
    sample_rate(100)?;
    sample_rate(80)?;
    to_mouse(0xF2)?;
    let id = read()?;
    ID.store(u32::from(id), Ordering::Relaxed);
    *DECODER.lock() = Decoder::Mouse(Ps2Mouse::new(id == 3 || id == 4));
    sample_rate(100)?;
    to_mouse(0xF4) // report movement
}

fn start() -> Result<(), &'static str> {
    if crate::boot::has_flag("nomouse") {
        return Err("off (nomouse)");
    }
    CONFIGURING.store(true, Ordering::Release);
    let result = setup();
    CONFIGURING.store(false, Ordering::Release);
    // A key may have arrived meanwhile and left the interrupt line raised.
    drain();
    result
}

fn setup() -> Result<(), &'static str> {
    // SAFETY: the status port.
    if unsafe { inb(STATUS) } == 0xFF {
        return Err("no PS/2 controller");
    }
    command(0x20)?;
    drain_until_config();
    let config = read()?;
    // Interrupts off and the second port's clock on while we poll.
    command(0x60)?;
    data(config & !(0x01 | 0x02 | 0x20))?;
    command(0xA8)?; // enable the second port
    drain();
    let device = configure_device();
    // The keyboard's interrupt as it was; the pointer's only if there is one to hear.
    let mut restore = config & !0x20;
    if device.is_ok() {
        crate::apic::route_isa_irq(12, MOUSE_VECTOR, crate::keyboard::irq_cpu())?;
        restore |= 0x02;
    }
    command(0x60)?;
    data(restore)?;
    device
}

/// The configuration byte may sit behind bytes already waiting.
fn drain_until_config() {
    wait(OUTPUT_FULL, OUTPUT_FULL);
}

pub fn ensure_started() {
    let mut started = STARTED.lock();
    if started.is_none() {
        crate::idt::register(MOUSE_VECTOR, |_| service_controller());
        let result = start();
        match result {
            Ok(()) => crate::info!("mouse: PS/2 pointing device, id {}", ID.load(Ordering::Relaxed)),
            Err(e) => crate::warn!("mouse: {e}"),
        }
        *started = Some(result);
    }
}

pub fn report() -> alloc::string::String {
    let state = match *STARTED.lock() {
        None => "not looked for yet",
        Some(Ok(())) => "ready",
        Some(Err(e)) => e,
    };
    let mut out = alloc::format!("ps/2 pointer: {state}, id {}, {} bytes\n", ID.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed));
    match &*DECODER.lock() {
        Decoder::Pad(p) => {
            let _ = writeln!(out, "touchpad: synaptics, absolute mode; {} touches, {} stick packets; last x {} y {} z {} w {}", p.touches, p.stick_packets, p.last.x, p.last.y, p.last.z, p.last.w);
        }
        Decoder::Mouse(_) => out.push_str("touchpad: none (plain mouse protocol)\n"),
    }
    out.push_str(&PROBE.lock());
    out
}
