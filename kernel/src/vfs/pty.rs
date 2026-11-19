//! Pseudo-terminals: a master end (the "terminal emulator" side) and a slave end that behaves
//! like the console (cooked line discipline, Ctrl-C to the foreground group). `/dev/ptmx`
//! opens a new master; its slave appears as `/dev/pts/N`; `openpty` returns both ends.
//! Output written by the slave reaches the master with `\n` sent as `\r\n` (the `ONLCR` mode,
//! on by default as on Unix; `tcsetattr` turns it off). Modes and window size are shared by
//! both ends.

use super::ldisc::LineDisc;
use super::*;
use crate::sync::{IrqLock, WaitQueue};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Weak;
use core::sync::atomic::AtomicBool;

/// Bytes the slave may have in flight towards the master before it blocks.
const OUT_CAP: usize = 64 * 1024;

struct State {
    ld: LineDisc,
    to_master: VecDeque<u8>,
    fg: u64,
    master_open: bool,
    slaves: usize,
}

pub struct Pty {
    num: u32,
    st: IrqLock<State>,
    master_wq: WaitQueue,
    slave_wq: WaitQueue,
    /// Readers of the slave wait here; writers to the master feed the line discipline.
    out_space_wq: WaitQueue,
}

static REGISTRY: IrqLock<BTreeMap<u32, Weak<Pty>>> = IrqLock::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Create a pty with the master open and no slave handle yet.
fn new_pty() -> Arc<Pty> {
    let num = NEXT.fetch_add(1, Ordering::Relaxed) as u32;
    let p = Arc::new(Pty {
        num,
        st: IrqLock::new(State { ld: LineDisc::new(), to_master: VecDeque::new(), fg: 0, master_open: true, slaves: 0 }),
        master_wq: WaitQueue::new(),
        slave_wq: WaitQueue::new(),
        out_space_wq: WaitQueue::new(),
    });
    REGISTRY.lock().insert(num, Arc::downgrade(&p));
    p
}

fn tty_stat(kind: FileKind) -> Result<Stat> {
    Ok(Stat { kind: kind as u32, mode: 0o620, nlink: 1, ..Default::default() })
}

/// `openpty`: (master, slave).
pub fn open_pair() -> (Arc<dyn FileOps>, Arc<dyn FileOps>) {
    let p = new_pty();
    let s = Slave::new(&p);
    (Arc::new(Master { pty: p, nb: AtomicBool::new(false) }), s)
}

/// `/dev/ptmx`: a fresh master.
pub fn open_master() -> Arc<dyn FileOps> {
    Arc::new(Master { pty: new_pty(), nb: AtomicBool::new(false) })
}

fn wake_all(p: &Pty) {
    p.master_wq.wake_all();
    p.slave_wq.wake_all();
    p.out_space_wq.wake_all();
    POLL_WQ.wake_all();
}

pub struct Master {
    pty: Arc<Pty>,
    nb: AtomicBool,
}

pub struct Slave {
    pty: Arc<Pty>,
    nb: AtomicBool,
}

impl Slave {
    fn new(p: &Arc<Pty>) -> Arc<dyn FileOps> {
        p.st.lock().slaves += 1;
        Arc::new(Slave { pty: p.clone(), nb: AtomicBool::new(false) })
    }
}

fn nb(b: &AtomicBool) -> bool {
    b.load(Ordering::Relaxed)
}
fn nb_flags(b: &AtomicBool) -> u32 {
    if nb(b) { open::NONBLOCK } else { 0 }
}

