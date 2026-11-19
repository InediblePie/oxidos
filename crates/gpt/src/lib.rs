//! GUID Partition Table: parse (kernel and host) and build (host image tools).
//!
//! Pure logic, host-testable with `cargo test -p gpt`. All sizes assume 512-byte logical
//! sectors, which is what virtio-blk and the images we build use.
#![no_std]
extern crate alloc;

use alloc::{string::String, vec::Vec};

pub const SECTOR: usize = 512;
/// Number of partition entries we write (the usual minimum: 128 x 128 bytes = 32 sectors).
pub const ENTRY_COUNT: usize = 128;
pub const ENTRY_SIZE: usize = 128;
/// Sectors used by the entry array.
pub const ENTRY_SECTORS: u64 = (ENTRY_COUNT * ENTRY_SIZE / SECTOR) as u64;
/// Sectors a reader must fetch from LBA 0 to see the primary header and the whole entry array.
pub const PRIMARY_SECTORS: usize = 2 + ENTRY_SECTORS as usize;

/// A GUID in its on-disk (mixed-endian) byte layout.
pub type Guid = [u8; 16];

/// Build the on-disk bytes of `aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee`.
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]
}

/// EFI System Partition.
pub const TYPE_ESP: Guid = guid(0xC12A7328, 0xF81F, 0x11D2, [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]);
/// Our own partition type: the rust_os root filesystem, an RFS volume (docs/FS.md) mounted at `/`
/// (ADR 0012). Arbitrary but fixed.
pub const TYPE_RUSTOS_ROOT: Guid = guid(0x5C0E6C45, 0x3D0E, 0x4C2B, [0x9B, 0x68, 0x7B, 0x1C, 0x8F, 0x2A, 0x6A, 0x12]);
/// The type of the old `rustos-data` partition (an RFS volume mounted at `/data`, before ADR
/// 0012). Not mounted any more; only recognised to tell the user that the disk needs a reinstall.
pub const TYPE_RUSTOS_DATA_OLD: Guid = guid(0x5C0E6C45, 0x3D0E, 0x4C2B, [0x9B, 0x68, 0x7B, 0x1C, 0x8F, 0x2A, 0x6A, 0x11]);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub type_guid: Guid,
    pub unique_guid: Guid,
    pub first_lba: u64,
    /// Inclusive.
    pub last_lba: u64,
    pub name: String,
}

