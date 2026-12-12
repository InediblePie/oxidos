//! What the client and the server compute the same way.

use crate::msg;
use crate::packet::Keys;
use crate::wire::Writer;
use accounts::Sha256;

pub(crate) fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finish()
}

/// The keys of one direction: 64 bytes, from SHA-256 over K, H, a letter and the session id,
/// extended with SHA-256(K, H, what came before). The letter is `C` for client to server and `D`
/// for server to client (RFC 4253 section 7.2; the others are IVs and MAC keys, unused with an
/// AEAD cipher).
pub(crate) fn derive_keys(k_mpint: &[u8], h: &[u8; 32], session_id: &[u8; 32], letter: u8) -> Keys {
    let first = sha256(&[k_mpint, h, &[letter], session_id]);
    let second = sha256(&[k_mpint, h, &first]);
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&first);
    out[32..].copy_from_slice(&second);
    Keys::from_bytes(&out)
}

/// What a public key signature covers (RFC 4252 section 7): the session id and the request, so
/// that it cannot be replayed on another connection or for another user.
pub(crate) fn auth_signed_data(session_id: &[u8; 32], user: &str, algorithm: &str, blob: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.string(session_id).byte(msg::USERAUTH_REQUEST).str(user).str("ssh-connection").str("publickey").boolean(true).str(algorithm).string(blob);
    w.finish()
}
