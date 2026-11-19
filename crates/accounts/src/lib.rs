//! User accounts as pure logic: the records of `/etc/passwd`, `/etc/group` and `/etc/shadow`,
//! and password hashing. The programs that read and write the files (`login`, `su`, `passwd`,
//! `useradd`, `install`, ...) live in `userstd/utils`.
//!
//! ```text
//! /etc/passwd   name:x:uid:gid:full name:home:shell          (world-readable)
//! /etc/group    name:x:gid:member,member,...                 (world-readable)
//! /etc/shadow   name:hash                                    (root only, mode 0600)
//! ```
//!
//! A shadow hash is `$pbkdf2-sha256$<iterations>$<salt hex>$<hash hex>` (PBKDF2 with
//! HMAC-SHA-256, RFC 8018). Two special values: an empty field means the account has no
//! password (anyone may log in to it), and `!` (or any text that is not a hash) locks the
//! account: no password matches.
#![no_std]
extern crate alloc;

mod sha256;

pub use sha256::{Sha256, hmac_sha256, pbkdf2_sha256, sha256};

use alloc::{format, string::String, vec::Vec};

/// Rounds for new password hashes. Verification uses whatever the stored hash says.
pub const DEFAULT_ITERATIONS: u32 = 20_000;
/// The shadow field of a locked account.
pub const LOCKED: &str = "!";
/// First id given to ordinary users and their groups.
pub const FIRST_USER_ID: u32 = 1000;
/// The group ordinary users are put in by default.
pub const USERS_GID: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    /// Full name / comment.
    pub gecos: String,
    pub home: String,
    pub shell: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shadow {
    pub name: String,
    pub hash: String,
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Parse `/etc/passwd`; malformed lines are skipped.
pub fn parse_passwd(text: &str) -> Vec<User> {
    lines(text)
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 4 {
                return None;
            }
            Some(User {
                name: f[0].into(),
                uid: f[2].parse().ok()?,
                gid: f[3].parse().ok()?,
                gecos: f.get(4).copied().unwrap_or("").into(),
                home: f.get(5).copied().filter(|h| !h.is_empty()).unwrap_or("/").into(),
                shell: f.get(6).copied().filter(|s| !s.is_empty()).unwrap_or("/bin/sh").into(),
            })
        })
        .collect()
}

pub fn format_passwd(users: &[User]) -> String {
    users.iter().map(|u| format!("{}:x:{}:{}:{}:{}:{}\n", u.name, u.uid, u.gid, u.gecos, u.home, u.shell)).collect()
}

/// Parse `/etc/group`.
pub fn parse_group(text: &str) -> Vec<Group> {
    lines(text)
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 3 {
                return None;
            }
            Some(Group {
                name: f[0].into(),
                gid: f[2].parse().ok()?,
                members: f.get(3).map_or(Vec::new(), |m| m.split(',').filter(|m| !m.is_empty()).map(String::from).collect()),
            })
        })
        .collect()
}

pub fn format_group(groups: &[Group]) -> String {
    groups.iter().map(|g| format!("{}:x:{}:{}\n", g.name, g.gid, g.members.join(","))).collect()
}

/// Parse `/etc/shadow`. Fields after the hash (the ageing fields of other systems) are ignored.
pub fn parse_shadow(text: &str) -> Vec<Shadow> {
    lines(text)
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next().filter(|n| !n.is_empty())?;
            Some(Shadow { name: name.into(), hash: f.next().unwrap_or("").into() })
        })
        .collect()
}

pub fn format_shadow(entries: &[Shadow]) -> String {
    entries.iter().map(|s| format!("{}:{}\n", s.name, s.hash)).collect()
}

/// Set (or add) the shadow entry of `name`.
pub fn set_hash(entries: &mut Vec<Shadow>, name: &str, hash: &str) {
    match entries.iter_mut().find(|s| s.name == name) {
        Some(s) => s.hash = hash.into(),
        None => entries.push(Shadow { name: name.into(), hash: hash.into() }),
    }
}

/// May `name` be a user or group name? Lower-case letter or `_` first, then lower-case
/// letters, digits, `_` and `-`; at most 32 characters. (No `:` or `/`: they would break the
/// account files and home directories.)
pub fn valid_name(name: &str) -> bool {
    let mut c = name.chars();
    name.len() <= 32
        && c.next().is_some_and(|f| f.is_ascii_lowercase() || f == '_')
        && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// May `text` be stored in a field of an account file?
pub fn valid_field(text: &str) -> bool {
    !text.chars().any(|c| c == ':' || c == '\n' || c == '\r')
}

/// The lowest id from [`FIRST_USER_ID`] up that `taken` does not contain.
pub fn next_free_id(taken: impl Iterator<Item = u32> + Clone) -> u32 {
    (FIRST_USER_ID..).find(|id| !taken.clone().any(|t| t == *id)).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
}

/// Hash `password` for `/etc/shadow`. `salt` should be 16 random bytes.
pub fn hash_password(password: &str, salt: &[u8], iterations: u32) -> String {
    let dk = pbkdf2_sha256(password.as_bytes(), salt, iterations);
    format!("$pbkdf2-sha256${iterations}${}${}", hex(salt), hex(&dk))
}

/// What a shadow field says about logging in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The account has no password: no question asked.
    NoPassword,
    /// The password matches.
    Ok,
    /// Wrong password, or the account is locked.
    Denied,
}

