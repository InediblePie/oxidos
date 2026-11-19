//! USB mass storage: bulk-only transport (BBB) wrappers and the SCSI commands we need.

pub const CBW_LEN: usize = 31;
pub const CSW_LEN: usize = 13;
const CBW_SIG: u32 = 0x4342_5355; // "USBC"
const CSW_SIG: u32 = 0x5342_5355; // "USBS"

/// Class/subclass/protocol of a SCSI bulk-only interface.
pub const SUBCLASS_SCSI: u8 = 6;
pub const PROTOCOL_BBB: u8 = 0x50;

/// Command Block Wrapper. `data_in`: the data stage (if any) goes device -> host.
pub fn cbw(tag: u32, data_len: u32, data_in: bool, cdb: &[u8]) -> [u8; CBW_LEN] {
    assert!(cdb.len() <= 16);
    let mut b = [0u8; CBW_LEN];
    b[0..4].copy_from_slice(&CBW_SIG.to_le_bytes());
    b[4..8].copy_from_slice(&tag.to_le_bytes());
    b[8..12].copy_from_slice(&data_len.to_le_bytes());
    b[12] = if data_in { 0x80 } else { 0 };
    b[13] = 0; // LUN 0
    b[14] = cdb.len() as u8;
    b[15..15 + cdb.len()].copy_from_slice(cdb);
    b
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CswError {
    BadSignature,
    TagMismatch,
    /// The device reported a failed command (status 1).
    Failed,
    /// Phase error (status 2): a reset recovery is required.
    PhaseError,
}

/// Validate a Command Status Wrapper; returns the data residue.
pub fn parse_csw(b: &[u8], tag: u32) -> Result<u32, CswError> {
    if b.len() < CSW_LEN || u32::from_le_bytes(b[0..4].try_into().unwrap()) != CSW_SIG {
        return Err(CswError::BadSignature);
    }
    if u32::from_le_bytes(b[4..8].try_into().unwrap()) != tag {
        return Err(CswError::TagMismatch);
    }
    match b[12] {
        0 => Ok(u32::from_le_bytes(b[8..12].try_into().unwrap())),
        1 => Err(CswError::Failed),
        _ => Err(CswError::PhaseError),
    }
}

pub const TEST_UNIT_READY: [u8; 6] = [0x00, 0, 0, 0, 0, 0];
pub const READ_CAPACITY_10: [u8; 10] = [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0];
pub const REQUEST_SENSE: [u8; 6] = [0x03, 0, 0, 0, 18, 0];
pub const SYNCHRONIZE_CACHE_10: [u8; 10] = [0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn rw10(op: u8, lba: u32, sectors: u16) -> [u8; 10] {
    let l = lba.to_be_bytes();
    let n = sectors.to_be_bytes();
    [op, 0, l[0], l[1], l[2], l[3], 0, n[0], n[1], 0]
}

pub fn read10(lba: u32, sectors: u16) -> [u8; 10] {
    rw10(0x28, lba, sectors)
}

pub fn write10(lba: u32, sectors: u16) -> [u8; 10] {
    rw10(0x2A, lba, sectors)
}

/// Decode READ CAPACITY(10): (total sectors, bytes per sector). `None` if the disk is bigger
/// than the 32-bit command can describe (it then reports 0xFFFFFFFF).
pub fn parse_capacity(b: &[u8]) -> Option<(u64, u32)> {
    if b.len() < 8 {
        return None;
    }
    let last = u32::from_be_bytes(b[0..4].try_into().unwrap());
    let size = u32::from_be_bytes(b[4..8].try_into().unwrap());
    (last != u32::MAX && size != 0).then_some((last as u64 + 1, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbw_layout() {
        let b = cbw(0xAABBCCDD, 4096, true, &read10(0x0102_0304, 8));
        assert_eq!(&b[0..4], b"USBC");
        assert_eq!(&b[4..8], &0xAABBCCDDu32.to_le_bytes());
        assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()), 4096);
        assert_eq!((b[12], b[13], b[14]), (0x80, 0, 10));
        assert_eq!(&b[15..25], &[0x28, 0, 1, 2, 3, 4, 0, 0, 8, 0]);
        assert_eq!(cbw(1, 0, false, &TEST_UNIT_READY)[12], 0);
    }

    #[test]
    fn csw_validation() {
        let mut c = [0u8; 13];
        c[0..4].copy_from_slice(b"USBS");
        c[4..8].copy_from_slice(&7u32.to_le_bytes());
        c[8..12].copy_from_slice(&512u32.to_le_bytes());
        assert_eq!(parse_csw(&c, 7), Ok(512));
        assert_eq!(parse_csw(&c, 8), Err(CswError::TagMismatch));
        c[12] = 1;
        assert_eq!(parse_csw(&c, 7), Err(CswError::Failed));
        c[12] = 2;
        assert_eq!(parse_csw(&c, 7), Err(CswError::PhaseError));
        c[0] = 0;
        assert_eq!(parse_csw(&c, 7), Err(CswError::BadSignature));
        assert_eq!(parse_csw(&c[..5], 7), Err(CswError::BadSignature));
    }

    #[test]
    fn scsi_commands_and_capacity() {
        assert_eq!(write10(1, 1)[0], 0x2A);
        assert_eq!(parse_capacity(&[0, 0, 0x0F, 0xFF, 0, 0, 2, 0]), Some((4096, 512)));
        assert_eq!(parse_capacity(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 2, 0]), None);
        assert_eq!(parse_capacity(&[0; 4]), None);
    }
}
