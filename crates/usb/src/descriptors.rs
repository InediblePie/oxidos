//! USB configuration descriptor parsing.

use alloc::vec::Vec;

pub const CLASS_HID: u8 = 3;
pub const CLASS_MASS_STORAGE: u8 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Bit 7 = direction (1 = IN), bits 3..0 = endpoint number.
    pub address: u8,
    /// Bits 1..0: 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    pub attributes: u8,
    pub max_packet: u16,
    pub interval: u8,
    /// SuperSpeed endpoint companion `bMaxBurst` (0 if absent).
    pub max_burst: u8,
}

impl Endpoint {
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }
    pub fn is_bulk(&self) -> bool {
        self.attributes & 3 == 2
    }
    pub fn is_interrupt(&self) -> bool {
        self.attributes & 3 == 3
    }
    /// xHCI device context index: `2 * number + (1 if IN)`.
    pub fn dci(&self) -> u8 {
        (self.address & 0xF) * 2 + self.is_in() as u8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub alt: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<Endpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `bConfigurationValue`, for SET_CONFIGURATION.
    pub value: u8,
    pub interfaces: Vec<Interface>,
}

/// Total length of a configuration from its first (9-byte) header.
pub fn total_length(header: &[u8]) -> Option<usize> {
    (header.len() >= 9 && header[1] == 2).then(|| u16::from_le_bytes([header[2], header[3]]) as usize)
}

/// Parse a full configuration descriptor (with all its interface/endpoint descriptors).
/// Malformed trailing data is ignored.
pub fn parse_config(data: &[u8]) -> Option<Config> {
    if data.len() < 9 || data[1] != 2 {
        return None;
    }
    let mut cfg = Config { value: data[5], interfaces: Vec::new() };
    let mut i = data[0] as usize;
    while i + 2 <= data.len() {
        let len = data[i] as usize;
        if len < 2 || i + len > data.len() {
            break;
        }
        let d = &data[i..i + len];
        match d[1] {
            4 if len >= 9 => cfg.interfaces.push(Interface {
                number: d[2],
                alt: d[3],
                class: d[5],
                subclass: d[6],
                protocol: d[7],
                endpoints: Vec::new(),
            }),
            5 if len >= 7 => {
                if let Some(intf) = cfg.interfaces.last_mut() {
                    intf.endpoints.push(Endpoint {
                        address: d[2],
                        attributes: d[3],
                        max_packet: u16::from_le_bytes([d[4], d[5]]),
                        interval: d[6],
                        max_burst: 0,
                    });
                }
            }
            0x30 if len >= 3 => {
                // SuperSpeed endpoint companion: belongs to the endpoint just before it.
                if let Some(ep) = cfg.interfaces.last_mut().and_then(|i| i.endpoints.last_mut()) {
                    ep.max_burst = d[2];
                }
            }
            _ => {}
        }
        i += len;
    }
    Some(cfg)
}

impl Config {
    /// First alternate-0 interface of the given class/subclass/protocol (`None` = any).
    pub fn find(&self, class: u8, subclass: Option<u8>, protocol: Option<u8>) -> Option<&Interface> {
        self.interfaces.iter().find(|i| {
            i.alt == 0 && i.class == class && subclass.is_none_or(|s| i.subclass == s) && protocol.is_none_or(|p| i.protocol == p)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A boot keyboard: config(9) + interface(9) + HID(9) + endpoint(7).
    const KBD: [u8; 34] = [
        9, 2, 34, 0, 1, 1, 0, 0xA0, 50, //
        9, 4, 0, 0, 1, 3, 1, 1, 0, //
        9, 0x21, 0x11, 0x01, 0, 1, 0x22, 63, 0, //
        7, 5, 0x81, 3, 8, 0, 10,
    ];

    #[test]
    fn parses_a_keyboard() {
        assert_eq!(total_length(&KBD[..9]), Some(34));
        let c = parse_config(&KBD).unwrap();
        assert_eq!(c.value, 1);
        let i = c.find(CLASS_HID, Some(1), Some(1)).unwrap();
        assert_eq!(i.endpoints.len(), 1);
        let e = &i.endpoints[0];
        assert!(e.is_in() && e.is_interrupt() && !e.is_bulk());
        assert_eq!((e.max_packet, e.interval, e.dci()), (8, 10, 3));
        assert!(c.find(CLASS_MASS_STORAGE, None, None).is_none());
    }

    #[test]
    fn parses_a_superspeed_mass_storage_device() {
        let d = [
            9, 2, 44, 0, 1, 1, 0, 0x80, 112, //
            9, 4, 0, 0, 2, 8, 6, 0x50, 0, //
            7, 5, 0x81, 2, 0, 4, 0, 6, 0x30, 15, 0, 0, 0, //
            7, 5, 0x02, 2, 0, 4, 0, 6, 0x30, 3, 0, 0, 0,
        ];
        let c = parse_config(&d[..]).unwrap();
        let i = c.find(CLASS_MASS_STORAGE, Some(6), Some(0x50)).unwrap();
        assert_eq!(i.endpoints.len(), 2);
        assert_eq!((i.endpoints[0].dci(), i.endpoints[0].max_burst, i.endpoints[0].max_packet), (3, 15, 1024));
        assert_eq!((i.endpoints[1].dci(), i.endpoints[1].max_burst), (4, 3));
    }

    #[test]
    fn truncated_or_wrong_data_is_tolerated() {
        assert!(parse_config(&[9, 1, 0, 0, 0, 0, 0, 0, 0]).is_none());
        let c = parse_config(&KBD[..20]).unwrap();
        assert_eq!(c.interfaces.len(), 1);
        assert!(c.interfaces[0].endpoints.is_empty());
    }
}
