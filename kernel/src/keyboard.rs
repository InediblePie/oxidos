//! PS/2 keyboard (scancode set 1, US layout) feeding a lock-free input queue.
//! Ctrl, Alt, Caps Lock and the navigation keys work as on a serial terminal: Ctrl-letter gives
//! the control code, arrows/Home/End/Delete/PgUp/PgDn give VT100 escape sequences, Alt
//! prefixes `ESC`.
//! Producers call `push` (serialised); consumers call `pop`.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const KEYBOARD_VECTOR: u8 = 0x21;
const QUEUE_SIZE: usize = 4096;

static QUEUE: [core::sync::atomic::AtomicU8; QUEUE_SIZE] =
    [const { core::sync::atomic::AtomicU8::new(0) }; QUEUE_SIZE];
static HEAD: AtomicUsize = AtomicUsize::new(0); // next write
static TAIL: AtomicUsize = AtomicUsize::new(0); // next read
static SHIFT: AtomicBool = AtomicBool::new(false);
static CTRL: AtomicBool = AtomicBool::new(false);
static ALT: AtomicBool = AtomicBool::new(false);
static CAPS: AtomicBool = AtomicBool::new(false);
/// The previous byte was the 0xE0 prefix of an extended key.
static EXTENDED: AtomicBool = AtomicBool::new(false);

const MAP: [u8; 58] = *b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const MAP_SHIFT: [u8; 58] = *b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

/// Producers: PS/2 and serial IRQ handlers (BSP) and the USB keyboard task (any CPU).
static PUSH_LOCK: crate::sync::IrqLock<()> = crate::sync::IrqLock::new(());

/// A byte typed on a keyboard: to whoever holds `/dev/input`, else to the console.
pub fn push(c: u8) {
    if !crate::input::key(c) {
        push_console(c);
    }
}

/// A byte for the console (the serial line's always are).
pub fn push_console(c: u8) {
    let _g = PUSH_LOCK.lock();
    let head = HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % QUEUE_SIZE;
    if next == TAIL.load(Ordering::Acquire) {
        return; // full: drop the key
    }
    QUEUE[head].store(c, Ordering::Relaxed);
    HEAD.store(next, Ordering::Release);
    crate::vfs::tty::notify();
}

pub fn pop_is_empty() -> bool {
    TAIL.load(Ordering::Relaxed) == HEAD.load(Ordering::Acquire)
}

/// Take the next typed ASCII byte, if any.
pub fn pop() -> Option<u8> {
    let tail = TAIL.load(Ordering::Relaxed);
    if tail == HEAD.load(Ordering::Acquire) {
        return None;
    }
    let c = QUEUE[tail].load(Ordering::Relaxed);
    TAIL.store((tail + 1) % QUEUE_SIZE, Ordering::Release);
    Some(c)
}

/// Escape sequence of an extended (0xE0-prefixed) key, as a VT100/xterm sends it.
fn extended_key(code: u8) -> &'static [u8] {
    match code {
        0x48 => b"\x1b[A",
        0x50 => b"\x1b[B",
        0x4D => b"\x1b[C",
        0x4B => b"\x1b[D",
        0x47 => b"\x1b[H",
        0x4F => b"\x1b[F",
        0x52 => b"\x1b[2~",
        0x53 => b"\x1b[3~",
        0x49 => b"\x1b[5~",
        0x51 => b"\x1b[6~",
        0x1C => b"\n", // keypad Enter
        0x35 => b"/",  // keypad /
        _ => b"",
    }
}

/// A navigation key's sequence, with Shift and Ctrl as xterm sends them: `ESC [ 1 ; m A` for
/// an arrow, `ESC [ 3 ; m ~` for the others, `m` being 1 plus 1 for Shift and 4 for Ctrl.
fn push_navigation(sequence: &[u8], modifiers: u8) {
    let push_all = |bytes: &[u8]| bytes.iter().for_each(|&b| push(b));
    match sequence {
        [0x1b, b'[', last] if modifiers > 1 => push_all(&[0x1b, b'[', b'1', b';', b'0' + modifiers, *last]),
        [0x1b, b'[', number, b'~'] if modifiers > 1 => push_all(&[0x1b, b'[', *number, b';', b'0' + modifiers, b'~']),
        _ => push_all(sequence),
    }
}

/// The keypad without the 0xE0 prefix (scancodes 0x47..=0x53): digits and operators.
const KEYPAD: [u8; 13] = *b"789-456+1230.";

/// Ctrl-Alt-Esc: take the screen and keyboard back from a program that holds them. False if
/// none does.
pub fn emergency() -> bool {
    if !crate::input::grabbed() {
        return false;
    }
    crate::input::release();
    crate::gpu::force_release();
    true
}

/// One byte from the PS/2 keyboard.
pub fn scancode(code: u8) {
    if code == 0xE0 {
        EXTENDED.store(true, Ordering::Relaxed);
        return;
    }
    let extended = EXTENDED.swap(false, Ordering::Relaxed);
    let (release, key) = (code & 0x80 != 0, code & 0x7F);
    if key == 0x01 && !release && CTRL.load(Ordering::Relaxed) && ALT.load(Ordering::Relaxed) && emergency() {
        return;
    }
    match key {
        // Extended 0x2A/0x36 are "fake shifts" some keyboards wrap around navigation keys.
        0x2A | 0x36 if !extended => SHIFT.store(!release, Ordering::Relaxed),
        0x2A | 0x36 => {}
        0x1D => CTRL.store(!release, Ordering::Relaxed),
        0x38 => ALT.store(!release, Ordering::Relaxed),
        _ if release => {}
        0x3A => {
            CAPS.fetch_xor(true, Ordering::Relaxed);
        }
        _ if extended => {
            let sequence = extended_key(key);
            let modifiers = 1 + u8::from(SHIFT.load(Ordering::Relaxed)) + 4 * u8::from(CTRL.load(Ordering::Relaxed));
            push_navigation(sequence, modifiers);
        }
        0x47..=0x53 => push(KEYPAD[(key - 0x47) as usize]),
        c if c < 58 => {
            let letter = MAP[c as usize].is_ascii_lowercase();
            let shift = SHIFT.load(Ordering::Relaxed) ^ (letter && CAPS.load(Ordering::Relaxed));
            let mut ascii = if shift { MAP_SHIFT[c as usize] } else { MAP[c as usize] };
            if ascii == 0 {
                return;
            }
            if CTRL.load(Ordering::Relaxed) {
                ascii = match ascii {
                    b'a'..=b'z' | b'A'..=b'Z' => (ascii.to_ascii_lowercase() - b'a') + 1,
                    b'[' | b'\\' | b']' | b'^' | b'_' => ascii - 0x40,
                    b'?' => 0x7f,
                    c => c,
                };
            }
            if ALT.load(Ordering::Relaxed) {
                push(0x1b);
            }
            push(ascii);
        }
        _ => {} // function keys and the rest are not mapped
    }
}

/// The CPU the controller's interrupts go to.
static IRQ_CPU: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn irq_cpu() -> u32 {
    IRQ_CPU.load(Ordering::Relaxed)
}

pub fn init() -> Result<(), &'static str> {
    crate::idt::register(KEYBOARD_VECTOR, |_| crate::mouse::service_controller());
    crate::apic::flush_ps2();
    IRQ_CPU.store(crate::apic::lapic_id(), Ordering::Relaxed);
    crate::apic::route_isa_irq(1, KEYBOARD_VECTOR, irq_cpu())
}
