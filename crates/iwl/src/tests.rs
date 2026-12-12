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
    f.extend(record(TLV_SCAN_CHANNELS, &52u32.to_le_bytes()));
    f.extend(record(TLV_DEF_CALIB, &[0u32, 5, 6].map(u32::to_le_bytes).concat()));
    f.extend(record(TLV_DEF_CALIB, &[1u32, 7, 8].map(u32::to_le_bytes).concat()));
    f.extend(record(999, b"unknown"));
    f
}

#[test]
fn parses() {
    let f = file();
    let fw = parse(&f).unwrap();
    assert_eq!((fw.version.as_str(), fw.phy_config), ("test", 0x1234));
    assert_eq!((fw.scan_channels, fw.runtime_calibration, fw.init_calibration), (52, [5, 6], [7, 8]));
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
    println!("scan channels {} calibration {:x?} / {:x?}", fw.scan_channels, fw.runtime_calibration, fw.init_calibration);
    assert_eq!(fw.scan_channels, 52);
    assert!(fw.runtime_calibration != [0; 2] && fw.init_calibration != [0; 2]);
    assert_eq!(fw.init.sections.iter().map(|s| s.data.len()).max().map(|n| n <= 0x5_0000), Some(true));
}

#[test]
fn command_headers() {
    assert_eq!(msg::command(msg::cmd::PHY_DB, 7, &[1, 2]), [0x6C, 0, 7, 0, 1, 2]);
    assert_eq!(msg::command(msg::cmd::PAGING, 9, &[1, 2]), [0x4F, 1, 9, 0, 2, 0, 0, 0, 1, 2]);
}

#[test]
fn command_sizes() {
    // The sizes of the reference driver's structures.
    let channels: Vec<msg::Channel> = (1..=11).map(|number| msg::Channel { number, active: true }).collect();
    assert_eq!(msg::smart_fifo_off().len(), 4 + 8 + 40 + 40);
    assert_eq!(msg::phy_config(0, [0; 2]).len(), 12);
    assert_eq!(msg::aux_queue().len(), 12);
    assert_eq!(msg::add_aux_station().len(), 48);
    assert_eq!(msg::paging(39, &[0x1000; 6]).len(), 12 + 33 * 4);
    assert_eq!(msg::country_query().len(), 28);
    assert_eq!(msg::nvm_read(1, 0).len(), 8);
    assert_eq!(msg::scan_config(3, 3, [2; 6], &channels, 52).len(), 36 + 52);
    let request = msg::scan_request([2; 6], &channels, 52);
    assert_eq!(request.len(), 48 + 52 * 8 + 8 + 4 + 16 + 512 + 20 * 34);
    assert_eq!((request[45], &request[48..56]), (11, &[0, 0, 0, 0, 1, 1, 0, 0][..]));
    // More channels than the firmware has room for are left out.
    assert_eq!(msg::scan_request([2; 6], &channels, 4).len(), request.len() - 48 * 8);
}

#[test]
fn paging_blocks() {
    // 39 pages: five blocks, seven pages in the last.
    let p = msg::paging(39, &[0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x6000]);
    assert_eq!(p[..12], [7, 3, 0, 0, 15, 0, 0, 0, 5, 0, 0, 0]);
    assert_eq!(p[12..20], [1, 0, 0, 0, 2, 0, 0, 0]);
}

#[test]
fn calibration_order() {
    let notification = |kind: u16, data: &[u8]| [&kind.to_le_bytes()[..], &(data.len() as u16).to_le_bytes(), data].concat();
    let mut db = msg::Calibration::default();
    assert!(!db.complete());
    for (kind, data) in [(5, [1, 0, 50]), (4, [2, 0, 40]), (2, [20, 0, 0]), (4, [0, 0, 30]), (1, [10, 0, 0]), (4, [2, 0, 41])] {
        db.store(&notification(kind, &data)).unwrap();
    }
    assert!(db.complete());
    let sent: Vec<Vec<u8>> = db.commands().collect();
    let kinds_and_firsts: Vec<(u8, u8, u8)> = sent.iter().map(|c| (c[0], c[4], c[6])).collect();
    assert_eq!(kinds_and_firsts, [(1, 10, 0), (2, 20, 0), (4, 0, 30), (4, 2, 41), (5, 1, 50)]);
    // Unknown kinds and short messages are not kept.
    assert_eq!(db.store(&notification(9, &[0; 4])), None);
    assert_eq!(db.store(&[1, 0, 9, 0]), None);
    assert_eq!(db.len(), 5);
}

