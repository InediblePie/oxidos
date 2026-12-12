//! What goes on the boot partition: the checks and the Limine configuration.

use fat32::Node;

/// The files an EFI system partition is made of.
pub struct BootFiles {
    pub loader: Vec<u8>,
    /// `/boot/limine.conf` of the system, without the fallback entry.
    pub conf: String,
    pub initramfs: Vec<u8>,
    pub kernel: Vec<u8>,
    /// The kernel of the second menu entry.
    pub previous: Vec<u8>,
}

/// An x86_64 ELF executable linked in the upper half, which no program of this system is.
pub fn is_kernel(image: &[u8]) -> bool {
    image.len() > 64
        && image[..6] == *b"\x7fELF\x02\x01"
        && image[16..20] == [2, 0, 62, 0]
        && u64::from_le_bytes(image[24..32].try_into().unwrap()) >= 0xFFFF_FFFF_8000_0000
}

/// The first entry of `conf`, then the same entry with the previous kernel and `previous` on its
/// command line, behind a menu that waits three seconds.
pub fn with_fallback(conf: &str) -> Option<String> {
    let mut lines = conf.lines().peekable();
    let mut out = String::from("timeout: 3\n");
    while let Some(line) = lines.next_if(|l| !l.starts_with('/')) {
        if !line.trim_start().starts_with("timeout:") {
            out += line;
            out.push('\n');
        }
    }
    let title = lines.next()?;
    let mut body = Vec::new();
    while let Some(line) = lines.next_if(|l| !l.starts_with('/')) {
        if !line.trim().is_empty() {
            body.push(line);
        }
    }
    if !body.iter().any(|l| l.trim_start().starts_with("path:")) {
        return None;
    }
    out += &format!("{title}\n");
    for line in &body {
        out += &format!("{line}\n");
    }
    out += "\n/rustos (previous kernel)\n";
    let mut flagged = false;
    for line in &body {
        if line.trim_start().starts_with("path:") {
            out += "    path: boot():/boot/kernel.prev\n";
        } else if line.trim_start().starts_with("cmdline:") {
            out += &format!("{line} previous\n");
            flagged = true;
        } else {
            out += &format!("{line}\n");
        }
    }
    if !flagged {
        out += "    cmdline: previous\n";
    }
    Some(out)
}

/// What an existing FAT32 boot sector says about its partition.
#[derive(Debug, PartialEq, Eq)]
pub struct Volume {
    pub sectors: u32,
    pub hidden: u32,
    pub id: u32,
}

pub fn parse_boot_sector(s: &[u8]) -> Option<Volume> {
    let word = |at: usize| u32::from_le_bytes([s[at], s[at + 1], s[at + 2], s[at + 3]]);
    (s.len() >= 512 && s[510..512] == [0x55, 0xAA] && s[11..13] == [0, 2] && s[82..90] == *b"FAT32   ")
        .then(|| Volume { hidden: word(28), sectors: word(32), id: word(67) })
}

/// The partition's new contents.
pub fn image(files: BootFiles, volume: &Volume) -> Result<Vec<u8>, String> {
    let conf = with_fallback(&files.conf).ok_or("limine.conf has no boot entry")?;
    let mut tree = Node::dir();
    tree.insert("EFI/BOOT/BOOTX64.EFI", files.loader);
    tree.insert("limine.conf", conf.into_bytes());
    tree.insert("boot/kernel", files.kernel);
    tree.insert("boot/kernel.prev", files.previous);
    tree.insert("boot/initramfs.tar", files.initramfs);
    fat32::build(volume.sectors, volume.hidden, "RUSTOSESP", volume.id, &tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "timeout: 0\nserial: yes\n\n/rustos\n    protocol: limine\n    path: boot():/boot/kernel\n    module_path: boot():/boot/initramfs.tar\n";

    #[test]
    fn fallback_entry() {
        let out = with_fallback(CONF).unwrap();
        assert_eq!(
            out,
            "timeout: 3\nserial: yes\n\n/rustos\n    protocol: limine\n    path: boot():/boot/kernel\n    module_path: boot():/boot/initramfs.tar\n\n/rustos (previous kernel)\n    protocol: limine\n    path: boot():/boot/kernel.prev\n    module_path: boot():/boot/initramfs.tar\n    cmdline: previous\n"
        );
        // Running it on its own output changes nothing, and a command line is kept.
        assert_eq!(with_fallback(&out).unwrap(), out);
        let with_line = format!("{CONF}    cmdline: nonet\n");
        assert!(with_fallback(&with_line).unwrap().ends_with("    cmdline: nonet previous\n"));
        assert_eq!(with_fallback("timeout: 0\n"), None);
    }

    #[test]
    fn kernels() {
        let mut k = vec![0u8; 100];
        k[..6].copy_from_slice(b"\x7fELF\x02\x01");
        k[16] = 2;
        k[18] = 62;
        k[24..32].copy_from_slice(&0xFFFF_FFFF_8000_1000u64.to_le_bytes());
        assert!(is_kernel(&k));
        k[16] = 3; // a position-independent program
        assert!(!is_kernel(&k));
        assert!(!is_kernel(b"#!/bin/sh"));
    }

    #[test]
    fn image_keeps_the_volume() {
        let volume = Volume { sectors: 131072, hidden: 2048, id: 0x1234_5678 };
        let files = BootFiles { loader: vec![1; 100], conf: CONF.into(), initramfs: vec![2; 5000], kernel: vec![3; 7000], previous: vec![4; 6000] };
        let img = image(files, &volume).unwrap();
        assert_eq!(img.len(), 131072 * 512);
        assert_eq!(parse_boot_sector(&img[..512]), Some(volume));
        assert_eq!(parse_boot_sector(&[0; 512]), None);
    }
}
