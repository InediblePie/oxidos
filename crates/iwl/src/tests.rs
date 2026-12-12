use super::*;

fn record(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut r = [kind.to_le_bytes(), (body.len() as u32).to_le_bytes()].concat();
    r.extend_from_slice(body);
    r.resize(r.len().next_multiple_of(4), 0);
    r
}

fn section(kind: u32, address: u32, data: &[u8]) -> Vec<u8> {
    record(kind, &[&address.to_le_bytes()[..], data].concat())
}

fn file() -> Vec<u8> {
    let mut f = vec![0; HEADER];
    f[4..8].copy_from_slice(&MAGIC.to_le_bytes());
    f[8..12].copy_from_slice(b"test");
    f.extend(section(TLV_SEC_INIT, 0x100, b"abc"));
    f.extend(section(TLV_SEC_RT, 0x800000, b"first"));
    f.extend(section(TLV_SEC_RT, CPU_SEPARATOR, &[0; 4]));
    f.extend(section(TLV_SEC_RT, 0x400000, b"second"));
    f.extend(section(TLV_SEC_RT, PAGING_SEPARATOR, &[0; 4]));
    f.extend(section(TLV_SEC_RT, 0x1000000, b"paged"));
    f.extend(record(TLV_PHY_SKU, &0x1234u32.to_le_bytes()));
    f.extend(record(999, b"unknown"));
    f
}

#[test]
fn parses() {
    let f = file();
    let fw = parse(&f).unwrap();
    assert_eq!((fw.version.as_str(), fw.phy_config), ("test", 0x1234));
    let [one, two] = fw.runtime.processors();
    assert_eq!((one.len(), one[0].data, two.len(), two[0].data), (1, &b"first"[..], 1, &b"second"[..]));
    let [one, two] = fw.init.processors();
    assert_eq!((one.len(), two.len()), (1, 0));
}

#[test]
fn rejects() {
    let f = file();
    assert_eq!(parse(b"nothing").unwrap_err(), Error::NotFirmware);
    assert_eq!(parse(&f[..HEADER]).unwrap_err(), Error::NoImage);
    // Cut anywhere: an error, never a panic.
    for n in 0..f.len() {
        let _ = parse(&f[..n]);
    }
    assert_eq!(parse(&f[..f.len() - 3]).unwrap_err(), Error::Truncated);
}

#[test]
fn receive_buffer() {
    let mut b = vec![0u8; 4096];
    let mut put = |at: usize, code: u8, payload: &[u8]| {
        b[at..at + 4].copy_from_slice(&(4 + payload.len() as u32).to_le_bytes());
        b[at + 4] = code;
        b[at + 8..at + 8 + payload.len()].copy_from_slice(payload);
    };
    put(0, ALIVE, &[0xFE, 0xCA]);
    put(64, 7, &[9; 100]);
    let got: Vec<(u8, usize)> = packets(&b).map(|p| (p.code, p.payload.len())).collect();
    assert_eq!(got, [(ALIVE, 2), (7, 100)]);
    // A length that runs past the buffer ends the list.
    b[0..4].copy_from_slice(&0x3FFFu32.to_le_bytes());
    assert_eq!(packets(&b).count(), 0);
}

/// The pinned firmware, when `cargo xtask fetch iwlwifi-8265` has put it there.
#[test]
fn the_real_file() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/sources/iwlwifi-8265-36.ucode");
    let Ok(data) = std::fs::read(path) else { return };
    let fw = parse(&data).unwrap();
    for (name, image) in [("init", &fw.init), ("runtime", &fw.runtime)] {
        let [one, two] = image.processors();
        println!("{name}: {} sections, {} + {} loaded", image.sections.len(), one.len(), two.len());
        for s in &image.sections {
            println!("  {:#010x} {}", s.address, s.data.len());
        }
        assert!(!one.is_empty() && !two.is_empty());
    }
    println!("{} phy {:#x} paging {}", fw.version, fw.phy_config, fw.paging_size);
    assert_eq!(fw.init.sections.iter().map(|s| s.data.len()).max().map(|n| n <= 0x5_0000), Some(true));
}
