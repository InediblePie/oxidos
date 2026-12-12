#![cfg_attr(not(test), no_std)]
//! What the Intel 8265 driver needs that is not registers: the firmware file, which is a header
//! followed by type-length-value records, and the messages the card puts in the receive ring.
//! Layouts are those of OpenBSD's `iwm` driver.

extern crate alloc;
use alloc::{string::String, vec::Vec};

pub mod msg;

const MAGIC: u32 = 0x0a4c_5749;
const HEADER: usize = 88;

const TLV_SEC_RT: u32 = 19;
const TLV_SEC_INIT: u32 = 20;
const TLV_DEF_CALIB: u32 = 22;
const TLV_PHY_SKU: u32 = 23;
const TLV_SCAN_CHANNELS: u32 = 31;
const TLV_PAGING: u32 = 32;

/// A section's load address marking the end of the first processor's sections.
pub const CPU_SEPARATOR: u32 = 0xFFFF_CCCC;
/// And the end of the second's: what follows is paged in by the card while it runs.
pub const PAGING_SEPARATOR: u32 = 0xAAAA_BBBB;
/// The largest piece one DMA transfer takes.
pub const CHUNK: usize = 0x2_0000;

#[derive(Clone, Copy, Debug)]
pub struct Section<'a> {
    pub address: u32,
    pub data: &'a [u8],
}

/// One of the two programs in the file.
#[derive(Debug, Default)]
pub struct Image<'a> {
    pub sections: Vec<Section<'a>>,
}

impl<'a> Image<'a> {
    /// The sections loaded by the host for the first and second processor.
    pub fn processors(&self) -> [&[Section<'a>]; 2] {
        let marker = |s: &Section| s.address == CPU_SEPARATOR || s.address == PAGING_SEPARATOR;
        let first = self.sections.iter().position(marker).unwrap_or(self.sections.len());
        let rest = self.sections.get(first + 1..).unwrap_or(&[]);
        let second = rest.iter().position(marker).unwrap_or(rest.len());
        [&self.sections[..first], &rest[..second]]
    }
}

#[derive(Debug)]
pub struct Firmware<'a> {
    pub version: String,
    /// Calibration and NVM access.
    pub init: Image<'a>,
    /// Normal operation.
    pub runtime: Image<'a>,
    /// Radio type, step and dash, and the antennas.
    pub phy_config: u32,
    /// Size of the runtime image's pageable part.
    pub paging_size: u32,
    /// The calibrations each image is asked for (flow and event triggers).
    pub runtime_calibration: [u32; 2],
    pub init_calibration: [u32; 2],
    /// Channel entries in a scan command.
    pub scan_channels: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotFirmware,
    Truncated,
    NoImage,
}

fn word(b: &[u8], at: usize) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).ok_or(Error::Truncated)?.try_into().map_err(|_| Error::Truncated)?))
}

pub fn parse(file: &[u8]) -> Result<Firmware<'_>, Error> {
    if file.len() < HEADER || word(file, 0)? != 0 || word(file, 4)? != MAGIC {
        return Err(Error::NotFirmware);
    }
    let name = &file[8..72];
    let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
    let mut fw = Firmware {
        version: String::from_utf8_lossy(name).into_owned(),
        init: Image::default(),
        runtime: Image::default(),
        phy_config: 0,
        paging_size: 0,
        runtime_calibration: [0; 2],
        init_calibration: [0; 2],
        scan_channels: 0,
    };
    let mut rest = &file[HEADER..];
    while rest.len() >= 8 {
        let (kind, len) = (word(rest, 0)?, word(rest, 4)? as usize);
        let body = rest.get(8..8usize.checked_add(len).ok_or(Error::Truncated)?).ok_or(Error::Truncated)?;
        match kind {
            TLV_SEC_RT | TLV_SEC_INIT => {
                let section = Section { address: word(body, 0)?, data: &body[4..] };
                let image = if kind == TLV_SEC_RT { &mut fw.runtime } else { &mut fw.init };
                image.sections.push(section);
            }
            TLV_PHY_SKU => fw.phy_config = word(body, 0)?,
            TLV_PAGING => fw.paging_size = word(body, 0)?,
            TLV_SCAN_CHANNELS => fw.scan_channels = word(body, 0)? as usize,
            TLV_DEF_CALIB => {
                let triggers = [word(body, 4)?, word(body, 8)?];
                match word(body, 0)? {
                    0 => fw.runtime_calibration = triggers,
                    1 => fw.init_calibration = triggers,
                    _ => {}
                }
            }
            _ => {}
        }
        // Records are padded to four bytes.
        rest = rest.get(8 + len.next_multiple_of(4)..).unwrap_or(&[]);
    }
    if fw.init.sections.is_empty() || fw.runtime.sections.is_empty() {
        return Err(Error::NoImage);
    }
    Ok(fw)
}

/// One message from the card: command code, group and payload.
#[derive(Debug)]
pub struct Packet<'a> {
    pub code: u8,
    pub group: u8,
    /// The command this answers, unless the card sent it by itself (`queue` has bit 7 then).
    pub index: u8,
    pub queue: u8,
    pub payload: &'a [u8],
}

impl Packet<'_> {
    pub fn id(&self) -> u16 {
        msg::id(self.group, self.code)
    }
}

pub const ALIVE: u8 = 1;
pub const ALIVE_OK: u16 = 0xCAFE;

/// The messages in one receive buffer: each starts with its length and a 4-byte header, and the
/// next begins at a multiple of 64.
pub fn packets(buffer: &[u8]) -> impl Iterator<Item = Packet<'_>> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let head = buffer.get(at..at + 8)?;
        let flags = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let len = (flags & 0x3FFF) as usize;
        let [code, group, index, queue] = [head[4], head[5], head[6], head[7]];
        if flags == 0x5555_0000 || len < 4 || (code == 0 && group == 0 && index == 0 && queue & 0x7F == 0) {
            return None;
        }
        let payload = buffer.get(at + 8..at + 4 + len)?;
        at += (4 + len).next_multiple_of(64);
        Some(Packet { code, group, index, queue, payload })
    })
}

#[cfg(test)]
mod tests;
