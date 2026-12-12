//! Raw block devices (root only, regular-file semantics: size, read/write at any byte offset):
//! `/dev/diskN`, the disks the kernel is not using, and `/dev/esp`, the partition it was booted
//! from on the disk that holds the root volume (`kupdate`). The root volume is never offered.

use super::*;
use crate::sync::Mutex;
use alloc::boxed::Box;
use blockcache::{BLOCK_SIZE, BlockDevice};

pub struct RawDisk {
    id: u64,
    bytes: u64,
    dev: Mutex<Box<dyn BlockDevice + Send>>,
}

impl RawDisk {
    pub fn new(dev: impl BlockDevice + Send + 'static) -> Arc<RawDisk> {
        Arc::new(RawDisk { id: next_inode_id(), bytes: dev.block_count() * BLOCK_SIZE as u64, dev: Mutex::new(Box::new(dev)) })
    }
}

impl Inode for RawDisk {
    fn id(&self) -> u64 {
        self.id
    }
    fn kind(&self) -> FileKind {
        FileKind::File
    }
    fn size(&self) -> u64 {
        self.bytes
    }
    fn mode(&self) -> u32 {
        0o600
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize> {
        if off >= self.bytes {
            return Ok(0);
        }
        let len = buf.len().min((self.bytes - off) as usize);
        let mut dev = self.dev.lock();
        let mut done = 0;
        let mut block = [0u8; BLOCK_SIZE];
        while done < len {
            let pos = off + done as u64;
            let inner = (pos % BLOCK_SIZE as u64) as usize;
            let n = (BLOCK_SIZE - inner).min(len - done);
            dev.read_block(pos / BLOCK_SIZE as u64, &mut block).map_err(|_| Errno::Io)?;
            buf[done..done + n].copy_from_slice(&block[inner..inner + n]);
            done += n;
        }
        Ok(len)
    }
    fn write_at(&self, off: u64, buf: &[u8]) -> Result<usize> {
        if off >= self.bytes {
            return Err(Errno::NoSpc);
        }
        let len = buf.len().min((self.bytes - off) as usize);
        let mut dev = self.dev.lock();
        let mut done = 0;
        let mut block = [0u8; BLOCK_SIZE];
        while done < len {
            let pos = off + done as u64;
            let inner = (pos % BLOCK_SIZE as u64) as usize;
            let n = (BLOCK_SIZE - inner).min(len - done);
            let b = pos / BLOCK_SIZE as u64;
            if n < BLOCK_SIZE {
                dev.read_block(b, &mut block).map_err(|_| Errno::Io)?;
            }
            block[inner..inner + n].copy_from_slice(&buf[done..done + n]);
            dev.write_block(b, &block).map_err(|_| Errno::Io)?;
            done += n;
        }
        Ok(len)
    }
}

static ALL: crate::sync::SpinLock<Vec<Arc<RawDisk>>> = crate::sync::SpinLock::new(Vec::new());

/// Register a raw disk so `sync_all` flushes its write cache.
pub fn register(d: &Arc<RawDisk>) {
    ALL.lock().push(d.clone());
}

/// Flush the device write caches of all raw disks.
pub fn flush_all() -> Result<()> {
    let all: Vec<Arc<RawDisk>> = ALL.lock().clone();
    let mut r = Ok(());
    for d in all {
        if d.dev.lock().flush().is_err() {
            r = Err(Errno::Io);
        }
    }
    r
}
