//! Local sockets (`socketpair`): two connected endpoints carrying bytes (`STREAM`) or messages
//! (`SEQPACKET`), and open files along with them (ADR 0027). There are no names to bind or
//! connect to: a pair is made, and ends travel by inheritance or in a message.
//!
//! Passing a file in a message keeps it open while the message is queued. To keep a socket from
//! holding itself open for ever, a message is refused if it would close a loop: if the endpoint
//! it is queued for is among the sockets passed, or is held by their queues, however deeply.

use super::*;
use crate::sync::{IrqLock, SpinLock, WaitQueue};
use abi::sock;
use alloc::collections::{BTreeSet, VecDeque};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Bytes a direction holds before the sender waits (also the largest message).
pub const CAPACITY: usize = 64 * 1024;
/// What a message costs beyond its bytes, so that empty ones are bounded too.
const PACKET_COST: usize = 64;

pub type Files = Vec<Arc<dyn FileOps>>;

struct Packet {
    data: Vec<u8>,
    /// Bytes of `data` already received (streams only).
    off: usize,
    files: Files,
}

impl Packet {
    fn cost(&self) -> usize {
        self.data.len() - self.off + PACKET_COST + self.files.len() * 8
    }
}

/// What one endpoint has yet to receive.
#[derive(Default)]
struct Queue {
    packets: VecDeque<Packet>,
    used: usize,
    /// Nothing more will arrive: the sender is gone or has shut down writing.
    ended: bool,
    /// The receiver is gone or has shut down reading: sending fails.
    refused: bool,
    /// The sender's endpoint has been closed.
    hung_up: bool,
}

impl Queue {
    fn room(&self, cost: usize) -> bool {
        self.used == 0 || self.used + cost <= CAPACITY + PACKET_COST
    }
}

struct Pair {
    seqpacket: bool,
    /// `queue[i]` is what endpoint `i` receives.
    queue: [IrqLock<Queue>; 2],
    readable: [WaitQueue; 2],
    writable: [WaitQueue; 2],
    /// `SHUT_WR` was called on endpoint `i`.
    shut_wr: [AtomicBool; 2],
}

pub struct UnixSocket {
    pair: Arc<Pair>,
    side: usize,
    nonblock: AtomicBool,
    rcv_timeout_ms: AtomicU64,
    snd_timeout_ms: AtomicU64,
}

/// Most sockets one message's check will look through before giving up and refusing it.
const MAX_WALK: usize = 1024;

/// Serialises messages that carry files, so the check for cycles and the insertion are one step.
static PASSING: SpinLock<()> = SpinLock::new(());

pub fn pair(seqpacket: bool, nonblock: bool) -> (Arc<UnixSocket>, Arc<UnixSocket>) {
    let pair = Arc::new(Pair {
        seqpacket,
        queue: [IrqLock::new(Queue::default()), IrqLock::new(Queue::default())],
        readable: [WaitQueue::new(), WaitQueue::new()],
        writable: [WaitQueue::new(), WaitQueue::new()],
        shut_wr: [AtomicBool::new(false), AtomicBool::new(false)],
    });
    let end = |side| {
        Arc::new(UnixSocket {
            pair: pair.clone(),
            side,
            nonblock: AtomicBool::new(nonblock),
            rcv_timeout_ms: AtomicU64::new(0),
            snd_timeout_ms: AtomicU64::new(0),
        })
    };
    (end(0), end(1))
}

/// What a `recv` got.
pub struct Received {
    pub len: usize,
    pub files: Files,
    /// The message was longer than the buffer.
    pub truncated: bool,
}

fn deadline(ms: u64) -> u64 {
    if ms == 0 { u64::MAX } else { crate::time::ticks() + ms.div_ceil(10) }
}

impl UnixSocket {
    pub fn seqpacket(&self) -> bool {
        self.pair.seqpacket
    }

    fn peer(&self) -> usize {
        self.side ^ 1
    }

    /// Wait on `wq` until `cond`, or fail as `Again`/`Intr`.
    fn wait(&self, wq: &WaitQueue, until: u64, cond: impl FnMut() -> bool) -> Result<()> {
        match wq.wait_until_deadline(cond, until) {
            crate::sync::WaitResult::Ready => Ok(()),
            crate::sync::WaitResult::TimedOut => Err(Errno::Again),
            crate::sync::WaitResult::Killed => Err(Errno::Intr),
        }
    }

