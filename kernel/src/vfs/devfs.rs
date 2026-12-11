//! Device filesystem: `/dev/console`, `null`, `zero`, `random`, `netctl`.

use super::*;
use core::sync::atomic::{AtomicU64, Ordering};

pub struct DevFs {
    root: Arc<DevRoot>,
}

#[derive(Clone, Copy, PartialEq)]
enum Dev {
    Console,
    Null,
    Zero,
    Random,
    Ptmx,
    /// Network controller experiments (`net::control`): write a command, read the log.
    NetCtl,
}

const DEVICES: [(&str, Dev); 6] = [
    ("console", Dev::Console),
    ("null", Dev::Null),
    ("zero", Dev::Zero),
    ("random", Dev::Random),
    ("ptmx", Dev::Ptmx),
    ("netctl", Dev::NetCtl),
];

struct DevRoot {
    id: u64,
    nodes: Vec<(String, Arc<dyn Inode>)>,
}

struct CharDev {
    id: u64,
    dev: Dev,
}

impl DevFs {
    /// `extra` are additional device nodes (raw disks) placed next to the built-in ones.
    pub fn new(extra: Vec<(String, Arc<dyn Inode>)>) -> Arc<Self> {
        let mut nodes: Vec<(String, Arc<dyn Inode>)> =
            DEVICES.iter().map(|&(n, dev)| (String::from(n), Arc::new(CharDev { id: next_inode_id(), dev }) as Arc<dyn Inode>)).collect();
        nodes.push((String::from("pts"), Arc::new(pty::PtsDir { id: next_inode_id() }) as Arc<dyn Inode>));
        nodes.extend(extra);
        Arc::new(DevFs { root: Arc::new(DevRoot { id: next_inode_id(), nodes }) })
    }
}

impl FileSystem for DevFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }
}

impl Inode for DevRoot {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Dir
    }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        self.nodes.iter().find(|(n, _)| n == name).map(|(_, d)| d.clone()).ok_or(Errno::NoEnt)
    }
    fn create(&self, _: &str, _: FileKind, _: Cred) -> Result<Arc<dyn Inode>> {
        Err(Errno::Perm)
    }
    fn unlink(&self, _: &str) -> Result<()> {
        Err(Errno::Perm)
    }
    fn remove_entry(&self, _: &str) -> Result<()> {
        Err(Errno::Perm)
    }
    fn link(&self, _: &str, _: Arc<dyn Inode>) -> Result<()> {
        Err(Errno::Perm)
    }
    fn readdir_at(&self, index: usize) -> Result<Option<DirItem>> {
        Ok(self.nodes.get(index).map(|(n, d)| (n.clone(), d.kind(), d.id())))
    }
}

static RNG: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

pub(crate) fn random_u64() -> u64 {
    // SAFETY: rdtsc has no side effects.
    let tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mut x = RNG.load(Ordering::Relaxed) ^ tsc;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    RNG.store(x, Ordering::Relaxed);
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

impl Inode for CharDev {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Char
    }
    fn mode(&self) -> u32 {
        if self.dev == Dev::NetCtl { 0o600 } else { 0o666 }
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        match self.dev {
            Dev::Null => Ok(0),
            Dev::Zero => {
                buf.fill(0);
                Ok(buf.len())
            }
            Dev::Random => {
                for chunk in buf.chunks_mut(8) {
                    let r = random_u64().to_le_bytes();
                    chunk.copy_from_slice(&r[..chunk.len()]);
                }
                Ok(buf.len())
            }
            Dev::Console | Dev::Ptmx => Err(Errno::Inval), // reached only via open_special
            Dev::NetCtl => {
                let log = crate::net::log();
                let from = (off as usize).min(log.len());
                let n = buf.len().min(log.len() - from);
                buf[..n].copy_from_slice(&log.as_bytes()[from..from + n]);
                Ok(n)
            }
        }
    }
    fn write_at(&self, _off: u64, buf: &[u8]) -> Result<usize> {
        match self.dev {
            Dev::Null | Dev::Zero | Dev::Random => Ok(buf.len()),
            Dev::Console | Dev::Ptmx => Err(Errno::Inval),
            Dev::NetCtl => {
                crate::net::control(core::str::from_utf8(buf).map_err(|_| Errno::Inval)?)?;
                Ok(buf.len())
            }
        }
    }
    fn open_special(&self) -> Option<Arc<dyn FileOps>> {
        match self.dev {
            Dev::Console => Some(Arc::new(tty::Console::new())),
            Dev::Ptmx => Some(pty::open_master()),
            _ => None,
        }
    }
}
