//! Minimal FAT32 image writer (512-byte sectors, 1 sector per cluster) for the EFI System
//! Partition: no external tools needed (`mkfs.vfat`/`mtools` are not always installed).
//! Long file names are written so names like `limine.conf` keep their exact case.

use std::collections::{BTreeMap, HashSet};

pub enum Node {
    File(Vec<u8>),
    Dir(BTreeMap<String, Node>),
}

impl Node {
    pub fn dir() -> Node {
        Node::Dir(BTreeMap::new())
    }

    /// Add a file at `path` ("a/b/c"), creating the directories on the way.
    pub fn insert(&mut self, path: &str, data: Vec<u8>) {
        let Node::Dir(children) = self else { panic!("not a directory") };
        match path.split_once('/') {
            None => {
                children.insert(path.to_string(), Node::File(data));
            }
            Some((d, rest)) => children.entry(d.to_string()).or_insert_with(Node::dir).insert(rest, data),
        }
    }
}

const SECTOR: usize = 512;
const RESERVED: u32 = 32;
const EOC: u32 = 0x0FFF_FFFF;
const DATE: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;

struct Fat {
    img: Vec<u8>,
    fat: Vec<u32>,
    data_start: usize, // sector of cluster 2
    clusters: u32,
    next: u32,
}

impl Fat {
    fn alloc(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        if self.next - 2 + n > self.clusters {
            return Err("EFI system partition is too small for the boot files".into());
        }
        let first = self.next;
        for i in 0..n {
            self.fat[(first + i) as usize] = if i + 1 == n { EOC } else { first + i + 1 };
        }
        self.next += n;
        Ok(first)
    }

    fn cluster_range(&self, first: u32, n: u32) -> std::ops::Range<usize> {
        let s = (self.data_start + (first - 2) as usize) * SECTOR;
        s..s + n as usize * SECTOR
    }
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |s, &b| (s >> 1).wrapping_add(s << 7).wrapping_add(b))
}

fn valid_short_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || "!#$%&'()-@^_`{}~".contains(c)
}

/// Returns (11-byte short name, whether a long-name entry is needed).
fn short_name(name: &str, used: &mut HashSet<[u8; 11]>) -> ([u8; 11], bool) {
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    let plain = !base.is_empty() && base.len() <= 8 && ext.len() <= 3 && base.chars().chain(ext.chars()).all(valid_short_char);
    let fill = |b: &str, e: &str| {
        let mut out = [b' '; 11];
        out[..b.len()].copy_from_slice(b.as_bytes());
        out[8..8 + e.len()].copy_from_slice(e.as_bytes());
        out
    };
    if plain {
        let s = fill(base, ext);
        assert!(used.insert(s), "duplicate short name {name}");
        return (s, false);
    }
    let clean = |s: &str| s.to_uppercase().chars().filter(|&c| valid_short_char(c)).collect::<String>();
    let (b, e) = (clean(base), clean(ext));
    let e = &e[..e.len().min(3)];
    for n in 1.. {
        let tail = format!("~{n}");
        let keep = &b[..b.len().min(8 - tail.len())];
        let s = fill(&format!("{keep}{tail}"), e);
        if used.insert(s) {
            return (s, true);
        }
    }
    unreachable!()
}