impl Entry {
    pub fn sectors(&self) -> u64 {
        self.last_lba - self.first_lba + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Buffer too short to hold the header or the entry array.
    Short,
    /// No "EFI PART" signature (the disk is not GPT-partitioned).
    NoSignature,
    BadHeaderCrc,
    BadEntriesCrc,
    /// Header describes an entry layout we do not support.
    Unsupported,
}

/// CRC-32 (IEEE, reflected), as used by GPT.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Parse the primary GPT from `disk`, which must hold at least the first [`PRIMARY_SECTORS`]
/// sectors of the device (LBA 0 onwards). Returns the used entries.
pub fn parse(disk: &[u8]) -> Result<Vec<Entry>, Error> {
    if disk.len() < SECTOR * 2 {
        return Err(Error::Short);
    }
    let h = &disk[SECTOR..SECTOR * 2];
    if &h[0..8] != b"EFI PART" {
        return Err(Error::NoSignature);
    }
    let header_size = u32_at(h, 12) as usize;
    if !(92..=SECTOR).contains(&header_size) {
        return Err(Error::Unsupported);
    }
    let stored = u32_at(h, 16);
    let mut copy = [0u8; SECTOR];
    copy[..header_size].copy_from_slice(&h[..header_size]);
    copy[16..20].fill(0);
    if crc32(&copy[..header_size]) != stored {
        return Err(Error::BadHeaderCrc);
    }
    let entries_lba = u64_at(h, 72);
    let count = u32_at(h, 80) as usize;
    let size = u32_at(h, 84) as usize;
    if size < 128 || size % 8 != 0 || entries_lba != 2 {
        return Err(Error::Unsupported); // we only read the array right after the header
    }
    let bytes = count.checked_mul(size).ok_or(Error::Unsupported)?;
    let start = (entries_lba as usize) * SECTOR;
    let arr = disk.get(start..start + bytes).ok_or(Error::Short)?;
    if crc32(arr) != u32_at(h, 88) {
        return Err(Error::BadEntriesCrc);
    }
    let mut out = Vec::new();
    for e in arr.chunks_exact(size) {
        if e[..16].iter().all(|&b| b == 0) {
            continue; // unused slot
        }
        let units: Vec<u16> = e[56..128]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        out.push(Entry {
            type_guid: e[0..16].try_into().unwrap(),
            unique_guid: e[16..32].try_into().unwrap(),
            first_lba: u64_at(e, 32),
            last_lba: u64_at(e, 40),
            name: char::decode_utf16(units).map(|r| r.unwrap_or('?')).collect(),
        });
    }
    Ok(out)
}

/// First entry of the given partition type.
pub fn find_type(entries: &[Entry], type_guid: &Guid) -> Option<Entry> {
    entries.iter().find(|e| &e.type_guid == type_guid).cloned()
}

/// The pieces of a freshly built table, ready to be written to the device.
pub struct Tables {
    /// Sectors 0..[`PRIMARY_SECTORS`]: protective MBR, primary header, entry array.
    pub primary: Vec<u8>,
    /// The last `ENTRY_SECTORS + 1` sectors of the device: backup entry array, then backup header.
    pub backup: Vec<u8>,
}

fn header(total: u64, disk_guid: &Guid, entries_crc: u32, primary: bool) -> [u8; SECTOR] {
    let last_usable = total - 2 - ENTRY_SECTORS;
    let (my, other, entries_lba) = if primary { (1, total - 1, 2) } else { (total - 1, 1, total - 1 - ENTRY_SECTORS) };
    let mut h = [0u8; SECTOR];
    h[0..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[24..32].copy_from_slice(&my.to_le_bytes());
    h[32..40].copy_from_slice(&other.to_le_bytes());
    h[40..48].copy_from_slice(&(2 + ENTRY_SECTORS).to_le_bytes()); // first usable
    h[48..56].copy_from_slice(&last_usable.to_le_bytes());
    h[56..72].copy_from_slice(disk_guid);
    h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    h[80..84].copy_from_slice(&(ENTRY_COUNT as u32).to_le_bytes());
    h[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
    h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let crc = crc32(&h[..92]);
    h[16..20].copy_from_slice(&crc.to_le_bytes());
    h
}

/// Largest LBA the partitions of a `total_sectors` device may use.
pub fn last_usable_lba(total_sectors: u64) -> u64 {
    total_sectors - 2 - ENTRY_SECTORS
}

/// Build a protective MBR plus primary and backup GPT for a device of `total_sectors`.
/// Panics if there are more than [`ENTRY_COUNT`] entries or one lies outside the usable range.
pub fn build(total_sectors: u64, disk_guid: &Guid, parts: &[Entry]) -> Tables {
    assert!(parts.len() <= ENTRY_COUNT);
    let mut arr = alloc::vec![0u8; ENTRY_COUNT * ENTRY_SIZE];
    for (e, slot) in parts.iter().zip(arr.chunks_exact_mut(ENTRY_SIZE)) {
        assert!(e.first_lba >= 2 + ENTRY_SECTORS && e.last_lba <= last_usable_lba(total_sectors) && e.first_lba <= e.last_lba);
        slot[0..16].copy_from_slice(&e.type_guid);
        slot[16..32].copy_from_slice(&e.unique_guid);
        slot[32..40].copy_from_slice(&e.first_lba.to_le_bytes());
        slot[40..48].copy_from_slice(&e.last_lba.to_le_bytes());
        for (i, u) in e.name.encode_utf16().take(36).enumerate() {
            slot[56 + 2 * i..58 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
    }
    let crc = crc32(&arr);

    let mut primary = alloc::vec![0u8; PRIMARY_SECTORS * SECTOR];
    // Protective MBR: one 0xEE partition covering the disk.
    let p = &mut primary[446..462];
    p[0] = 0x00;
    p[1..4].copy_from_slice(&[0x00, 0x02, 0x00]); // CHS of LBA 1
    p[4] = 0xEE;
    p[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    p[8..12].copy_from_slice(&1u32.to_le_bytes());
    p[12..16].copy_from_slice(&u32::try_from(total_sectors - 1).unwrap_or(u32::MAX).to_le_bytes());
    primary[510] = 0x55;
    primary[511] = 0xAA;
    primary[SECTOR..2 * SECTOR].copy_from_slice(&header(total_sectors, disk_guid, crc, true));
    primary[2 * SECTOR..].copy_from_slice(&arr);

    let mut backup = arr;
    backup.extend_from_slice(&header(total_sectors, disk_guid, crc, false));
    Tables { primary, backup }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(first: u64, last: u64, ty: Guid, name: &str) -> Entry {
        Entry { type_guid: ty, unique_guid: [7; 16], first_lba: first, last_lba: last, name: name.into() }
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn guid_layout_is_mixed_endian() {
        assert_eq!(&TYPE_ESP[..8], &[0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11]);
    }

    #[test]
    fn build_then_parse_round_trips() {
        let total = 1 << 20;
        let parts = [part(2048, 4095, TYPE_ESP, "EFI"), part(4096, 100_000, TYPE_RUSTOS_ROOT, "rustos-root")];
        let t = build(total, &[1; 16], &parts);
        let got = parse(&t.primary).unwrap();
        assert_eq!(got, parts);
        assert_eq!(find_type(&got, &TYPE_RUSTOS_ROOT).unwrap().name, "rustos-root");
        assert_eq!(t.backup.len(), (ENTRY_SECTORS as usize + 1) * SECTOR);
        assert_eq!(&t.primary[510..512], &[0x55, 0xAA]);
    }

    #[test]
    fn corruption_is_detected() {
        let t = build(1 << 20, &[1; 16], &[part(2048, 4095, TYPE_ESP, "EFI")]);
        let mut bad = t.primary.clone();
        bad[SECTOR + 40] ^= 1;
        assert_eq!(parse(&bad), Err(Error::BadHeaderCrc));
        let mut bad = t.primary.clone();
        bad[2 * SECTOR + 33] ^= 1;
        assert_eq!(parse(&bad), Err(Error::BadEntriesCrc));
        assert_eq!(parse(&alloc::vec![0u8; 4 * SECTOR]), Err(Error::NoSignature));
        assert_eq!(parse(&t.primary[..SECTOR]), Err(Error::Short));
    }

    #[test]
    fn backup_header_points_back_at_primary() {
        let total = 1 << 20;
        let t = build(total, &[1; 16], &[part(2048, 4095, TYPE_ESP, "EFI")]);
        let h = &t.backup[ENTRY_SECTORS as usize * SECTOR..];
        assert_eq!(u64_at(h, 24), total - 1);
        assert_eq!(u64_at(h, 32), 1);
        assert_eq!(u64_at(h, 72), total - 1 - ENTRY_SECTORS);
    }
}
