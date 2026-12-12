//! Reading and writing: `/boot`, `/dev/esp`, and another disk's partitions.

use crate::boot::{self, BootFiles};
use blockcache::{BLOCK_SIZE, Block, BlockDevice, IoError};
use rfs::{Kind, ROOT_INO, Rfs};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{Duration, SystemTime};
use utils::msg;

const GOOD: &str = "/boot/kernel.good";

fn read(path: &str) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{path}: {}", msg(&e)))
}

/// Replace a file in one step.
fn replace(path: &str, data: &[u8]) -> Result<(), String> {
    let new = format!("{path}.new");
    fs::write(&new, data).and_then(|()| fs::rename(&new, path)).map_err(|e| format!("{path}: {}", msg(&e)))
}

fn sync() -> Result<(), String> {
    std::os::rustos::fs::sync().map_err(|e| format!("sync: {}", msg(&e)))
}

/// Write a new FAT32 file system over the partition at byte `at` of `device`, and read it back.
fn write_partition(device: &mut File, at: u64, files: BootFiles) -> Result<(), String> {
    let io = |e: std::io::Error| format!("boot partition: {}", msg(&e));
    let mut first = [0u8; 512];
    device.seek(SeekFrom::Start(at)).and_then(|_| device.read_exact(&mut first)).map_err(io)?;
    let volume = boot::parse_boot_sector(&first).ok_or("the boot partition is not FAT32; nothing was written")?;
    // Everything is built before the first write, so running out of room changes nothing.
    let image = boot::image(files, &volume)?;
    device.seek(SeekFrom::Start(at)).and_then(|_| device.write_all(&image)).map_err(io)?;
    sync()?;
    let mut back = vec![0; 1 << 20];
    device.seek(SeekFrom::Start(at)).map_err(io)?;
    for chunk in image.chunks(back.len()) {
        device.read_exact(&mut back[..chunk.len()]).map_err(io)?;
        if back[..chunk.len()] != *chunk {
            return Err("the boot partition reads back differently: do not reboot, run this again".into());
        }
    }
    Ok(())
}

/// Boot `kernel` next time, with `previous` as the other entry.
fn install(kernel: Vec<u8>, previous: Vec<u8>) -> Result<(), String> {
    let conf = String::from_utf8(read("/boot/limine.conf")?).map_err(|_| "/boot/limine.conf is not text")?;
    let files = BootFiles { loader: read("/boot/BOOTX64.EFI")?, conf, initramfs: read("/boot/initramfs.tar")?, kernel: kernel.clone(), previous };
    let mut esp = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/esp")
        .map_err(|e| format!("/dev/esp: {} (run as root, on a system booted from its disk)", msg(&e)))?;
    write_partition(&mut esp, 0, files)?;
    replace("/boot/kernel", &kernel)?;
    sync()
}

pub fn update(path: &str) -> Result<(), String> {
    let kernel = read(path)?;
    if !boot::is_kernel(&kernel) {
        return Err(format!("{path} is not a kernel"));
    }
    // The first time, the kernel now in /boot is the one that is known to start.
    if fs::metadata(GOOD).is_err() {
        replace(GOOD, &read("/boot/kernel")?)?;
    }
    install(kernel, read(GOOD)?)?;
    println!("Done. `reboot` starts the new kernel; the boot menu also offers the last good one.");
    println!("Once it works: kupdate --good");
    Ok(())
}

pub fn good() -> Result<(), String> {
    let cmdline = fs::read_to_string("/sys/cmdline").map_err(|e| format!("/sys/cmdline: {}", msg(&e)))?;
    if cmdline.split_whitespace().any(|w| w == "previous") {
        return Err("this is the previous kernel, not the one in /boot/kernel".into());
    }
    let uptime = fs::read_to_string("/sys/uptime").ok().and_then(|s| s.trim().parse::<f64>().ok()).ok_or("cannot read /sys/uptime")?;
    let booted = SystemTime::now() - Duration::from_secs_f64(uptime);
    if fs::metadata("/boot/kernel").and_then(|m| m.modified()).is_ok_and(|t| t > booted) {
        return Err("/boot/kernel is newer than this boot: reboot into it first".into());
    }
    let kernel = read("/boot/kernel")?;
    replace(GOOD, &kernel)?;
    install(kernel.clone(), kernel)?;
    println!("The running kernel is now the fallback.");
    Ok(())
}

/// A byte range of a disk as blocks.
struct Range {
    file: File,
    at: u64,
    blocks: u64,
}

impl Range {
    fn seek(&mut self, n: u64) -> Result<(), IoError> {
        if n >= self.blocks {
            return Err(IoError::OutOfRange);
        }
        self.file.seek(SeekFrom::Start(self.at + n * BLOCK_SIZE as u64)).map(drop).map_err(|_| IoError::Device)
    }
}

