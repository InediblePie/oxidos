//! Sound (ADR 0028): the layer between programs and whatever plays.
//!
//! Every open of `/dev/audio` is a stream of 48 kHz stereo samples (`sound`). A mixer task adds
//! the streams into the ring the hardware is playing, a little ahead of where it is reading. A
//! [`Backend`] is only that ring: start, stop, where it reads, and write here. [`hda`] drives
//! Intel High Definition Audio.
//!
//! Nothing is touched at boot. The hardware is set up when a program first uses sound.

mod hda;

use crate::sync::{IrqLock, Mutex, SpinLock, WaitQueue};
use crate::vfs::{FileOps, POLL_WQ, Result};
use abi::{Errno, FileKind, Stat};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use sound::{CHANNELS, FRAME_BYTES, RATE, STREAM_FRAMES, Status, mix};

/// Frames mixed at a time.
const PERIOD: usize = 240;
/// How far ahead of the hardware the ring is filled: 40 ms, so a task that wakes a tick or two
/// late is not heard.
const LEAD: u64 = 1920;
/// How long a start waits for the lead to be there: a write arrives in pieces.
const START_WAIT_NS: u64 = 10_000_000;
/// The hardware is stopped after this long with nothing to play.
const IDLE_NS: u64 = 2_000_000_000;

/// What plays: a ring of stereo frames that the hardware reads over and over.
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    fn ring_frames(&self) -> usize;
    /// Start reading the ring from its first frame.
    fn start(&mut self) -> core::result::Result<(), &'static str>;
    fn stop(&mut self);
    /// The frame of the ring the hardware is at.
    fn position(&mut self) -> usize;
    /// Put `samples` (whole frames) at frame `at`; they do not run past the end of the ring.
    fn write(&mut self, at: usize, samples: &[i16]);
    /// Now and then while playing: notice headphones being plugged in or out.
    fn poll_jack(&mut self) {}
    /// Lines for `/sys/audio`.
    fn report(&mut self, out: &mut String);
}

/// One open `/dev/audio`.
struct Stream {
    /// Bytes waiting for the mixer.
    data: SpinLock<VecDeque<u8>>,
    /// Bytes `data` still has room for.
    room: AtomicUsize,
    written: AtomicU64,
    /// Frames the mixer has taken.
    taken: AtomicU64,
    /// The ring position (counted from the start of playing) just after its last frame.
    end: AtomicU64,
    /// The file is closed: play out what is left and forget it.
    closed: AtomicBool,
    wake: WaitQueue,
}

impl Stream {
    /// Frames taken that the hardware has not reached yet come off what has been played.
    fn played(&self) -> u64 {
        let taken = self.taken.load(Ordering::Acquire);
        let ahead = self.end.load(Ordering::Acquire).saturating_sub(HEARD.load(Ordering::Acquire));
        taken - ahead.min(taken)
    }
}

static DEVICES: SpinLock<Vec<crate::pci::Device>> = SpinLock::new(Vec::new());
static STREAMS: SpinLock<Vec<Arc<Stream>>> = SpinLock::new(Vec::new());
/// The hardware, once something has used it. `Err` says why there is none.
static OUTPUT: Mutex<Option<core::result::Result<Box<dyn Backend>, &'static str>>> = Mutex::new(None);
/// Frames the hardware has read since the current start of playing.
static HEARD: AtomicU64 = AtomicU64::new(0);
static PLAYING: AtomicBool = AtomicBool::new(false);
/// Set by writers to wake the mixer.
static WORK: AtomicBool = AtomicBool::new(false);
static MIXER: WaitQueue = WaitQueue::new();
static VOLUME: AtomicU32 = AtomicU32::new(70);
static MUTED: AtomicBool = AtomicBool::new(false);
static UNDERRUNS: AtomicU64 = AtomicU64::new(0);
/// Programs ask for the same files over and over: only the task needs starting once.
static STARTED: IrqLock<bool> = IrqLock::new(false);

