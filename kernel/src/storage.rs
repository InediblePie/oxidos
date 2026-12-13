//! Block-device discovery: virtio-blk (QEMU), NVMe and USB mass storage behind one enum.

use crate::{ahci::Ahci, nvme::Nvme, pci, sync::Mutex, usb::UsbDisk, virtio_blk::VirtioBlk};
use alloc::{sync::Arc, vec::Vec};
use blockcache::{Block, BlockDevice, IoError};
use core::sync::atomic::{AtomicU64, Ordering};

pub enum AnyDisk {
    Virtio(VirtioBlk),
    Nvme(Nvme),
    Sata(Ahci),
    Usb(UsbDisk),
}

impl AnyDisk {
    pub fn kind(&self) -> &'static str {
        match self {
            AnyDisk::Virtio(_) => "virtio-blk",
            AnyDisk::Nvme(_) => "nvme",
            AnyDisk::Sata(_) => "sata",
            AnyDisk::Usb(_) => "usb",
        }
    }
}

macro_rules! each {
    ($s:expr, $d:ident => $e:expr) => {
        match $s {
            AnyDisk::Virtio($d) => $e,
            AnyDisk::Nvme($d) => $e,
            AnyDisk::Sata($d) => $e,
            AnyDisk::Usb($d) => $e,
        }
    };
}

/// Bytes moved to and from every disk since boot (`/sys/iostat`).
static READ_BYTES: AtomicU64 = AtomicU64::new(0);
static WRITTEN_BYTES: AtomicU64 = AtomicU64::new(0);

pub fn byte_counts() -> (u64, u64) {
    (READ_BYTES.load(Ordering::Relaxed), WRITTEN_BYTES.load(Ordering::Relaxed))
}

impl BlockDevice for AnyDisk {
    fn block_count(&self) -> u64 {
        each!(self, d => d.block_count())
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        READ_BYTES.fetch_add(buf.len() as u64, Ordering::Relaxed);
        each!(self, d => d.read_block(n, buf))
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        WRITTEN_BYTES.fetch_add(buf.len() as u64, Ordering::Relaxed);
        each!(self, d => d.write_block(n, buf))
    }
    fn flush(&mut self) -> Result<(), IoError> {
        each!(self, d => d.flush())
    }
}

/// The disk that holds the root volume, shared with `/dev/esp`: the boot partition lives on the
/// same controller. The lock is held for one request at a time.
#[derive(Clone)]
pub struct SharedDisk(Arc<Mutex<AnyDisk>>);

impl SharedDisk {
    pub fn new(disk: AnyDisk) -> SharedDisk {
        SharedDisk(Arc::new(Mutex::new(disk)))
    }
}

impl BlockDevice for SharedDisk {
    fn block_count(&self) -> u64 {
        self.0.lock().block_count()
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        self.0.lock().read_block(n, buf)
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        self.0.lock().write_block(n, buf)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        self.0.lock().flush()
    }
}

/// Find every usable disk. Order matters: the first one holding a `rustos-data` volume is mounted.
pub fn probe(devs: &[pci::Device]) -> Vec<AnyDisk> {
    let mut disks = Vec::new();
    if let Some(d) = crate::virtio_blk::probe(devs) {
        info!("virtio-blk: {} MiB disk{}", d.block_count() * 4096 / (1024 * 1024), if d.is_read_only() { " (read-only)" } else { "" });
        disks.push(AnyDisk::Virtio(d));
    }
    disks.extend(crate::nvme::probe(devs).into_iter().map(AnyDisk::Nvme));
    disks.extend(crate::ahci::probe(devs).into_iter().map(AnyDisk::Sata));
    disks.extend(crate::usb::init(devs).into_iter().map(AnyDisk::Usb));
    disks
}

impl AnyDisk {
    /// Human-readable model / bus description.
    pub fn describe(&self) -> alloc::string::String {
        match self {
            AnyDisk::Virtio(_) => "virtio block device".into(),
            AnyDisk::Nvme(_) => "NVMe SSD".into(),
            AnyDisk::Sata(d) => d.model.clone(),
            AnyDisk::Usb(_) => "USB mass storage".into(),
        }
    }
}

/// One row of `/sys/disks`.
pub struct DiskInfo {
    pub name: alloc::string::String,
    pub bus: &'static str,
    pub model: alloc::string::String,
    pub bytes: u64,
    /// `None` = free for raw access via `/dev/<name>`; otherwise why it is not offered.
    pub reserved: Option<&'static str>,
}

static INFO: crate::sync::SpinLock<Vec<DiskInfo>> = crate::sync::SpinLock::new(Vec::new());

pub fn register_info(i: DiskInfo) {
    INFO.lock().push(i);
}

/// Text of `/sys/disks`.
pub fn report() -> alloc::string::String {
    use core::fmt::Write;
    let mut s = alloc::string::String::from("NAME BUS SIZE_MIB STATE MODEL\n");
    for d in INFO.lock().iter() {
        let _ = writeln!(s, "{} {} {} {} {}", d.name, d.bus, d.bytes / (1024 * 1024), d.reserved.unwrap_or("free"), d.model);
    }
    s
}
