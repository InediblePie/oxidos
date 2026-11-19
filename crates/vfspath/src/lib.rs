//! Lexical path handling for the VFS: normalisation against a cwd and parent/name splitting.
#![no_std]
extern crate alloc;

use alloc::{string::String, vec::Vec};

pub const NAME_MAX: usize = 255;

#[derive(Debug, PartialEq, Eq)]
pub enum PathError {
    NameTooLong,
    Empty,
}

/// Resolve `path` (absolute, or relative to the absolute path `cwd`) into components,
/// removing `.` and applying `..` (which stops at the root).
pub fn normalize(cwd: &str, path: &str) -> Result<Vec<String>, PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    let mut out: Vec<String> = Vec::new();
    let start = if path.starts_with('/') { "" } else { cwd };
    for part in start.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            name => {
                if name.len() > NAME_MAX {
                    return Err(PathError::NameTooLong);
                }
                out.push(String::from(name));
            }
        }
    }
    Ok(out)
}

/// Join components into an absolute path string (`/` for the root).
pub fn join(components: &[String]) -> String {
    if components.is_empty() {
        return String::from("/");
    }
    let mut s = String::new();
    for c in components {
        s.push('/');
        s.push_str(c);
    }
    s
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::vec;

    fn n(cwd: &str, p: &str) -> Vec<String> {
        normalize(cwd, p).unwrap()
    }

    #[test]
    fn absolute_and_relative() {
        assert_eq!(n("/home", "/etc/motd"), vec!["etc", "motd"]);
        assert_eq!(n("/home/user", "docs/a.txt"), vec!["home", "user", "docs", "a.txt"]);
        assert!(n("/", "/").is_empty());
    }

    #[test]
    fn dots_and_slashes() {
        assert_eq!(n("/a/b", "../c/./d//e/"), vec!["a", "c", "d", "e"]);
        assert!(n("/", "../../..").is_empty());
        assert_eq!(n("/a", ".."), Vec::<String>::new());
    }

    #[test]
    fn errors() {
        assert_eq!(normalize("/", ""), Err(PathError::Empty));
        let long = "x".repeat(300);
        assert_eq!(normalize("/", &long), Err(PathError::NameTooLong));
    }

    #[test]
    fn join_paths() {
        assert_eq!(join(&[]), "/");
        assert_eq!(join(&["a".into(), "b".into()]), "/a/b");
    }
}