impl FileOps for Master {
    /// Output of the slave (and echo).
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let p = &self.pty;
        loop {
            {
                let mut st = p.st.lock();
                if !st.to_master.is_empty() {
                    let n = buf.len().min(st.to_master.len());
                    for (i, b) in st.to_master.drain(..n).enumerate() {
                        buf[i] = b;
                    }
                    drop(st);
                    p.out_space_wq.wake_all();
                    POLL_WQ.wake_all();
                    return Ok(n);
                }
                if st.slaves == 0 {
                    return Ok(0); // every slave handle is closed: end of file
                }
            }
            if nb(&self.nb) {
                return Err(Errno::Again);
            }
            let ok = p.master_wq.wait_until(|| {
                let st = p.st.lock();
                !st.to_master.is_empty() || st.slaves == 0
            });
            if !ok {
                return Err(Errno::Intr);
            }
        }
    }
    /// Keyboard input for the slave: goes through the line discipline.
    fn write(&self, data: &[u8]) -> Result<usize> {
        let p = &self.pty;
        let mut sigs = Vec::new();
        {
            let mut st = p.st.lock();
            let mut echo = Vec::new();
            for &c in data {
                match st.ld.feed(c, &mut echo) {
                    Some(super::ldisc::Event::Signal(s)) => sigs.push(s),
                    Some(super::ldisc::Event::Status) => echo.extend(crate::sched::status_report().replace('\n', "\r\n").bytes()),
                    None => {}
                }
            }
            if st.to_master.len() < OUT_CAP {
                st.to_master.extend(echo);
            }
        }
        let fg = p.st.lock().fg;
        for s in sigs {
            if fg != 0 {
                crate::proc::signal_group(fg, s);
            }
        }
        wake_all(p);
        Ok(data.len())
    }
    fn stat(&self) -> Result<Stat> {
        tty_stat(FileKind::Char)
    }
    fn poll(&self, _events: u16) -> u16 {
        let st = self.pty.st.lock();
        let mut r = abi::poll::OUT;
        if !st.to_master.is_empty() {
            r |= abi::poll::IN;
        }
        if st.slaves == 0 {
            r |= abi::poll::HUP;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        nb_flags(&self.nb)
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.nb.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
    fn tcgetpgrp(&self) -> Result<u64> {
        Ok(self.pty.st.lock().fg)
    }
    fn tcsetpgrp(&self, pgid: u64) -> Result<()> {
        self.pty.st.lock().fg = pgid;
        Ok(())
    }
    fn termios(&self) -> Result<abi::Termios> {
        Ok(self.pty.st.lock().ld.termios())
    }
    fn set_termios(&self, t: &abi::Termios) -> Result<()> {
        self.pty.st.lock().ld.set_termios(*t);
        wake_all(&self.pty);
        Ok(())
    }
    fn winsize(&self) -> Result<abi::WinSize> {
        let w = self.pty.st.lock().ld.winsize;
        Ok(if w.rows == 0 { abi::WinSize { rows: 24, cols: 80, _pad: 0 } } else { w })
    }
    fn set_winsize(&self, w: &abi::WinSize) -> Result<()> {
        if w.rows == 0 || w.cols == 0 {
            return Err(Errno::Inval);
        }
        let (changed, fg) = {
            let mut st = self.pty.st.lock();
            let changed = st.ld.winsize != *w;
            st.ld.winsize = *w;
            (changed, st.fg)
        };
        if changed && fg != 0 {
            crate::proc::signal_group(fg, abi::sig::WINCH);
        }
        Ok(())
    }
}

impl Drop for Master {
    fn drop(&mut self) {
        let fg = {
            let mut st = self.pty.st.lock();
            st.master_open = false;
            st.fg
        };
        REGISTRY.lock().remove(&self.pty.num);
        if fg != 0 {
            crate::proc::signal_group(fg, abi::sig::HUP);
        }
        wake_all(&self.pty);
    }
}

impl FileOps for Slave {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let p = &self.pty;
        loop {
            {
                let mut st = p.st.lock();
                if let Some(n) = st.ld.read(buf) {
                    return Ok(n);
                }
                if !st.master_open {
                    return Ok(0);
                }
            }
            if nb(&self.nb) {
                return Err(Errno::Again);
            }
            let ok = p.slave_wq.wait_until(|| {
                let st = p.st.lock();
                st.ld.readable() || !st.master_open
            });
            if !ok {
                return Err(Errno::Intr);
            }
        }
    }
    fn write(&self, data: &[u8]) -> Result<usize> {
        let p = &self.pty;
        let mut done = 0;
        while done < data.len() {
            {
                let mut st = p.st.lock();
                if !st.master_open {
                    return if done > 0 { Ok(done) } else { Err(Errno::Io) };
                }
                let room = OUT_CAP.saturating_sub(st.to_master.len());
                if room > 0 {
                    // With ONLCR a newline takes two bytes of room; keep one spare.
                    let n = if st.ld.onlcr() { (room / 2).max(1) } else { room }.min(data.len() - done);
                    if st.ld.onlcr() {
                        for &b in &data[done..done + n] {
                            if b == b'\n' {
                                st.to_master.push_back(b'\r');
                            }
                            st.to_master.push_back(b);
                        }
                    } else {
                        st.to_master.extend(&data[done..done + n]);
                    }
                    done += n;
                    drop(st);
                    p.master_wq.wake_all();
                    POLL_WQ.wake_all();
                    continue;
                }
            }
            if nb(&self.nb) {
                return if done > 0 { Ok(done) } else { Err(Errno::Again) };
            }
            let ok = p.out_space_wq.wait_until(|| {
                let st = p.st.lock();
                st.to_master.len() < OUT_CAP || !st.master_open
            });
            if !ok {
                return Err(Errno::Intr);
            }
        }
        Ok(done)
    }
    fn stat(&self) -> Result<Stat> {
        tty_stat(FileKind::Tty)
    }
    fn poll(&self, _events: u16) -> u16 {
        let st = self.pty.st.lock();
        let mut r = 0;
        if st.to_master.len() < OUT_CAP {
            r |= abi::poll::OUT;
        }
        if st.ld.readable() {
            r |= abi::poll::IN;
        }
        if !st.master_open {
            r |= abi::poll::HUP;
        }
        r
    }
    fn status_flags(&self) -> u32 {
        nb_flags(&self.nb)
    }
    fn set_status_flags(&self, f: u32) -> Result<()> {
        self.nb.store(f & open::NONBLOCK != 0, Ordering::Relaxed);
        Ok(())
    }
    fn tcgetpgrp(&self) -> Result<u64> {
        Ok(self.pty.st.lock().fg)
    }
    fn tcsetpgrp(&self, pgid: u64) -> Result<()> {
        self.pty.st.lock().fg = pgid;
        Ok(())
    }
    fn termios(&self) -> Result<abi::Termios> {
        Ok(self.pty.st.lock().ld.termios())
    }
    fn set_termios(&self, t: &abi::Termios) -> Result<()> {
        self.pty.st.lock().ld.set_termios(*t);
        wake_all(&self.pty);
        Ok(())
    }
    fn winsize(&self) -> Result<abi::WinSize> {
        let w = self.pty.st.lock().ld.winsize;
        Ok(if w.rows == 0 { abi::WinSize { rows: 24, cols: 80, _pad: 0 } } else { w })
    }
    fn set_winsize(&self, w: &abi::WinSize) -> Result<()> {
        if w.rows == 0 || w.cols == 0 {
            return Err(Errno::Inval);
        }
        let (changed, fg) = {
            let mut st = self.pty.st.lock();
            let changed = st.ld.winsize != *w;
            st.ld.winsize = *w;
            (changed, st.fg)
        };
        if changed && fg != 0 {
            crate::proc::signal_group(fg, abi::sig::WINCH);
        }
        Ok(())
    }
}