impl BlockDevice for Range {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_block(&mut self, n: u64, buf: &mut Block) -> Result<(), IoError> {
        self.seek(n)?;
        self.file.read_exact(buf).map_err(|_| IoError::Device)
    }
    fn write_block(&mut self, n: u64, buf: &Block) -> Result<(), IoError> {
        self.seek(n)?;
        self.file.write_all(buf).map_err(|_| IoError::Device)
    }
    fn flush(&mut self) -> Result<(), IoError> {
        sync().map_err(|_| IoError::Device)
    }
}

fn get(volume: &mut Rfs<Range>, dir: &str, name: &str) -> Result<Vec<u8>, String> {
    let fail = |e| format!("/{dir}/{name} on that disk: {e:?}");
    let parent = volume.lookup(ROOT_INO, dir).map_err(fail)?;
    let ino = volume.lookup(parent, name).map_err(fail)?;
    let size = volume.stat(ino).map_err(fail)?.size as usize;
    let mut data = vec![0; size];
    let mut done = 0;
    while done < size {
        match volume.read(ino, done as u64, &mut data[done..]).map_err(fail)? {
            0 => return Err(format!("/{dir}/{name} on that disk is cut short")),
            n => done += n,
        }
    }
    Ok(data)
}

fn put(volume: &mut Rfs<Range>, dir: &str, name: &str, data: &[u8]) -> Result<(), String> {
    let fail = |e| format!("/{dir}/{name} on that disk: {e:?}");
    let parent = volume.lookup(ROOT_INO, dir).map_err(fail)?;
    let ino = match volume.lookup(parent, name) {
        Ok(ino) => {
            volume.truncate(ino, 0).map_err(fail)?;
            ino
        }
        Err(_) => volume.create(parent, name, Kind::File, 0o755, 0, 0).map_err(fail)?,
    };
    let mut done = 0;
    for chunk in data.chunks(64 * 1024) {
        let mut rest = chunk;
        while !rest.is_empty() {
            let n = volume.write(ino, done, rest).map_err(fail)?;
            rest = &rest[n..];
            done += n as u64;
        }
    }
    Ok(())
}

/// Run from a stick: give an installed disk this system's kernel, keeping its own as the
/// fallback. Its files other than the kernel and `kupdate` stay.
pub fn other_disk(disk: &str) -> Result<(), String> {
    let path = format!("/dev/{disk}");
    let open = || OpenOptions::new().read(true).write(true).open(&path).map_err(|e| format!("{path}: {} (run as root)", msg(&e)));
    let kernel = read("/boot/kernel")?;
    let mut device = open()?;
    let mut head = vec![0; gpt::PRIMARY_SECTORS * gpt::SECTOR];
    device.read_exact(&mut head).map_err(|e| format!("{path}: {}", msg(&e)))?;
    let entries = gpt::parse(&head).map_err(|e| format!("{path}: no partition table ({e:?})"))?;
    let find = |kind| gpt::find_type(&entries, kind).ok_or(format!("{path} is not an installed rust_os disk"));
    let (esp, root) = (find(&gpt::TYPE_ESP)?, find(&gpt::TYPE_RUSTOS_ROOT)?);

    let range = Range { file: open()?, at: root.first_lba * gpt::SECTOR as u64, blocks: root.sectors() * gpt::SECTOR as u64 / BLOCK_SIZE as u64 };
    let mut volume = Rfs::mount(range).map_err(|e| format!("{path}: the root volume: {e:?}"))?;
    let boot = |v: &mut Rfs<Range>, name| get(v, "boot", name);
    let previous = boot(&mut volume, "kernel.good").or_else(|_| boot(&mut volume, "kernel"))?;
    let files = BootFiles {
        loader: boot(&mut volume, "BOOTX64.EFI")?,
        conf: String::from_utf8(boot(&mut volume, "limine.conf")?).map_err(|_| "its limine.conf is not text")?,
        initramfs: boot(&mut volume, "initramfs.tar")?,
        kernel: kernel.clone(),
        previous: previous.clone(),
    };
    write_partition(&mut device, esp.first_lba * gpt::SECTOR as u64, files)?;
    put(&mut volume, "boot", "kernel.good", &previous)?;
    put(&mut volume, "boot", "kernel", &kernel)?;
    let me = std::env::current_exe().map_err(|e| msg(&e))?;
    put(&mut volume, "bin", "kupdate", &fs::read(&me).map_err(|e| msg(&e))?)?;
    volume.flush().map_err(|e| format!("flush: {e:?}"))?;
    sync()?;
    println!("{disk} now boots this kernel. Remove the stick and reboot.");
    Ok(())
}
