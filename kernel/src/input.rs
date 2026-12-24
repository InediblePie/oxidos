//! `/dev/input` (ADR 0024): while a program holds it, the keyboard goes to it instead of the
//! console, and it gets the pointer's movements and buttons. The events are `gfxabi::input`.
//! Producers are interrupt handlers and the USB tasks.

use crate::sync::{IrqLock, WaitQueue};
use crate::vfs::{FileOps, POLL_WQ, Result};
use abi::{Errno, FileKind, Stat, open::NONBLOCK};
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use gfxabi::input::{Event, Report, kind};

const QUEUE: usize = 512;

struct Ring {
    events: [Event; QUEUE],
    head: usize,
    len: usize,
    /// Buttons as last reported.
    buttons: u8,
}

impl Ring {
    fn push(&mut self, e: Event) {
        // A reader that lags sees one large movement, not a queue of small ones.
        if e.kind == kind::MOTION && self.len > 0 {
            let last = &mut self.events[(self.head + self.len - 1) % QUEUE];
            if last.kind == kind::MOTION {
                last.x = last.x.saturating_add(e.x);
                last.y = last.y.saturating_add(e.y);
                return;
            }
        }
        // The same for a scroll gesture's pieces.
        if e.kind == kind::SCROLL_SMOOTH && self.len > 0 {
            let last = &mut self.events[(self.head + self.len - 1) % QUEUE];
            if last.kind == kind::SCROLL_SMOOTH {
                last.y = last.y.saturating_add(e.y);
                return;
            }
        }
        if self.len < QUEUE {
            self.events[(self.head + self.len) % QUEUE] = e;
            self.len += 1;
        }
    }

    fn pop(&mut self) -> Option<Event> {
        (self.len > 0).then(|| {
            let e = self.events[self.head];
            self.head = (self.head + 1) % QUEUE;
            self.len -= 1;
            e
        })
    }
}

static RING: IrqLock<Ring> = IrqLock::new(Ring { events: [Event { kind: 0, code: 0, x: 0, y: 0 }; QUEUE], head: 0, len: 0, buttons: 0 });
/// The file that holds the input (0 = the console).
static OWNER: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);
static WQ: WaitQueue = WaitQueue::new();
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);
static KEYS_SEEN: AtomicU32 = AtomicU32::new(0);
static REPORTS_SEEN: AtomicU32 = AtomicU32::new(0);

pub fn grabbed() -> bool {
    OWNER.load(Ordering::Acquire) != 0
}

/// Give the keyboard back to the console, whoever has it (Ctrl-Alt-Esc).
pub fn release() {
    OWNER.store(0, Ordering::Release);
    wake();
}

fn wake() {
    WQ.wake_all();
    POLL_WQ.wake_all();
}

/// A typed byte. False if nobody holds the input: it is the console's.
pub fn key(byte: u8) -> bool {
    if !grabbed() {
        return false;
    }
    KEYS_SEEN.fetch_add(1, Ordering::Relaxed);
    let mut ring = RING.lock();
    ring.push(Event { kind: kind::KEY, code: u32::from(byte), x: 0, y: 0 });
    PENDING.store(ring.len, Ordering::Release);
    drop(ring);
    wake();
    true
}

/// A mouse or touchpad report.
pub fn pointer(r: Report) {
    REPORTS_SEEN.fetch_add(1, Ordering::Relaxed);
    if !grabbed() {
        return;
    }
    let mut ring = RING.lock();
    if r.dx != 0 || r.dy != 0 {
        ring.push(Event { kind: kind::MOTION, code: 0, x: r.dx, y: r.dy });
    }
    for button in 0..3 {
        let now = r.buttons >> button & 1;
        if now != ring.buttons >> button & 1 {
            ring.push(Event { kind: kind::BUTTON, code: button, x: i32::from(now), y: 0 });
        }
    }
    ring.buttons = r.buttons;
    if r.wheel != 0 {
        ring.push(Event { kind: kind::SCROLL, code: 0, x: 0, y: r.wheel });
    }
    if r.scroll != 0 {
        ring.push(Event { kind: kind::SCROLL_SMOOTH, code: 0, x: 0, y: r.scroll });
    }
    PENDING.store(ring.len, Ordering::Release);
    drop(ring);
    wake();
}

struct InputFile {
    id: u64,
    nonblock: AtomicBool,
}

/// Opening takes the input, if it is free; reads fail with `Again` for whoever did not get it.
pub fn open() -> Arc<dyn FileOps> {
    let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    if OWNER.compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        let mut ring = RING.lock();
        (ring.head, ring.len, ring.buttons) = (0, 0, 0);
        PENDING.store(0, Ordering::Release);
    }
    Arc::new(InputFile { id, nonblock: AtomicBool::new(false) })
}

impl InputFile {
    fn owns(&self) -> bool {
        OWNER.load(Ordering::Acquire) == self.id
    }
}

impl FileOps for InputFile {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Event::SIZE {
            return Err(Errno::Inval);
        }
        // Not at boot: a mouse is looked for when one is first wanted.
        crate::mouse::ensure_started();
        crate::i2chid::ensure_started();
        loop {
            if !self.owns() {
                return Err(Errno::Again);
            }
            let mut n = 0;
            {
                let mut ring = RING.lock();
                while n + Event::SIZE <= buf.len() {
                    let Some(e) = ring.pop() else { break };
                    buf[n..n + Event::SIZE].copy_from_slice(&e.to_bytes());
                    n += Event::SIZE;
                }
                PENDING.store(ring.len, Ordering::Release);
            }
            if n > 0 {
                return Ok(n);
            }
            if self.nonblock.load(Ordering::Relaxed) {
                return Err(Errno::Again);
            }
            if !WQ.wait_until(|| PENDING.load(Ordering::Acquire) > 0 || !self.owns()) {
                return Err(Errno::Intr);
            }
        }
    }

    fn poll(&self, _events: u16) -> u16 {
        if PENDING.load(Ordering::Acquire) > 0 { abi::poll::IN } else { 0 }
    }

    fn status_flags(&self) -> u32 {
        if self.nonblock.load(Ordering::Relaxed) { NONBLOCK } else { 0 }
    }

    fn set_status_flags(&self, flags: u32) -> Result<()> {
        self.nonblock.store(flags & NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }

    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Char as u32, mode: 0o600, nlink: 1, ..Stat::default() })
    }
}

impl Drop for InputFile {
    fn drop(&mut self) {
        // Only atomics and interrupt-safe wake-ups: this may run under a spin lock.
        if OWNER.compare_exchange(self.id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            wake();
        }
    }
}

/// `/sys/input`.
pub fn report() -> String {
    alloc::format!(
        "grabbed: {}\nkeys while grabbed: {}\npointer reports: {}\n{}",
        grabbed(),
        KEYS_SEEN.load(Ordering::Relaxed),
        REPORTS_SEEN.load(Ordering::Relaxed),
        crate::mouse::report() + &crate::i2chid::report()
    )
}
