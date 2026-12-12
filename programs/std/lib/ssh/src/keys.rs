//! Ed25519 keys in the formats OpenSSH uses: the public key line (`ssh-ed25519 AAAA... comment`),
//! the unencrypted private key file (`-----BEGIN OPENSSH PRIVATE KEY-----`), fingerprints,
//! `authorized_keys` and `known_hosts`. Pure functions, so they are host-tested against files
//! made by OpenSSH's `ssh-keygen`.

use crate::wire::{Reader, Writer};
use accounts::Sha256;
use ed25519_dalek::SigningKey;

pub const ALGORITHM: &str = "ssh-ed25519";

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// Decode base64 (white space is skipped; padding is optional).
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The wire form of a public key: `string "ssh-ed25519", string key`.
pub fn public_blob(key: &[u8; 32]) -> Vec<u8> {
    let mut w = Writer::new();
    w.str(ALGORITHM).string(key);
    w.finish()
}

/// The 32 key bytes of a public key blob (`None` for any other kind of key).
pub fn parse_blob(blob: &[u8]) -> Option<[u8; 32]> {
    let mut r = Reader::new(blob);
    if r.str().ok()? != ALGORITHM {
        return None;
    }
    let key: [u8; 32] = r.string().ok()?.try_into().ok()?;
    r.is_empty().then_some(key)
}

/// `ssh-ed25519 AAAA... comment`
pub fn public_line(key: &[u8; 32], comment: &str) -> String {
    let line = format!("{ALGORITHM} {}", base64_encode(&public_blob(key)));
    if comment.is_empty() { line } else { format!("{line} {comment}") }
}

/// A public key line: the key and the comment.
pub fn parse_public_line(line: &str) -> Option<([u8; 32], String)> {
    let mut f = line.split_whitespace();
    if f.next()? != ALGORITHM {
        return None;
    }
    let key = parse_blob(&base64_decode(f.next()?)?)?;
    Some((key, f.collect::<Vec<_>>().join(" ")))
}

/// `SHA256:` and the unpadded base64 of the SHA-256 of the key blob, as `ssh-keygen -l` shows it.
pub fn fingerprint(blob: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(blob);
    format!("SHA256:{}", base64_encode(&h.finish()).trim_end_matches('='))
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyError {
    /// Not an OpenSSH private key file at all.
    NotAKey,
    /// Protected by a passphrase: not supported.
    Encrypted,
    /// A kind of key other than Ed25519.
    Unsupported(String),
    /// Damaged.
    Corrupt,
}

impl core::fmt::Display for KeyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            KeyError::NotAKey => f.write_str("not an OpenSSH private key"),
            KeyError::Encrypted => f.write_str("the key is protected by a passphrase, which is not supported (make one with ssh-keygen -N '')"),
            KeyError::Unsupported(k) => write!(f, "{k} keys are not supported (only ssh-ed25519)"),
            KeyError::Corrupt => f.write_str("the key file is damaged"),
        }
    }
}

const MAGIC: &[u8] = b"openssh-key-v1\0";
const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const END: &str = "-----END OPENSSH PRIVATE KEY-----";

/// The private key file for `seed`, unencrypted. `check` is the random number that appears twice
/// inside (it only serves to detect a wrong passphrase).
pub fn encode_private(seed: &[u8; 32], comment: &str, check: u32) -> String {
    let public = SigningKey::from_bytes(seed).verifying_key().to_bytes();
    let mut inner = Writer::new();
    inner.u32(check).u32(check).str(ALGORITHM).string(&public);
    let mut pair = seed.to_vec();
    pair.extend_from_slice(&public);
    inner.string(&pair).str(comment);
    let mut inner = inner.finish();
    let mut pad = 1u8;
    while inner.len() % 8 != 0 {
        inner.push(pad);
        pad += 1;
    }
    let mut w = Writer::new();
    w.raw(MAGIC).str("none").str("none").string(b"").u32(1).string(&public_blob(&public)).string(&inner);
    let body = base64_encode(&w.finish());
    let mut out = String::from(BEGIN);
    out.push('\n');
    for line in body.as_bytes().chunks(70) {
        out.push_str(core::str::from_utf8(line).unwrap());
        out.push('\n');
    }
    out.push_str(END);
    out.push('\n');
    out
}

