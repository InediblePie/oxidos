//! SSH-2 for rust_os (RFC 4253, 4252, 4254; ADR 0022): the server side of the transport,
//! authentication and connection protocols, as a sans-IO state machine. `sshd` feeds it the
//! bytes it reads from the socket and sends the bytes it produces; the machine reports what the
//! client wants (a shell, a command, keystrokes) as [`Event`]s.
//!
//! Algorithms, one of each and nothing legacy: key exchange `curve25519-sha256`, host key
//! `ssh-ed25519`, cipher `chacha20-poly1305@openssh.com` (an AEAD: no separate MAC), no
//! compression. The strict key exchange of OpenSSH 9.6 (`kex-strict-*-v00@openssh.com`, the fix
//! for the "Terrapin" attack) is supported and used whenever the client offers it. Password
//! authentication is a callback ([`Auth`]); public keys are not supported yet.
//!
//! The primitives are RustCrypto's `ed25519-dalek`, `x25519-dalek` and `poly1305`, and this
//! workspace's own SHA-256 (`accounts`) and ChaCha20 block function (`csprng`); the protocol is
//! ours. It has been run against OpenSSH (`cargo xtask ssh-test`).

pub(crate) mod common;
pub mod client;
pub mod keys;
pub mod packet;
pub mod server;
pub mod wire;

pub use client::{Client, Credentials};
pub use server::{Auth, Event, Server};

/// What can go wrong with a connection. The first three are the peer's fault, the last ours.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Error {
    /// A field is cut short or has an impossible value.
    Malformed,
    /// The peer broke the protocol (wrong message at the wrong time, ...).
    Protocol(&'static str),
    /// No algorithm in common.
    NoCommonAlgorithm(&'static str),
    /// The authentication tag of a packet is wrong: the data was damaged or forged.
    BadMac,
    /// The peer said goodbye.
    Disconnected,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Malformed => f.write_str("malformed packet"),
            Error::Protocol(why) => write!(f, "protocol error: {why}"),
            Error::NoCommonAlgorithm(what) => write!(f, "no common {what}"),
            Error::BadMac => f.write_str("bad packet authentication tag"),
            Error::Disconnected => f.write_str("the peer disconnected"),
        }
    }
}

impl std::error::Error for Error {}

/// Message numbers (RFC 4250 section 4.1).
pub mod msg {
    pub const DISCONNECT: u8 = 1;
    pub const IGNORE: u8 = 2;
    pub const UNIMPLEMENTED: u8 = 3;
    pub const DEBUG: u8 = 4;
    pub const SERVICE_REQUEST: u8 = 5;
    pub const SERVICE_ACCEPT: u8 = 6;
    pub const KEXINIT: u8 = 20;
    pub const NEWKEYS: u8 = 21;
    pub const KEX_ECDH_INIT: u8 = 30;
    pub const KEX_ECDH_REPLY: u8 = 31;
    pub const USERAUTH_REQUEST: u8 = 50;
    pub const USERAUTH_FAILURE: u8 = 51;
    pub const USERAUTH_SUCCESS: u8 = 52;
    pub const USERAUTH_BANNER: u8 = 53;
    pub const USERAUTH_PK_OK: u8 = 60;
    pub const GLOBAL_REQUEST: u8 = 80;
    pub const REQUEST_SUCCESS: u8 = 81;
    pub const REQUEST_FAILURE: u8 = 82;
    pub const CHANNEL_OPEN: u8 = 90;
    pub const CHANNEL_OPEN_CONFIRMATION: u8 = 91;
    pub const CHANNEL_OPEN_FAILURE: u8 = 92;
    pub const CHANNEL_WINDOW_ADJUST: u8 = 93;
    pub const CHANNEL_DATA: u8 = 94;
    pub const CHANNEL_EXTENDED_DATA: u8 = 95;
    pub const CHANNEL_EOF: u8 = 96;
    pub const CHANNEL_CLOSE: u8 = 97;
    pub const CHANNEL_REQUEST: u8 = 98;
    pub const CHANNEL_SUCCESS: u8 = 99;
    pub const CHANNEL_FAILURE: u8 = 100;
}

/// Disconnect reason codes (RFC 4253 section 11.1).
pub mod reason {
    pub const PROTOCOL_ERROR: u32 = 2;
    pub const KEY_EXCHANGE_FAILED: u32 = 3;
    pub const MAC_ERROR: u32 = 5;
    pub const SERVICE_NOT_AVAILABLE: u32 = 7;
    pub const BY_APPLICATION: u32 = 11;
    pub const NO_MORE_AUTH_METHODS: u32 = 14;
}