/// Does the account with shadow field `stored` need a password at all?
pub fn needs_password(stored: &str) -> bool {
    !stored.is_empty()
}

/// Check `password` against the shadow field `stored`.
pub fn check_password(password: &str, stored: &str) -> Check {
    if stored.is_empty() {
        return Check::NoPassword;
    }
    let mut f = stored.split('$');
    let parsed = (|| {
        if f.next()? != "" || f.next()? != "pbkdf2-sha256" {
            return None;
        }
        let iterations: u32 = f.next()?.parse().ok().filter(|&n| (1..=10_000_000).contains(&n))?;
        let salt = unhex(f.next()?)?;
        let hash = unhex(f.next()?)?;
        (hash.len() == 32 && f.next().is_none()).then_some((iterations, salt, hash))
    })();
    let Some((iterations, salt, hash)) = parsed else { return Check::Denied };
    let dk = pbkdf2_sha256(password.as_bytes(), &salt, iterations);
    // Compare without stopping at the first difference.
    let diff = dk.iter().zip(&hash).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff == 0 { Check::Ok } else { Check::Denied }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n# comment\n\nalice:x:1000:100:Alice A.:/home/alice:/bin/sh\nbroken line\nshort:x:7:7\n";

    #[test]
    fn passwd_round_trip() {
        let users = parse_passwd(PASSWD);
        assert_eq!(users.len(), 3);
        assert_eq!(users[1], User { name: "alice".into(), uid: 1000, gid: 100, gecos: "Alice A.".into(), home: "/home/alice".into(), shell: "/bin/sh".into() });
        assert_eq!((users[2].home.as_str(), users[2].shell.as_str()), ("/", "/bin/sh"), "missing fields get defaults");
        assert_eq!(parse_passwd(&format_passwd(&users)), users);
    }

    #[test]
    fn group_round_trip() {
        let groups = parse_group("root:x:0:\nusers:x:100:alice,bob\nwheel:x:10:alice\n");
        assert_eq!(groups[1].members, ["alice", "bob"]);
        assert!(groups[0].members.is_empty());
        assert_eq!(format_group(&groups), "root:x:0:\nusers:x:100:alice,bob\nwheel:x:10:alice\n");
    }

    #[test]
    fn shadow_entries() {
        let mut s = parse_shadow("root:\nalice:!:19000:0:99999\n");
        assert_eq!(s, [Shadow { name: "root".into(), hash: String::new() }, Shadow { name: "alice".into(), hash: "!".into() }]);
        set_hash(&mut s, "alice", "$x");
        set_hash(&mut s, "carol", "!");
        assert_eq!(format_shadow(&s), "root:\nalice:$x\ncarol:!\n");
    }

    #[test]
    fn names_and_ids() {
        for ok in ["alice", "_svc", "a1", "build-bot", "x"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Alice", "1abc", "a:b", "a b", "a/b", "-x", "root\n", &"a".repeat(33)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(valid_field("Alice A.") && !valid_field("a:b") && !valid_field("a\nb"));
        assert_eq!(next_free_id([0u32, 1000, 1001, 1003].into_iter()), 1002);
        assert_eq!(next_free_id(vec![].into_iter()), 1000);
    }

    #[test]
    fn password_hashing() {
        let h = hash_password("correct horse", b"0123456789abcdef", 100);
        assert!(h.starts_with("$pbkdf2-sha256$100$30313233343536373839616263646566$"));
        assert_eq!(check_password("correct horse", &h), Check::Ok);
        assert_eq!(check_password("Correct horse", &h), Check::Denied);
        assert_eq!(check_password("", &h), Check::Denied);
        // Another salt gives another hash.
        assert_ne!(h, hash_password("correct horse", b"fedcba9876543210", 100));
    }

    #[test]
    fn special_shadow_fields() {
        assert_eq!(check_password("anything", ""), Check::NoPassword);
        assert!(!needs_password("") && needs_password("!"));
        for locked in ["!", "*", "x", "$pbkdf2-sha256$0$00$00", "$pbkdf2-sha256$5$zz$00", "$md5$whatever", "$pbkdf2-sha256$5$00$00$extra"] {
            assert_eq!(check_password("", locked), Check::Denied, "{locked}");
            assert_eq!(check_password("!", locked), Check::Denied, "{locked}");
        }
        let _ = "".to_string();
    }
}