/// The seed and comment of a private key file.
pub fn parse_private(text: &str) -> Result<([u8; 32], String), KeyError> {
    let body: String = text.lines().map(str::trim).skip_while(|l| *l != BEGIN).skip(1).take_while(|l| *l != END).collect();
    if body.is_empty() {
        return Err(KeyError::NotAKey);
    }
    let raw = base64_decode(&body).ok_or(KeyError::Corrupt)?;
    let rest = raw.strip_prefix(MAGIC).ok_or(KeyError::NotAKey)?;
    let mut r = Reader::new(rest);
    let bad = |_| KeyError::Corrupt;
    let (cipher, kdf) = (r.str().map_err(bad)?, r.str().map_err(bad)?);
    r.string().map_err(bad)?;
    if cipher != "none" || kdf != "none" {
        return Err(KeyError::Encrypted);
    }
    if r.u32().map_err(bad)? != 1 {
        return Err(KeyError::Corrupt);
    }
    r.string().map_err(bad)?; // the public key, repeated inside
    let mut p = Reader::new(r.string().map_err(bad)?);
    if p.u32().map_err(bad)? != p.u32().map_err(bad)? {
        return Err(KeyError::Corrupt);
    }
    let kind = p.str().map_err(bad)?;
    if kind != ALGORITHM {
        return Err(KeyError::Unsupported(kind.to_string()));
    }
    let public = p.string().map_err(bad)?;
    let pair = p.string().map_err(bad)?;
    let comment = p.str().map_err(bad)?.to_string();
    if pair.len() != 64 || public.len() != 32 || pair[32..] != *public {
        return Err(KeyError::Corrupt);
    }
    let seed: [u8; 32] = pair[..32].try_into().unwrap();
    if SigningKey::from_bytes(&seed).verifying_key().as_bytes() != public {
        return Err(KeyError::Corrupt);
    }
    Ok((seed, comment))
}

/// The Ed25519 keys in an `authorized_keys` file. A line with options in front of the key
/// (`command=...`, `from=...`) is skipped: ignoring its restrictions would give more access than
/// was written down.
pub fn parse_authorized_keys(text: &str) -> Vec<[u8; 32]> {
    text.lines().map(str::trim).filter(|l| !l.starts_with('#')).filter_map(|l| parse_public_line(l).map(|(k, _)| k)).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum HostCheck {
    /// The recorded key for this host is this one.
    Known,
    /// A different key is recorded for this host.
    Changed,
    /// Nothing is recorded.
    Unknown,
}

/// How a host appears in `known_hosts`: `name`, or `[name]:port` for any port but 22.
pub fn host_spec(host: &str, port: u16) -> String {
    if port == 22 { host.to_string() } else { format!("[{host}]:{port}") }
}

/// Look `spec` up in a `known_hosts` file (plain names only: hashed entries, wildcards and
/// markers are skipped).
pub fn known_hosts_check(text: &str, spec: &str, key: &[u8; 32]) -> HostCheck {
    let mut seen = false;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(['#', '@', '|'])) {
        let Some((hosts, rest)) = line.split_once(char::is_whitespace) else { continue };
        if !hosts.split(',').any(|h| h == spec) {
            continue;
        }
        if let Some((k, _)) = parse_public_line(rest.trim_start()) {
            if k == *key {
                return HostCheck::Known;
            }
            seen = true;
        }
    }
    if seen { HostCheck::Changed } else { HostCheck::Unknown }
}