impl Drop for Slave {
    fn drop(&mut self) {
        self.pty.st.lock().slaves -= 1;
        wake_all(&self.pty);
    }
}

// ---- /dev/pts ---------------------------------------------------------------------------------

/// The `/dev/pts` directory: one entry per live pty.
pub struct PtsDir {
    pub id: u64,
}

struct PtsNode {
    id: u64,
    pty: Arc<Pty>,
}

impl Inode for PtsDir {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Dir
    }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        let n: u32 = name.parse().map_err(|_| Errno::NoEnt)?;
        let p = REGISTRY.lock().get(&n).and_then(Weak::upgrade).ok_or(Errno::NoEnt)?;
        Ok(Arc::new(PtsNode { id: self.id + 1_000_000 + n as u64 + 1, pty: p }))
    }
    fn readdir_at(&self, index: usize) -> Result<Option<DirItem>> {
        let reg = REGISTRY.lock();
        Ok(reg.keys().nth(index).map(|n| (alloc::format!("{n}"), FileKind::Tty, self.id + 1_000_000 + *n as u64 + 1)))
    }
}

impl Inode for PtsNode {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Char
    }
    fn mode(&self) -> u32 {
        0o620
    }
    fn open_special(&self) -> Option<Arc<dyn FileOps>> {
        if !self.pty.st.lock().master_open {
            return None;
        }
        Some(Slave::new(&self.pty))
    }
}