/// Remember the sound controllers.
pub fn init(devs: &[crate::pci::Device]) {
    DEVICES.lock().extend(devs.iter().filter(|d| d.class == 0x04 && d.subclass == 0x03).copied());
}

/// Set the hardware up if that has not been done, and start the mixer.
fn ready() -> Result<()> {
    let mut output = OUTPUT.lock();
    if output.is_none() {
        let mut found: core::result::Result<Box<dyn Backend>, &'static str> = Err("no sound controller");
        if crate::boot::has_flag("noaudio") {
            found = Err("sound is off (noaudio)");
        } else {
            let devices = DEVICES.lock().clone();
            // A laptop may have a second controller for the screen's own speakers: take the one
            // that has an analog output.
            for d in devices {
                match hda::Hda::new(&d) {
                    Ok(h) => {
                        crate::info!("audio: {} on {:04x}:{:04x}", h.name(), d.vendor, d.device);
                        found = Ok(Box::new(h));
                        break;
                    }
                    Err(why) => {
                        crate::warn!("audio: {:04x}:{:04x}: {why}", d.vendor, d.device);
                        found = Err(why);
                    }
                }
            }
        }
        *output = Some(found);
    }
    let ok = matches!(output.as_ref(), Some(Ok(_)));
    drop(output);
    if !ok {
        return Err(Errno::NoEnt);
    }
    let start = {
        let mut started = STARTED.lock();
        !core::mem::replace(&mut *started, true)
    };
    if start {
        crate::sched::spawn("audio", mixer);
    }
    Ok(())
}

fn wake_mixer() {
    WORK.store(true, Ordering::Release);
    MIXER.wake_all();
}

/// Mix `PERIOD` frames. Says whether any stream had something to add.
fn mix_period(at: u64, out: &mut [i16; PERIOD * CHANNELS]) -> bool {
    let mut sums = [0i32; PERIOD * CHANNELS];
    let mut bytes = [0u8; PERIOD * FRAME_BYTES];
    let mut any = false;
    let streams: Vec<Arc<Stream>> = STREAMS.lock().clone();
    for s in &streams {
        let n = {
            let mut data = s.data.lock();
            let n = data.len().min(bytes.len()) / FRAME_BYTES * FRAME_BYTES;
            for (b, d) in bytes.iter_mut().zip(data.drain(..n)) {
                *b = d;
            }
            s.room.fetch_add(n, Ordering::AcqRel);
            n
        };
        if n == 0 {
            continue;
        }
        mix::add(&mut sums, &bytes[..n]);
        s.taken.fetch_add((n / FRAME_BYTES) as u64, Ordering::AcqRel);
        s.end.store(at + (n / FRAME_BYTES) as u64, Ordering::Release);
        any = true;
        s.wake.wake_all();
    }
    if any {
        POLL_WQ.wake_all();
    }
    let gain = if MUTED.load(Ordering::Relaxed) { 0 } else { mix::gain(VOLUME.load(Ordering::Relaxed)) };
    mix::finish(&sums, gain, out);
    any
}

/// Whether some stream has at least `frames` waiting, or has said all it will.
fn waiting(frames: usize) -> bool {
    STREAMS.lock().iter().any(|s| s.data.lock().len() >= frames * FRAME_BYTES || s.closed.load(Ordering::Acquire))
}

fn drop_finished_streams() {
    STREAMS.lock().retain(|s| !s.closed.load(Ordering::Acquire) || s.room.load(Ordering::Acquire) < STREAM_FRAMES * FRAME_BYTES);
}

/// The task that feeds the hardware.
fn mixer() {
    loop {
        MIXER.wait_until_uninterruptible(|| WORK.load(Ordering::Acquire));
        WORK.store(false, Ordering::Release);
        play();
        drop_finished_streams();
    }
}