    /// Queue `data` (and `files`) for the peer. A stream may take less than all of it; a
    /// message goes in whole or not at all.
    pub fn send(&self, data: &[u8], files: Files, dontwait: bool) -> Result<usize> {
        let p = &*self.pair;
        let to = self.peer();
        if p.seqpacket {
            if data.len() > CAPACITY {
                return Err(Errno::MsgSize);
            }
        } else if data.is_empty() {
            // Files travel with bytes: a stream has nothing else to attach them to.
            return if files.is_empty() { Ok(0) } else { Err(Errno::Inval) };
        }
        let nonblock = dontwait || self.nonblock.load(Ordering::Relaxed);
        let until = deadline(self.snd_timeout_ms.load(Ordering::Relaxed));
        let mut files = Some(files);
        let mut done = 0;
        loop {
            if p.shut_wr[self.side].load(Ordering::Relaxed) {
                return Err(Errno::Pipe);
            }
            let want = if p.seqpacket { data.len() + PACKET_COST } else { PACKET_COST + 1 };
            {
                let passing = files.as_ref().is_some_and(|f| !f.is_empty());
                // Declared before the lock, so that what the check held is let go after it.
                let mut held = Vec::new();
                let _order = passing.then(|| PASSING.lock());
                if passing {
                    self.check_passable(files.as_deref().unwrap_or_default(), &mut held)?;
                }
                let mut q = p.queue[to].lock();
                if q.refused {
                    return if done > 0 { Ok(done) } else { Err(Errno::Pipe) };
                }
                if q.room(want) {
                    let n = if p.seqpacket {
                        data.len()
                    } else {
                        (CAPACITY - q.used.min(CAPACITY - 1)).min(data.len() - done)
                    };
                    let packet = Packet { data: data[done..done + n].to_vec(), off: 0, files: files.take().unwrap_or_default() };
                    q.used += packet.cost();
                    q.packets.push_back(packet);
                    done += n;
                    drop(q);
                    p.readable[to].wake_all();
                    POLL_WQ.wake_all();
                    if done >= data.len() {
                        return Ok(done);
                    }
                    continue;
                }
            }
            if nonblock {
                return if done > 0 { Ok(done) } else { Err(Errno::Again) };
            }
            if let Err(e) = self.wait(&p.writable[to], until, || {
                let q = p.queue[to].lock();
                q.refused || q.room(want)
            }) {
                return if done > 0 { Ok(done) } else { Err(e) };
            }
        }
    }

    /// Refuse files that would let a socket keep itself open (see the top of this file). The
    /// sockets found in queues are left in `held` for the caller to drop outside the locks.
    /// Only a sender adds to what a queue holds, and it has `PASSING`, so the answer stays true.
    fn check_passable(&self, files: &[Arc<dyn FileOps>], held: &mut Vec<Arc<dyn FileOps>>) -> Result<()> {
        let to = (Arc::as_ptr(&self.pair), self.peer());
        let mut seen = BTreeSet::new();
        held.extend(files.iter().filter(|f| f.unix().is_some()).cloned());
        let mut next = 0;
        while next < held.len() {
            let file = held[next].clone();
            next += 1;
            let Some(s) = file.unix() else { continue };
            let end = (Arc::as_ptr(&s.pair), s.side);
            if end == to {
                return Err(Errno::Loop);
            }
            if seen.insert(end) {
                if seen.len() > MAX_WALK {
                    return Err(Errno::Loop);
                }
                let q = s.pair.queue[s.side].lock();
                held.extend(q.packets.iter().flat_map(|p| &p.files).filter(|f| f.unix().is_some()).cloned());
            }
        }
        Ok(())
    }

    /// Take the next message (or, on a stream, up to `out.len()` bytes). 0 bytes and no files
    /// is the end.
    pub fn recv(&self, out: &mut [u8], peek: bool, dontwait: bool) -> Result<Received> {
        let p = &*self.pair;
        let at = self.side;
        let nonblock = dontwait || self.nonblock.load(Ordering::Relaxed);
        let until = deadline(self.rcv_timeout_ms.load(Ordering::Relaxed));
        let nothing = |len| Received { len, files: Vec::new(), truncated: false };
        if out.is_empty() && !p.seqpacket {
            return Ok(nothing(0));
        }
        loop {
            // Files and packets leave the queue under the lock but are dropped after it.
            let mut spent: Vec<Packet> = Vec::new();
            let got = {
                let mut q = p.queue[at].lock();
                if q.packets.is_empty() {
                    q.ended.then(|| nothing(0))
                } else if peek {
                    let first = &q.packets[0];
                    let data = &first.data[first.off..];
                    let n = data.len().min(out.len());
                    out[..n].copy_from_slice(&data[..n]);
                    Some(Received { len: n, files: Vec::new(), truncated: p.seqpacket && n < data.len() })
                } else if p.seqpacket {
                    let mut packet = q.packets.pop_front().expect("checked non-empty");
                    q.used -= packet.cost();
                    let n = packet.data.len().min(out.len());
                    out[..n].copy_from_slice(&packet.data[..n]);
                    let truncated = n < packet.data.len();
                    let files = core::mem::take(&mut packet.files);
                    spent.push(packet);
                    Some(Received { len: n, files, truncated })
                } else {
                    let mut n = 0;
                    let mut files = Vec::new();
                    while n < out.len() {
                        let Some(front) = q.packets.front_mut() else { break };
                        // A receive stops in front of the next files, which go with the next one.
                        if n > 0 && !front.files.is_empty() {
                            break;
                        }
                        if files.is_empty() {
                            files = core::mem::take(&mut front.files);
                            q.used -= files.len() * 8;
                        }
                        let front = q.packets.front_mut().expect("still there");
                        let take = (front.data.len() - front.off).min(out.len() - n);
                        out[n..n + take].copy_from_slice(&front.data[front.off..front.off + take]);
                        front.off += take;
                        n += take;
                        let finished = front.off == front.data.len();
                        q.used -= take;
                        if finished {
                            q.used -= PACKET_COST;
                            spent.extend(q.packets.pop_front());
                        }
                    }
                    Some(Received { len: n, files, truncated: false })
                }
            };
            drop(spent);
            if let Some(r) = got {
                if !peek {
                    p.writable[at].wake_all();
                    POLL_WQ.wake_all();
                }
                return Ok(r);
            }
            if nonblock {
                return Err(Errno::Again);
            }
            self.wait(&p.readable[at], until, || {
                let q = p.queue[at].lock();
                !q.packets.is_empty() || q.ended
            })?;
        }
    }

