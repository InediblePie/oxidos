#![cfg_attr(not(test), no_std)]
//! An 802.11 station for WPA2-Personal networks, without I/O (ADR 0023). The card's firmware
//! does the radio work and the CCMP encryption; what is left to software is here:
//! - [`frame`]: management and data frames, beacon parsing, Ethernet conversion;
//! - [`crypto`]: SHA-1, HMAC, PBKDF2, the 802.11 PRF and AES key unwrap;
//! - [`eapol`]: the supplicant side of the 4-way and group key handshakes;
//! - [`station`]: authentication, association and handshake as one state machine.

extern crate alloc;

#[cfg(feature = "station")]
pub mod crypto;
#[cfg(feature = "station")]
pub mod eapol;
pub mod frame;
#[cfg(feature = "station")]
pub mod station;

pub type Mac = [u8; 6];
pub const BROADCAST: Mac = [0xFF; 6];

#[cfg(all(test, feature = "station"))]
mod tests;