#[test]
fn nvm() {
    let sw = 0x0E00u16.to_le_bytes();
    // Antennas A and B for both directions, both bands.
    let phy_sku = [0x3300_0000u32, 3].map(u32::to_le_bytes).concat();
    let mut regulatory = vec![0u8; 0x600 * 2];
    regulatory[0] = 9; // channel 1: valid and active
    regulatory[14 * 2] = 1; // channel 36: valid, listen first
    regulatory[0x4C7 * 2] = 7;
    let mac = [0, 0, 0x02, 1, 2, 3, 4, 5];
    let n = msg::parse_nvm(&sw, &regulatory, &phy_sku, &mac).unwrap();
    assert_eq!((n.tx_antennas, n.rx_antennas, n.band_5ghz, n.location_rules), (3, 3, true, true));
    assert_eq!(n.mac, Some([2, 1, 2, 3, 4, 5]));
    assert_eq!(n.channels, [msg::Channel { number: 1, active: true }, msg::Channel { number: 36, active: false }]);
    // No address there, no 5 GHz.
    let n = msg::parse_nvm(&sw, &regulatory, &[0x3300_0000u32, 1].map(u32::to_le_bytes).concat(), &[]).unwrap();
    assert_eq!((n.mac, n.channels.len()), (None, 1));
    assert_eq!(msg::mac_from_registers(0x0211_2233, 0x0000_4455), [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
}

#[test]
fn answers() {
    assert_eq!(msg::nvm_piece(&[0, 0, 2, 0, 1, 0, 0, 0, 7, 8]), Some(&[7, 8][..]));
    assert_eq!(msg::nvm_piece(&[0, 0, 2, 0, 1, 0, 1, 0, 7, 8]), None);
    assert!(msg::station_added(&[1, 0, 0, 0]));
    assert!(!msg::station_added(&[2, 0, 0, 0]));
    let mut alive = vec![0u8; 68];
    alive[..2].copy_from_slice(&0xCAFEu16.to_le_bytes());
    alive[40..44].copy_from_slice(&0x81_7080u32.to_le_bytes());
    assert_eq!(msg::alive(&alive).map(|a| (a.ok, a.scheduler)), Some((true, 0x81_7080)));
    assert_eq!(msg::alive(&alive[..40]), None);
    let mut info = [0u8; 68];
    info[4] = 9;
    info[22] = 11;
    info[28] = 60;
    info[29] = 47;
    assert_eq!(msg::radio(&info), Some(msg::Radio { channel: 11, time: 9, signal: Some(-47) }));
    let frame = [3, 0, 0, 0, 0x80, 1, 2, 3, 0, 0, 0];
    assert_eq!(msg::received(&frame), Some((&[0x80, 1, 2][..], 3)));
    assert_eq!(msg::received(&[3, 0, 0, 0, 0x80, 1, 2, 1, 0, 0, 0]), None);
    assert!(msg::decrypted(0x0A43));
    // No MIC check, another cipher, not decrypted.
    assert!(![0x0A03, 0x0943, 0x0243].into_iter().any(msg::decrypted));
    assert_eq!(msg::received(&frame[..9]), None);
}

#[test]
fn join_command_sizes() {
    let link = msg::Link { own: [2; 6], bssid: [4; 6], channel: 36, beacon_interval: 100, short_slot: true };
    assert_eq!(msg::phy_context(msg::Change::Add, 36, 3, 3).len(), 36);
    let before = msg::mac_context(msg::Change::Add, &link, None);
    let association = msg::Association { aid: 5, dtim_count: 1, dtim_period: 3, tsf: 1000, card_time: 7 };
    let after = msg::mac_context(msg::Change::Modify, &link, Some(&association));
    assert_eq!((before.len(), after.len()), (148, 148));
    // Associated: beacons are no longer asked for, and the station's part is filled in.
    assert_eq!((before[52], after[52]), (1 << 2 | 1 << 6, 1 << 2));
    assert!(before[100..].iter().all(|&b| b == 0));
    assert_eq!(after[100..112], [1, 0, 0, 0, 7, 0x90, 1, 0, 0xE8, 0x93, 1, 0]);
    assert_eq!(msg::binding().len(), 24);
    assert_eq!(msg::add_ap_station([4; 6]).len(), 48);
    assert_eq!(msg::data_queue().len(), 12);
    assert_eq!(msg::time_event(900, 50).len(), 36);
    assert_eq!(msg::link_quality(1).len(), 88);
    assert_eq!(msg::multicast_filter([4; 6]).len(), 12);
    assert_eq!(msg::time_quota().len(), 64);
    assert_eq!(msg::add_key(&[1; 16], None).len(), 64);
    assert_eq!(msg::add_key(&[1; 16], Some(2))[..4], [0, 1, 0x0A, 0x42]);
}

#[test]
fn transmit_command() {
    let mut header = [0u8; 24];
    header[4] = 0x10; // to one station
    let c = msg::transmit(9, &header, 100, msg::Kind::Data, Some(&[7; 16]), 36, 0x12_3456_0000);
    assert_eq!(c.len(), 4 + 56 + 24);
    assert_eq!(c[..6], [0x1C, 0, 9, 5, 124, 0]);
    // Acknowledged, from the rate table, no rate of its own, encrypted.
    assert_eq!(c[8..12], [0x18, 0x30, 0, 0]);
    assert_eq!((&c[16..20], c[21], &c[24..40]), (&[0; 4][..], 2, &[7; 16][..]));
    assert_eq!(c[48..52], [0x0C, 0, 0x56, 0x34]);
    let m = msg::transmit(0, &header, 6, msg::Kind::Management { association_request: false }, None, 1, 0);
    assert_eq!((m[8] & 0x10, &m[16..20]), (0, &[10, 0x42, 0, 0][..]));
    // A group address is not acknowledged.
    header[4] = 0xFF;
    assert_eq!(msg::transmit(0, &header, 0, msg::Kind::Data, None, 36, 0)[8] & 8, 0);
}

#[test]
fn packet_numbers() {
    let h = msg::ccmp_header(0x0605_0403_0201);
    assert_eq!(h, [1, 2, 0, 0x20, 3, 4, 5, 6]);
    assert_eq!(msg::ccmp_packet_number(&h), Some((0, 0x0605_0403_0201)));
    let mut group = h;
    group[3] |= 2 << 6;
    assert_eq!(msg::ccmp_packet_number(&group), Some((2, 0x0605_0403_0201)));
    assert_eq!(msg::ccmp_packet_number(&[0; 8]), None);
    assert_eq!(msg::ccmp_packet_number(&h[..7]), None);
    let mut answer = [0u8; 40];
    answer[36] = 1;
    assert!(msg::transmitted(&answer));
    answer[36] = 0x83;
    assert!(!msg::transmitted(&answer));
}
