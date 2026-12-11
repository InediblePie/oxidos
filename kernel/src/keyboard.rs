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

pub fn push(c: u8) {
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

/// The keypad without the 0xE0 prefix (scancodes 0x47..=0x53): digits and operators.
const KEYPAD: [u8; 13] = *b"789-456+1230.";

fn handle_scancode(code: u8) {
    if code == 0xE0 {
        EXTENDED.store(true, Ordering::Relaxed);
        return;
    }
    let extended = EXTENDED.swap(false, Ordering::Relaxed);
    let (release, key) = (code & 0x80 != 0, code & 0x7F);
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
            for &b in extended_key(key) {
                push(b);
            }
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

pub fn init() -> Result<(), &'static str> {
    crate::idt::register(KEYBOARD_VECTOR, |_| {
        // SAFETY: PS/2 data port; reading acknowledges the byte.
        let code = unsafe { crate::arch::inb(0x60) };
        crate::entropy::add_event(u64::from(code));
        handle_scancode(code);
    });
    crate::apic::flush_ps2();
    crate::apic::route_isa_irq(1, KEYBOARD_VECTOR, crate::apic::lapic_id())
}