fn dir_entry(short: &[u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(short);
    e[11] = attr;
    e[14..16].copy_from_slice(&0u16.to_le_bytes());
    e[16..18].copy_from_slice(&DATE.to_le_bytes());
    e[18..20].copy_from_slice(&DATE.to_le_bytes());
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[24..26].copy_from_slice(&DATE.to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

fn lfn_entries(name: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    let count = units.len().div_ceil(13);
    if units.len() % 13 != 0 {
        units.push(0);
    }
    units.resize(count * 13, 0xFFFF);
    let sum = lfn_checksum(short);
    let mut out = Vec::new();
    for i in (0..count).rev() {
        let mut e = [0u8; 32];
        e[0] = (i + 1) as u8 | if i + 1 == count { 0x40 } else { 0 };
        e[11] = 0x0F;
        e[13] = sum;
        let chunk = &units[i * 13..i * 13 + 13];
        let slots = (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2));
        for (u, o) in chunk.iter().zip(slots) {
            e[o..o + 2].copy_from_slice(&u.to_le_bytes());
        }
        out.push(e);
    }
    out
}

fn write_tree(f: &mut Fat, children: &BTreeMap<String, Node>, own: u32, parent: u32, is_root: bool) -> Result<(), String> {
    let mut used = HashSet::new();
    let mut entries: Vec<[u8; 32]> = Vec::new();
    if !is_root {
        let mut dot = [b' '; 11];
        dot[0] = b'.';
        entries.push(dir_entry(&dot, 0x10, own, 0));
        dot[1] = b'.';
        entries.push(dir_entry(&dot, 0x10, parent, 0));
    }
    for (name, node) in children {
        let (short, lfn) = short_name(name, &mut used);
        let (attr, cluster, size) = match node {
            Node::File(data) => {
                let n = data.len().div_ceil(SECTOR) as u32;
                let c = f.alloc(n)?;
                if n > 0 {
                    let r = f.cluster_range(c, n);
                    f.img[r.start..r.start + data.len()].copy_from_slice(data);
                }
                (0x20, c, data.len() as u32)
            }
            Node::Dir(sub) => {
                let c = f.alloc(dir_clusters(sub, false))?;
                write_tree(f, sub, c, if is_root { 0 } else { own }, false)?; // '..' of a top-level dir is 0
                (0x10, c, 0)
            }
        };
        if lfn {
            entries.extend(lfn_entries(name, &short));
        }
        entries.push(dir_entry(&short, attr, cluster, size));
    }
    let r = f.cluster_range(own, dir_clusters_for(entries.len()));
    for (i, e) in entries.iter().enumerate() {
        f.img[r.start + i * 32..r.start + (i + 1) * 32].copy_from_slice(e);
    }
    Ok(())
}

fn dir_clusters_for(entries: usize) -> u32 {
    (entries + 1).div_ceil(SECTOR / 32) as u32 // +1: keep a terminating free entry
}

fn dir_clusters(children: &BTreeMap<String, Node>, is_root: bool) -> u32 {
    let mut used = HashSet::new();
    let mut n = if is_root { 0 } else { 2 };
    for name in children.keys() {
        let (short, lfn) = short_name(name, &mut used);
        n += 1 + if lfn { lfn_entries(name, &short).len() } else { 0 };
    }
    dir_clusters_for(n)
}

/// Build a FAT32 volume of `total_sectors` sectors containing `root`. `hidden` is the LBA of the
/// partition on its disk (stored in the BPB).
pub fn build(total_sectors: u32, hidden: u32, label: &str, volume_id: u32, root: &Node) -> Result<Vec<u8>, String> {
    let Node::Dir(children) = root else { panic!("root must be a directory") };
    // Size the FAT: it must cover all clusters that remain after reserved sectors and itself.
    let mut fat_sectors = 1u32;
    let clusters = loop {
        let clusters = total_sectors - RESERVED - 2 * fat_sectors;
        let need = ((clusters + 2) * 4).div_ceil(SECTOR as u32);
        if need <= fat_sectors {
            break clusters;
        }
        fat_sectors = need;
    };
    if clusters < 65525 {
        return Err("partition too small to be FAT32 (needs at least 65525 clusters)".into());
    }
    let data_start = (RESERVED + 2 * fat_sectors) as usize;
    let mut f = Fat { img: vec![0; total_sectors as usize * SECTOR], fat: vec![0; clusters as usize + 2], data_start, clusters, next: 2 };
    f.fat[0] = 0x0FFF_FFF8;
    f.fat[1] = EOC;
    let root_cluster = f.alloc(dir_clusters(children, true))?;
    assert_eq!(root_cluster, 2);
    write_tree(&mut f, children, 2, 0, true)?;

    // Boot sector (and its backup at sector 6), FSInfo (and backup at 7).
    let mut bs = [0u8; SECTOR];
    bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bs[3..11].copy_from_slice(b"MSWIN4.1");
    bs[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    bs[13] = 1; // sectors per cluster
    bs[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    bs[16] = 2; // FATs
    bs[21] = 0xF8;
    bs[24..26].copy_from_slice(&63u16.to_le_bytes());
    bs[26..28].copy_from_slice(&255u16.to_le_bytes());
    bs[28..32].copy_from_slice(&hidden.to_le_bytes());
    bs[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    bs[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    bs[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
    bs[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo
    bs[50..52].copy_from_slice(&6u16.to_le_bytes()); // backup boot sector
    bs[64] = 0x80;
    bs[66] = 0x29;
    bs[67..71].copy_from_slice(&volume_id.to_le_bytes());
    let mut lab = [b' '; 11];
    lab[..label.len()].copy_from_slice(label.as_bytes());
    bs[71..82].copy_from_slice(&lab);
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;
    let mut info = [0u8; SECTOR];
    info[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    info[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    info[488..492].copy_from_slice(&(clusters - (f.next - 2)).to_le_bytes());
    info[492..496].copy_from_slice(&f.next.to_le_bytes());
    info[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
    for (sector, data) in [(0, &bs), (1, &info), (6, &bs), (7, &info)] {
        f.img[sector * SECTOR..(sector + 1) * SECTOR].copy_from_slice(data);
    }
    let fat_bytes: Vec<u8> = f.fat.iter().flat_map(|e| e.to_le_bytes()).collect();
    for copy in 0..2 {
        let at = (RESERVED + copy * fat_sectors) as usize * SECTOR;
        f.img[at..at + fat_bytes.len()].copy_from_slice(&fat_bytes);
    }
    Ok(f.img)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le32(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }

    /// Independent reader: follow directories and FAT chains, decoding long names.
    fn read(img: &[u8], path: &str) -> Option<Vec<u8>> {
        let fat_start = u16::from_le_bytes([img[14], img[15]]) as usize;
        let fat_sectors = le32(img, 36) as usize;
        let data_start = fat_start + 2 * fat_sectors;
        let fat = |c: u32| le32(img, fat_start * SECTOR + c as usize * 4) & 0x0FFF_FFFF;
        let chain = |first: u32| {
            let mut out = Vec::new();
            let mut c = first;
            while c >= 2 && c < 0x0FFF_FFF8 {
                out.extend_from_slice(&img[(data_start + c as usize - 2) * SECTOR..][..SECTOR]);
                c = fat(c);
            }
            out
        };
        let mut cluster = le32(img, 44);
        let mut size = u32::MAX;
        for part in path.split('/') {
            let dir = chain(cluster);
            #[allow(unused_assignments)]
            let mut name = String::new();
            let mut lfn: Vec<u16> = Vec::new();
            let mut found = None;
            for e in dir.chunks_exact(32) {
                if e[0] == 0 {
                    break;
                }
                if e[0] == 0xE5 {
                    continue;
                }
                if e[11] == 0x0F {
                    let mut u = Vec::new();
                    for o in (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2)) {
                        u.push(u16::from_le_bytes([e[o], e[o + 1]]));
                    }
                    let mut part: Vec<u16> = u.into_iter().take_while(|&x| x != 0 && x != 0xFFFF).collect();
                    part.extend(lfn.iter());
                    lfn = part;
                    continue;
                }
                name = if lfn.is_empty() {
                    let b = String::from_utf8_lossy(&e[..8]).trim_end().to_string();
                    let x = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
                    if x.is_empty() { b } else { format!("{b}.{x}") }
                } else {
                    // checksum must match the short name
                    assert_eq!(e_checksum(e), dir_lfn_sum(&dir, e), "bad LFN checksum");
                    String::from_utf16(&lfn).unwrap()
                };
                lfn.clear();
                if name.eq_ignore_ascii_case(part) {
                    found = Some((((e[20] as u32 | (e[21] as u32) << 8) << 16) | u16::from_le_bytes([e[26], e[27]]) as u32, le32(e, 28)));
                    break;
                }
            }
            let (c, s) = found?;
            cluster = c;
            size = s;
        }
        let mut data = chain(cluster);
        data.truncate(size as usize);
        Some(data)
    }

    fn e_checksum(e: &[u8]) -> u8 {
        lfn_checksum(e[..11].try_into().unwrap())
    }
    fn dir_lfn_sum(dir: &[u8], short: &[u8]) -> u8 {
        let at = short.as_ptr() as usize - dir.as_ptr() as usize;
        dir[at - 32 + 13]
    }

    #[test]
    fn files_and_long_names_round_trip() {
        let mut root = Node::dir();
        let big: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        root.insert("EFI/BOOT/BOOTX64.EFI", b"efi".to_vec());
        root.insert("limine.conf", b"timeout: 0\n".to_vec());
        root.insert("boot/kernel", big.clone());
        root.insert("boot/initramfs.tar", vec![7; 513]);
        root.insert("boot/empty", vec![]);
        let img = build(131_072, 2048, "RUSTOSESP", 0x1234, &root).unwrap();
        assert_eq!(&img[510..512], &[0x55, 0xAA]);
        assert_eq!(read(&img, "EFI/BOOT/BOOTX64.EFI").unwrap(), b"efi");
        assert_eq!(read(&img, "limine.conf").unwrap(), b"timeout: 0\n");
        assert_eq!(read(&img, "boot/kernel").unwrap(), big);
        assert_eq!(read(&img, "boot/initramfs.tar").unwrap(), vec![7; 513]);
        assert_eq!(read(&img, "boot/empty").unwrap(), Vec::<u8>::new());
        assert!(read(&img, "boot/nothing").is_none());
        // backup boot sector
        assert_eq!(img[..SECTOR], img[6 * SECTOR..7 * SECTOR]);
    }

    #[test]
    fn many_long_names_get_unique_short_names() {
        let mut root = Node::dir();
        for i in 0..40 {
            root.insert(&format!("a long file name number {i}.txt"), vec![i as u8; 10]);
        }
        let img = build(131_072, 0, "X", 1, &root).unwrap();
        for i in 0..40 {
            assert_eq!(read(&img, &format!("a long file name number {i}.txt")).unwrap(), vec![i as u8; 10]);
        }
    }

    #[test]
    fn too_much_data_is_an_error() {
        let mut root = Node::dir();
        root.insert("big", vec![0; 140_000 * 512]);
        assert!(build(131_072, 0, "X", 1, &root).is_err());
    }
}
