//! Anonymous pipes: a bounded byte queue with blocking reads/writes and EOF/EPIPE on close.

use super::*;
use crate::sync::{IrqLock, WaitQueue};
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const DEFAULT_CAPACITY: usize = 4096;
const MAX_CAPACITY: usize = 1 << 20;

struct State {
    buf: VecDeque<u8>,
    readers: usize,
    writers: usize,
}

struct Shared {
    capacity: AtomicUsize,
    state: IrqLock<State>,
    readable: WaitQueue,
    writable: WaitQueue,
}

/// One end of a pipe; `nonblock` is a property of the open file description.
pub struct PipeReader(Arc<Shared>, AtomicBool);
pub struct PipeWriter(Arc<Shared>, AtomicBool);

pub fn create() -> (Arc<dyn FileOps>, Arc<dyn FileOps>) {
    create_with(0, 0)
}

/// `pipe2`: `flags` may contain `open::NONBLOCK`; `size` 0 = default capacity.
pub fn create_with(flags: u32, size: usize) -> (Arc<dyn FileOps>, Arc<dyn FileOps>) {
    let nb = flags & open::NONBLOCK != 0;
    let s = Arc::new(Shared {
        capacity: AtomicUsize::new(if size == 0 { DEFAULT_CAPACITY } else { size.clamp(4096, MAX_CAPACITY) }),
        state: IrqLock::new(State { buf: VecDeque::new(), readers: 1, writers: 1 }),
        readable: WaitQueue::new(),
        writable: WaitQueue::new(),
    });
    (Arc::new(PipeReader(s.clone(), AtomicBool::new(nb))), Arc::new(PipeWriter(s, AtomicBool::new(nb))))
}

fn pipe_stat() -> Result<Stat> {
    Ok(Stat { kind: FileKind::Pipe as u32, mode: 0o600, nlink: 1, ..Default::default() })
}

impl FileOps for PipeReader {
    fn read(&self, out: &mut [u8]) -> Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let s = &self.0;
        loop {
            if self.1.load(Ordering::Relaxed) {
                let st = s.state.lock();
                if st.buf.is_empty() {
                    return if st.writers == 0 { Ok(0) } else { Err(Errno::Again) };
                }
            } else if !s.readable.wait_until(|| {
                let st = s.state.lock();
                !st.buf.is_empty() || st.writers == 0
            }) {
                return Err(Errno::Intr);
            }
            let mut st = s.state.lock();
            if st.buf.is_empty() {
                if st.writers == 0 {
                    return Ok(0);
                }
                continue; // someone else took the data
            }
            let n = out.len().min(st.buf.len());
            for (i, b) in st.buf.drain(..n).enumerate() {
                out[i] = b;
            }
            drop(st);
            s.writable.wake_all();
            POLL_WQ.wake_all();
            return Ok(n);
        }
    }
    fn stat(&self) -> Result<Stat> {
        pipe_stat()
    }
    fn poll(&self, _events: u16) -> u16 {
        let st = self.0.state.lock();
        let mut r = 0;
        if !st.buf.is_empty() {
            r |= abi::poll::IN;
        }
        if st.writers == 0 {
            r |= abi::poll::HUP;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        nb_flags(&self.1)
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.1.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
    fn pipe_size(&self) -> Result<usize> {
        Ok(self.0.capacity.load(Ordering::Relaxed))
    }
    fn set_pipe_size(&self, n: usize) -> Result<usize> {
        set_capacity(&self.0, n)
    }
}

fn nb_flags(b: &AtomicBool) -> u32 {
    if b.load(Ordering::Relaxed) { open::NONBLOCK } else { 0 }
}

/// Resize the pipe (never below what it currently holds; rounded up to whole pages).
fn set_capacity(s: &Shared, n: usize) -> Result<usize> {
    if n == 0 || n > MAX_CAPACITY {
        return Err(Errno::Inval);
    }
    let n = n.next_multiple_of(4096);
    let st = s.state.lock();
    if n < st.buf.len() {
        return Err(Errno::Busy);
    }
    s.capacity.store(n, Ordering::Relaxed);
    drop(st);
    s.writable.wake_all();
    POLL_WQ.wake_all();
    Ok(n)
}

impl FileOps for PipeWriter {
    fn write(&self, data: &[u8]) -> Result<usize> {
        let s = &self.0;
        let mut done = 0;
        let nb = self.1.load(Ordering::Relaxed);
        while done < data.len() {
            if nb {
                let st = s.state.lock();
                if st.readers != 0 && st.buf.len() >= s.capacity.load(Ordering::Relaxed) {
                    return if done > 0 { Ok(done) } else { Err(Errno::Again) };
                }
            } else if !s.writable.wait_until(|| {
                let st = s.state.lock();
                st.buf.len() < s.capacity.load(Ordering::Relaxed) || st.readers == 0
            }) {
                return Err(Errno::Intr);
            }
            let mut st = s.state.lock();
            if st.readers == 0 {
                return if done > 0 { Ok(done) } else { Err(Errno::Pipe) };
            }
            let n = s.capacity.load(Ordering::Relaxed).saturating_sub(st.buf.len()).min(data.len() - done);
            if n == 0 {
                continue;
            }
            st.buf.extend(&data[done..done + n]);
            done += n;
            drop(st);
            s.readable.wake_all();
            POLL_WQ.wake_all();
        }
        Ok(done)
    }
    fn stat(&self) -> Result<Stat> {
        pipe_stat()
    }
    fn poll(&self, _events: u16) -> u16 {
        let st = self.0.state.lock();
        let mut r = 0;
        if st.buf.len() < self.0.capacity.load(Ordering::Relaxed) {
            r |= abi::poll::OUT;
        }
        if st.readers == 0 {
            r |= abi::poll::ERR;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        nb_flags(&self.1)
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.1.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
    fn pipe_size(&self) -> Result<usize> {
        Ok(self.0.capacity.load(Ordering::Relaxed))
    }
    fn set_pipe_size(&self, n: usize) -> Result<usize> {
        set_capacity(&self.0, n)
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        self.0.state.lock().readers -= 1;
        self.0.writable.wake_all();
        POLL_WQ.wake_all();
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.0.state.lock().writers -= 1;
        self.0.readable.wake_all();
        POLL_WQ.wake_all();
    }
}