/// Run the hardware until there has been nothing to play for a while.
fn play() {
    let ring = {
        let mut output = OUTPUT.lock();
        let Some(Ok(hw)) = output.as_mut() else { return };
        let ring = hw.ring_frames();
        // The ring still holds what was played last time.
        let silence = [0i16; PERIOD * CHANNELS];
        for at in (0..ring).step_by(PERIOD) {
            hw.write(at, &silence[..(ring - at).min(PERIOD) * CHANNELS]);
        }
        ring as u64
    };
    HEARD.store(0, Ordering::Release);
    for s in STREAMS.lock().iter() {
        s.end.store(0, Ordering::Release);
    }
    // Fill the lead before the hardware starts, so its first frame is sound and not silence.
    let deadline = crate::time::monotonic_ns() + START_WAIT_NS;
    while !waiting(LEAD as usize) && crate::time::monotonic_ns() < deadline {
        crate::sched::yield_now();
    }
    let mut mixed = 0u64;
    let mut heard = 0u64;
    let mut last_position = 0;
    let mut running = false;
    let mut last_sound = crate::time::monotonic_ns();
    let mut jack_checked = 0;
    let mut out = [0i16; PERIOD * CHANNELS];
    loop {
        {
            let mut output = OUTPUT.lock();
            let Some(Ok(hw)) = output.as_mut() else { return };
            if running {
                let position = hw.position() as u64 % ring;
                heard += (position + ring - last_position) % ring;
                last_position = position;
                HEARD.store(heard, Ordering::Release);
                if mixed < heard {
                    // Too late: what the hardware has passed is lost.
                    UNDERRUNS.fetch_add(1, Ordering::Relaxed);
                    mixed = heard.next_multiple_of(PERIOD as u64);
                }
            }
            while mixed + PERIOD as u64 <= heard + LEAD {
                // A stream that has less than a period may only be late: with half the lead still
                // ahead, wait for the rest rather than put silence into the middle of it.
                if mixed >= heard + LEAD / 2 && !waiting(PERIOD) {
                    break;
                }
                if mix_period(mixed, &mut out) {
                    last_sound = crate::time::monotonic_ns();
                }
                // The ring is a whole number of periods, so one never wraps.
                hw.write((mixed % ring) as usize, &out);
                mixed += PERIOD as u64;
            }
            let now = crate::time::monotonic_ns();
            if !running {
                if let Err(why) = hw.start() {
                    crate::warn!("audio: {why}");
                    return;
                }
                running = true;
                PLAYING.store(true, Ordering::Release);
            }
            if now.saturating_sub(jack_checked) > 500_000_000 {
                hw.poll_jack();
                jack_checked = now;
            }
            if now.saturating_sub(last_sound) > IDLE_NS {
                hw.stop();
                PLAYING.store(false, Ordering::Release);
                HEARD.store(u64::MAX, Ordering::Release);
                return;
            }
        }
        drop_finished_streams();
        crate::sched::sleep_ms(5);
    }
}

struct AudioFile {
    stream: Arc<Stream>,
    nonblock: AtomicBool,
}

/// `/dev/audio`.
pub fn open() -> Arc<dyn FileOps> {
    // Without hardware the file still opens; writing says what is wrong.
    let stream = Arc::new(Stream {
        data: SpinLock::new(VecDeque::new()),
        room: AtomicUsize::new(STREAM_FRAMES * FRAME_BYTES),
        written: AtomicU64::new(0),
        taken: AtomicU64::new(0),
        end: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        wake: WaitQueue::new(),
    });
    Arc::new(AudioFile { stream, nonblock: AtomicBool::new(false) })
}

fn char_stat() -> Stat {
    Stat { kind: FileKind::Char as u32, mode: 0o666, nlink: 1, ..Stat::default() }
}