/// The line to append to `known_hosts`.
pub fn known_hosts_line(spec: &str, key: &[u8; 32]) -> String {
    format!("{spec} {}\n", public_line(key, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made by OpenSSH: `ssh-keygen -t ed25519 -N "" -C test@vector`.
    const PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDLY3crBxJ3qHApgzZ2GQz9umCl6lfv6egyjkBAajhhcQAAAJBo/Mz7aPzM
+wAAAAtzc2gtZWQyNTUxOQAAACDLY3crBxJ3qHApgzZ2GQz9umCl6lfv6egyjkBAajhhcQ
AAAEBbxq8Ca6XvyvhWT6P3SKdBpW+Fn1gOmn6g62jz1IeCfctjdysHEneocCmDNnYZDP26
YKXqV+/p6DKOQEBqOGFxAAAAC3Rlc3RAdmVjdG9yAQI=
-----END OPENSSH PRIVATE KEY-----
";
    const PUBLIC: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMtjdysHEneocCmDNnYZDP26YKXqV+/p6DKOQEBqOGFx test@vector";
    const FINGERPRINT: &str = "SHA256:lFCjZ0sQCIzagYBJqNRIijUOP0p9BCCGDtD5xeio/vA";

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64_encode(plain.as_bytes()), coded);
            assert_eq!(base64_decode(coded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64_decode("Zm9v\nYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("Zm9vYg").unwrap(), b"foob", "padding is optional");
        assert_eq!(base64_decode("Zm9*"), None);
    }

    #[test]
    fn reads_the_private_key_openssh_wrote() {
        let (seed, comment) = parse_private(PRIVATE).unwrap();
        assert_eq!(comment, "test@vector");
        let public = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        assert_eq!(public_line(&public, &comment), PUBLIC);
        assert_eq!(fingerprint(&public_blob(&public)), FINGERPRINT);
    }

    #[test]
    fn reads_the_public_line() {
        let (key, comment) = parse_public_line(PUBLIC).unwrap();
        assert_eq!(comment, "test@vector");
        assert_eq!(fingerprint(&public_blob(&key)), FINGERPRINT);
        assert_eq!(parse_blob(&public_blob(&key)), Some(key));
        assert!(parse_public_line("ssh-rsa AAAAB3NzaC1yc2E= x").is_none());
        assert!(parse_public_line("ssh-ed25519 !!!").is_none());
    }

    #[test]
    fn a_key_we_write_is_one_we_read() {
        let seed = [7u8; 32];
        let text = encode_private(&seed, "me@here", 0xdead_beef);
        assert!(text.starts_with(BEGIN) && text.trim_end().ends_with(END));
        assert_eq!(parse_private(&text).unwrap(), (seed, "me@here".to_string()));
        assert!(text.lines().all(|l| l.len() <= 70 || l.starts_with("-----")));
    }

    #[test]
    fn bad_private_keys_are_named() {
        assert_eq!(parse_private("hello"), Err(KeyError::NotAKey));
        // A passphrase-protected key: the cipher name is not "none".
        let mut w = Writer::new();
        w.raw(MAGIC).str("aes256-ctr").str("bcrypt").string(b"x").u32(1).string(b"").string(b"");
        let text = format!("{BEGIN}\n{}\n{END}\n", base64_encode(&w.finish()));
        assert_eq!(parse_private(&text), Err(KeyError::Encrypted));
        // Cut short.
        let cut = PRIVATE.lines().take(3).collect::<Vec<_>>().join("\n") + "\n" + END + "\n";
        assert!(parse_private(&cut).is_err());
        // A flipped bit in the secret half no longer matches the public key.
        let mut raw = base64_decode(&PRIVATE.lines().filter(|l| !l.starts_with("-----")).collect::<String>()).unwrap();
        let n = raw.len();
        raw[n - 20] ^= 1;
        let text = format!("{BEGIN}\n{}\n{END}\n", base64_encode(&raw));
        assert!(parse_private(&text).is_err());
    }

    #[test]
    fn authorized_keys_skips_comments_options_and_other_kinds() {
        let (key, _) = parse_public_line(PUBLIC).unwrap();
        let text = format!("# keys\n\nssh-rsa AAAAB3Nza x\ncommand=\"/bin/false\" {PUBLIC}\n{PUBLIC}\n");
        assert_eq!(parse_authorized_keys(&text), vec![key]);
        let only_restricted = format!("from=\"10.0.0.1\" {PUBLIC}\n");
        assert!(parse_authorized_keys(&only_restricted).is_empty());
    }

    #[test]
    fn known_hosts_lookup() {
        let (key, _) = parse_public_line(PUBLIC).unwrap();
        let other = [1u8; 32];
        let file = format!("# comment\nexample.org,10.0.0.1 {PUBLIC}\n[10.0.0.2]:2222 {}\n|1|salt|hash {PUBLIC}\n", public_line(&other, ""));
        assert_eq!(known_hosts_check(&file, "example.org", &key), HostCheck::Known);
        assert_eq!(known_hosts_check(&file, "10.0.0.1", &key), HostCheck::Known);
        assert_eq!(known_hosts_check(&file, "example.org", &other), HostCheck::Changed);
        assert_eq!(known_hosts_check(&file, "elsewhere", &key), HostCheck::Unknown);
        assert_eq!(known_hosts_check(&file, &host_spec("10.0.0.2", 2222), &other), HostCheck::Known);
        assert_eq!(known_hosts_check(&file, "10.0.0.2", &other), HostCheck::Unknown, "the port is part of the name");
        assert_eq!(known_hosts_line("h", &key), format!("h ssh-ed25519 {}\n", PUBLIC.split(' ').nth(1).unwrap()));
    }
}