    pub fn shutdown(&self, how: u64) -> Result<()> {
        let p = &*self.pair;
        let (rd, wr) = match how {
            sock::SHUT_RD => (true, false),
            sock::SHUT_WR => (false, true),
            sock::SHUT_RDWR => (true, true),
            _ => return Err(Errno::Inval),
        };
        if rd {
            let gone = {
                let mut q = p.queue[self.side].lock();
                q.ended = true;
                q.refused = true;
                q.used = 0;
                core::mem::take(&mut q.packets)
            };
            reap(gone);
            p.readable[self.side].wake_all();
            p.writable[self.side].wake_all();
        }
        if wr {
            p.shut_wr[self.side].store(true, Ordering::Relaxed);
            p.queue[self.peer()].lock().ended = true;
            p.readable[self.peer()].wake_all();
        }
        POLL_WQ.wake_all();
        Ok(())
    }

    pub fn set_timeout(&self, receive: bool, ms: u64) {
        if receive { &self.rcv_timeout_ms } else { &self.snd_timeout_ms }.store(ms, Ordering::Relaxed);
    }

    pub fn timeout(&self, receive: bool) -> u64 {
        if receive { &self.rcv_timeout_ms } else { &self.snd_timeout_ms }.load(Ordering::Relaxed)
    }
}

/// Messages that will never be received. Dropping their files may drop more sockets with queued
/// files, so they are drained from a list instead of recursing down the chain on the stack.
fn reap(packets: VecDeque<Packet>) {
    static DEAD: IrqLock<Vec<Arc<dyn FileOps>>> = IrqLock::new(Vec::new());
    static DRAINING: AtomicBool = AtomicBool::new(false);
    for p in packets {
        DEAD.lock().extend(p.files);
    }
    loop {
        if DRAINING.swap(true, Ordering::Acquire) {
            return; // whoever is draining takes these too
        }
        loop {
            let next = DEAD.lock().pop();
            match next {
                Some(file) => drop(file),
                None => break,
            }
        }
        DRAINING.store(false, Ordering::Release);
        if DEAD.lock().is_empty() {
            return;
        }
    }
}

impl FileOps for UnixSocket {
    fn read(&self, out: &mut [u8]) -> Result<usize> {
        // Files that arrive with a plain read are closed.
        let r = self.recv(out, false, false)?;
        Ok(r.len)
    }
    fn write(&self, data: &[u8]) -> Result<usize> {
        self.send(data, Vec::new(), false)
    }
    fn stat(&self) -> Result<Stat> {
        Ok(Stat { kind: FileKind::Socket as u32, mode: 0o600, nlink: 1, ..Default::default() })
    }
    fn poll(&self, _events: u16) -> u16 {
        let mut r = 0;
        {
            let q = self.pair.queue[self.side].lock();
            if !q.packets.is_empty() || q.ended {
                r |= abi::poll::IN;
            }
            if q.hung_up {
                r |= abi::poll::HUP;
            }
        }
        let q = self.pair.queue[self.peer()].lock();
        // Writable when a small message would fit, or when writing would fail at once.
        if q.refused || q.used + PACKET_COST < CAPACITY / 2 {
            r |= abi::poll::OUT;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        if self.nonblock.load(Ordering::Relaxed) { open::NONBLOCK } else { 0 }
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.nonblock.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
    fn message_size(&self) -> Option<usize> {
        self.pair.seqpacket.then_some(CAPACITY)
    }
    fn unix(&self) -> Option<&UnixSocket> {
        Some(self)
    }
}

impl Drop for UnixSocket {
    fn drop(&mut self) {
        let p = &*self.pair;
        let gone = {
            let mut q = p.queue[self.side].lock();
            q.refused = true;
            q.ended = true;
            q.used = 0;
            core::mem::take(&mut q.packets)
        };
        {
            let mut q = p.queue[self.peer()].lock();
            q.ended = true;
            q.hung_up = true;
        }
        p.writable[self.side].wake_all();
        p.readable[self.peer()].wake_all();
        POLL_WQ.wake_all();
        reap(gone);
    }
}
