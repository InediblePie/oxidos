//! The pointing device on the PS/2 controller's second port: a mouse, or a laptop's touchpad and
//! pointing stick, which speak the same protocol until a driver switches them to their own. It is
//! set up when `/dev/input` is first read, so a machine that never starts the GUI is left as the
//! firmware had it.

use crate::arch::{inb, outb};
use crate::sync::{IrqLock, Mutex};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use gfxabi::input::Ps2Mouse;

pub const MOUSE_VECTOR: u8 = 0x22;
const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const OUTPUT_FULL: u8 = 1;
const INPUT_FULL: u8 = 2;
const FROM_AUX: u8 = 0x20;
const ACK: u8 = 0xFA;

static DECODER: IrqLock<Ps2Mouse> = IrqLock::new(Ps2Mouse::new(false));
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
            let report = DECODER.lock().push(byte);
            if let Some(r) = report {
                crate::input::pointer(r);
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

fn configure_device() -> Result<(), &'static str> {
    to_mouse(0xF6)?; // defaults, reporting off
    // Asking for these rates in turn switches a mouse with a wheel to four-byte packets.
    sample_rate(200)?;
    sample_rate(100)?;
    sample_rate(80)?;
    to_mouse(0xF2)?;
    let id = read()?;
    ID.store(u32::from(id), Ordering::Relaxed);
    *DECODER.lock() = Ps2Mouse::new(id == 3 || id == 4);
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
    alloc::format!("ps/2 pointer: {state}, id {}, {} bytes\n", ID.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed))
}
