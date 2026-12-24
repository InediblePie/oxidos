//! Introspection filesystem mounted at `/sys`. Files are generated on each read.

use super::*;
use alloc::format;
use core::fmt::Write;

pub struct SysFs {
    root: Arc<SysRoot>,
}

type Gen = fn() -> String;

const FILES: [(&str, Gen); 23] = [
    ("touchpad", crate::i2chid::capture),
    ("audio", crate::audio::report),
    ("stuck", crate::watchdog::report),
    ("pci", crate::pci::report),
    ("cpustat", crate::cpuinfo::stat_report),
    ("gpustat", crate::gpu::stat_report),
    ("iostat", || {
        let (rx, tx) = crate::net::byte_counts();
        let (read, written) = crate::storage::byte_counts();
        format!("net_rx_bytes {rx}\nnet_tx_bytes {tx}\ndisk_read_bytes {read}\ndisk_write_bytes {written}\n")
    }),
    ("procstat", || {
        let mut s = String::from("PID PPID UID THREADS CPU_NS RSS_KIB VM_KIB STATE NAME\n");
        for p in crate::proc::processes() {
            let zombie = p.exit.lock().is_some();
            let (ppid, uid) = (p.ppid.load(core::sync::atomic::Ordering::Relaxed), p.real.lock().uid);
            let cpu = p.cpu_ns.load(core::sync::atomic::Ordering::Relaxed);
            let rss = p.rss.load(core::sync::atomic::Ordering::Relaxed) * 4;
            let vm = if zombie { 0 } else { p.vmas.lock().bytes() / 1024 };
            let state = if zombie { "zombie" } else { "running" };
            let threads = p.thread_count();
            let _ = writeln!(s, "{} {ppid} {uid} {threads} {cpu} {rss} {vm} {state} {}", p.pid, p.name.lock());
        }
        s
    }),
    ("clock", || crate::time::describe() + &crate::rtc::describe()),
    ("disks", crate::storage::report),
    ("net", crate::net::report),
    ("wlan", crate::wlan::report),
    ("gpu", crate::gpu::report),
    ("input", crate::input::report),
    ("cpu", crate::cpuinfo::report),
    ("random", crate::entropy::report),
    ("uptime", || format!("{}.{:03}\n", crate::time::uptime_ms() / 1000, crate::time::uptime_ms() % 1000)),
    ("version", || String::from("rustos 0.1 (x86_64)\n")),
    ("cmdline", || format!("{}\n", crate::boot::cmdline())),
    ("mem", || {
        let free = crate::pmm::free_frames() as u64 * 4;
        let (cached, dirty) = crate::bufcache::usage();
        format!(
            "total_kib {}\nfree_kib {}\nheap_used_kib {}\nslab_kib {}\npage_cache_kib {}\nblock_cache_kib {}\nblock_cache_dirty_kib {}\ntmpfs_kib {}\noom_kills {}\n",
            crate::pmm::total_frames() as u64 * 4,
            free,
            crate::heap::used() / 1024,
            crate::heap::slab_pages() * 4,
            crate::pagecache::cached_frames() * 4,
            cached * 4,
            dirty * 4,
            crate::vfs::tmpfs::frames() * 4,
            crate::oom::OOM_KILLS.load(core::sync::atomic::Ordering::Relaxed),
        )
    }),
    ("memprocs", || {
        let mut s = String::from("PID RSS_KIB VM_KIB NAME\n");
        for p in crate::proc::processes() {
            if p.exit.lock().is_some() {
                continue;
            }
            let rss = p.rss.load(core::sync::atomic::Ordering::Relaxed) * 4;
            let vm = p.vmas.lock().bytes() / 1024;
            let _ = writeln!(s, "{} {} {} {}", p.pid, rss, vm, p.name.lock());
        }
        s
    }),
    ("procs", || {
        let mut s = String::from("PID PPID UID STATE NAME\n");
        for p in crate::proc::list() {
            let _ = writeln!(s, "{} {} {} {} {}", p.pid, p.ppid, p.uid, p.state, p.name);
        }
        s
    }),
    ("tasks", || {
        let mut s = String::from("ID STATE NAME\n");
        for (id, state, name) in crate::sched::list() {
            let _ = writeln!(s, "{id} {state:?} {name}");
        }
        s
    }),
];

struct SysRoot {
    id: u64,
    nodes: Vec<(&'static str, Arc<GenFile>)>,
}

struct GenFile {
    id: u64,
    gen_fn: Gen,
}

impl SysFs {
    pub fn new() -> Arc<Self> {
        let nodes = FILES.iter().map(|&(n, g)| (n, Arc::new(GenFile { id: next_inode_id(), gen_fn: g }))).collect();
        Arc::new(SysFs { root: Arc::new(SysRoot { id: next_inode_id(), nodes }) })
    }
}

impl FileSystem for SysFs {
    fn root(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }
}

impl Inode for SysRoot {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::Dir
    }
    fn mode(&self) -> u32 {
        0o555
    }
    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        self.nodes.iter().find(|(n, _)| *n == name).map(|(_, d)| d.clone() as Arc<dyn Inode>).ok_or(Errno::NoEnt)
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
        Ok(self.nodes.get(index).map(|(n, d)| (String::from(*n), FileKind::File, d.id)))
    }
}

impl Inode for GenFile {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::File
    }
    fn mode(&self) -> u32 {
        0o444
    }
    fn size(&self) -> u64 {
        (self.gen_fn)().len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        let s = (self.gen_fn)();
        let b = s.as_bytes();
        let off = (off as usize).min(b.len());
        let n = buf.len().min(b.len() - off);
        buf[..n].copy_from_slice(&b[off..off + n]);
        Ok(n)
    }
    fn write_at(&self, _: u64, _: &[u8]) -> Result<usize> {
        Err(Errno::Perm)
    }
}
