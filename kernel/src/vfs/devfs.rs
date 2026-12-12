//! Device filesystem: `/dev/console`, `null`, `zero`, `random`, `urandom`, `clock`, `netctl`.

use super::*;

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
    /// The wall clock (root only): read the Unix time in nanoseconds; write `set NS` or
    /// `set NS rtc` (also write the hardware clock) to set it (`sntp`, ADR 0022).
    Clock,
    /// Network controller experiments (`net::control`): write a command, read the log.
    NetCtl,
    /// The wireless card (`wlan::control`): write a command, read the log.
    Wlan,
}

const DEVICES: [(&str, Dev); 9] = [
    ("console", Dev::Console),
    ("null", Dev::Null),
    ("zero", Dev::Zero),
    ("random", Dev::Random),
    ("urandom", Dev::Random),
    ("clock", Dev::Clock),
    ("ptmx", Dev::Ptmx),
    ("netctl", Dev::NetCtl),
    ("wlan", Dev::Wlan),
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

impl Inode for CharDev {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Char
    }
    fn mode(&self) -> u32 {
        if matches!(self.dev, Dev::NetCtl | Dev::Clock | Dev::Wlan) { 0o600 } else { 0o666 }
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        match self.dev {
            Dev::Null => Ok(0),
            Dev::Zero => {
                buf.fill(0);
                Ok(buf.len())
            }
            Dev::Random => {
                // `/dev/random` and `/dev/urandom` are the same: the generator is seeded at boot (ADR 0022).
                crate::entropy::fill(buf);
                Ok(buf.len())
            }
            Dev::Console | Dev::Ptmx => Err(Errno::Inval), // reached only via open_special
            Dev::Clock => {
                let text = match crate::rtc::unix_ns() {
                    Some(ns) => alloc::format!("{ns}\n"),
                    None => String::from("unset\n"),
                };
                let from = (off as usize).min(text.len());
                let n = buf.len().min(text.len() - from);
                buf[..n].copy_from_slice(&text.as_bytes()[from..from + n]);
                Ok(n)
            }
            Dev::NetCtl | Dev::Wlan => {
                let log = if self.dev == Dev::Wlan { crate::wlan::log() } else { crate::net::log() };
                let from = (off as usize).min(log.len());
                let n = buf.len().min(log.len() - from);
                buf[..n].copy_from_slice(&log.as_bytes()[from..from + n]);
                Ok(n)
            }
        }
    }
    fn write_at(&self, _off: u64, buf: &[u8]) -> Result<usize> {
        match self.dev {
            Dev::Null | Dev::Zero => Ok(buf.len()),
            // Anyone may add to the pool: the key becomes a hash of the old key and the input, so
            // this can only help.
            Dev::Random => {
                crate::entropy::mix_in(buf);
                Ok(buf.len())
            }
            Dev::Console | Dev::Ptmx => Err(Errno::Inval),
            Dev::Clock => {
                let text = core::str::from_utf8(buf).map_err(|_| Errno::Inval)?;
                let mut words = text.split_whitespace();
                let (Some("set"), Some(ns)) = (words.next(), words.next()) else { return Err(Errno::Inval) };
                let write_hw = match words.next() {
                    None => false,
                    Some("rtc") => true,
                    Some(_) => return Err(Errno::Inval),
                };
                let ns: u64 = ns.parse().map_err(|_| Errno::Inval)?;
                crate::rtc::set_unix_ns(ns, write_hw).map_err(|_| Errno::Inval)?;
                crate::info!("clock: set by a program ({text})");
                Ok(buf.len())
            }
            Dev::NetCtl => {
                crate::net::control(core::str::from_utf8(buf).map_err(|_| Errno::Inval)?)?;
                Ok(buf.len())
            }
            Dev::Wlan => {
                crate::wlan::control(core::str::from_utf8(buf).map_err(|_| Errno::Inval)?)?;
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