impl FileOps for AudioFile {
    fn write(&self, buf: &[u8]) -> Result<usize> {
        ready()?;
        let s = &self.stream;
        {
            let mut streams = STREAMS.lock();
            if !streams.iter().any(|o| Arc::ptr_eq(o, s)) {
                streams.push(s.clone());
            }
        }
        let mut done = 0;
        while done < buf.len() {
            let n = {
                let mut data = s.data.lock();
                let n = s.room.load(Ordering::Acquire).min(buf.len() - done);
                data.extend(&buf[done..done + n]);
                s.room.fetch_sub(n, Ordering::AcqRel);
                n
            };
            if n > 0 {
                done += n;
                wake_mixer();
                continue;
            }
            if self.nonblock.load(Ordering::Relaxed) {
                if done == 0 {
                    return Err(Errno::Again);
                }
                break;
            }
            if !s.wake.wait_until(|| s.room.load(Ordering::Acquire) > 0) {
                if done == 0 {
                    return Err(Errno::Intr);
                }
                break;
            }
        }
        s.written.fetch_add(done as u64, Ordering::AcqRel);
        Ok(done)
    }

    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.len() < Status::SIZE {
            return Err(Errno::Inval);
        }
        ready()?;
        let s = &self.stream;
        let status = Status {
            written: s.written.load(Ordering::Acquire) / FRAME_BYTES as u64,
            played: s.played(),
            space: (s.room.load(Ordering::Acquire) / FRAME_BYTES) as u64,
            rate: RATE,
            channels: CHANNELS as u32,
        };
        buf[..Status::SIZE].copy_from_slice(&status.encode());
        Ok(Status::SIZE)
    }

    fn poll(&self, events: u16) -> u16 {
        let mut ready = events & abi::poll::IN;
        if self.stream.room.load(Ordering::Acquire) >= PERIOD * FRAME_BYTES {
            ready |= events & abi::poll::OUT;
        }
        ready
    }

    fn status_flags(&self) -> u32 {
        if self.nonblock.load(Ordering::Relaxed) { abi::open::NONBLOCK } else { 0 }
    }

    fn set_status_flags(&self, flags: u32) -> Result<()> {
        self.nonblock.store(flags & abi::open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }

    fn stat(&self) -> Result<Stat> {
        Ok(char_stat())
    }
}

impl Drop for AudioFile {
    fn drop(&mut self) {
        // This may run under a spin lock: only mark it.
        self.stream.closed.store(true, Ordering::Release);
    }
}

/// `/dev/audioctl`: write `volume N`, `mute on` or `mute off`.
pub fn control(text: &str) -> Result<()> {
    let mut words = text.split_whitespace();
    match (words.next(), words.next()) {
        (Some("volume"), Some(n)) => VOLUME.store(n.parse::<u32>().map_err(|_| Errno::Inval)?.min(100), Ordering::Relaxed),
        (Some("mute"), Some("on")) => MUTED.store(true, Ordering::Relaxed),
        (Some("mute"), Some("off")) => MUTED.store(false, Ordering::Relaxed),
        _ => return Err(Errno::Inval),
    }
    Ok(())
}

/// What reading `/dev/audioctl` says.
pub fn settings() -> String {
    let mute = if MUTED.load(Ordering::Relaxed) { "on" } else { "off" };
    alloc::format!("volume {}\nmute {mute}\n", VOLUME.load(Ordering::Relaxed))
}

/// `/sys/audio`. Sets the hardware up, so that looking is enough to check a new machine.
pub fn report() -> String {
    let _ = ready();
    let mut out = settings();
    let _ = writeln!(
        out,
        "playing {}\nframes_heard {}\nstreams {}\nunderruns {}",
        PLAYING.load(Ordering::Acquire),
        if PLAYING.load(Ordering::Acquire) { HEARD.load(Ordering::Acquire) } else { 0 },
        STREAMS.lock().len(),
        UNDERRUNS.load(Ordering::Relaxed)
    );
    match OUTPUT.lock().as_mut() {
        Some(Ok(hw)) => hw.report(&mut out),
        Some(Err(why)) => {
            let _ = writeln!(out, "no sound: {why}");
        }
        None => out.push_str("not set up\n"),
    }
    out
}
