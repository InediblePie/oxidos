//! What the file manager does to the filesystem, apart from the window.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub executable: bool,
    pub size: u64,
    /// Seconds after 1970, 0 if not known.
    pub modified: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Name,
    Size,
    Modified,
}

#[cfg(target_os = "rustos")]
fn is_executable(m: &fs::Metadata) -> bool {
    use std::os::rustos::fs::MetadataExt;
    m.mode() & 0o111 != 0
}

#[cfg(not(target_os = "rustos"))]
fn is_executable(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

pub fn read(dir: &Path, hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let link = fs::symlink_metadata(e.path());
        let is_link = link.as_ref().is_ok_and(|m| m.file_type().is_symlink());
        // A link shows what it points at, or itself if that is gone.
        let Ok(m) = fs::metadata(e.path()).or(link) else { continue };
        let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        entries.push(Entry { name, is_dir: m.is_dir(), is_link, executable: !m.is_dir() && is_executable(&m), size: m.len(), modified });
    }
    Ok(entries)
}

/// Directories first; within each half by `order`, ties by name.
pub fn sort(entries: &mut [Entry], order: Order, reverse: bool) {
    entries.sort_by(|a, b| {
        let by = match order {
            Order::Name => std::cmp::Ordering::Equal,
            Order::Size => a.size.cmp(&b.size),
            Order::Modified => a.modified.cmp(&b.modified),
        }
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name));
        b.is_dir.cmp(&a.is_dir).then(if reverse { by.reverse() } else { by })
    });
}

/// A name in `dir` that is not taken: `name`, or `name (2)` before its extension.
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2u32..).map(|n| dir.join(format!("{stem} ({n}){extension}"))).find(|p| fs::symlink_metadata(p).is_err()).unwrap_or(first)
}

/// Copy a file, link or whole directory to `to`, which must not exist.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(from)?;
    if m.file_type().is_symlink() {
        return link(&fs::read_link(from)?, to);
    }
    if !m.is_dir() {
        if !m.is_file() {
            return Err(io::Error::other("devices and pipes are not copied"));
        }
        fs::copy(from, to)?;
        // `copy` cannot set the mode by handle on rust_os.
        return fs::set_permissions(to, m.permissions());
    }
    fs::create_dir(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        copy(&e.path(), &to.join(e.file_name()))?;
    }
    fs::set_permissions(to, m.permissions())
}

#[cfg(target_os = "rustos")]
fn link(target: &Path, at: &Path) -> io::Result<()> {
    std::os::rustos::fs::symlink(target, at)
}

#[cfg(not(target_os = "rustos"))]
fn link(target: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

/// Put `from` into the directory `dir`, copying or moving it. A directory cannot go into
/// itself; a name already there gets a number.
pub fn paste(from: &Path, dir: &Path, moving: bool) -> io::Result<PathBuf> {
    let name = from.file_name().ok_or_else(|| io::Error::other("nothing to paste"))?.to_string_lossy().into_owned();
    if dir.starts_with(from) {
        return Err(io::Error::other("a folder cannot be put inside itself"));
    }
    if moving && from.parent() == Some(dir) {
        return Ok(from.to_path_buf());
    }
    let to = free_name(dir, &name);
    if !moving {
        copy(from, &to)?;
        return Ok(to);
    }
    // A rename fails across volumes: then copy and remove.
    if fs::rename(from, &to).is_err() {
        copy(from, &to)?;
        remove(from)?;
    }
    Ok(to)
}

/// Remove a file or a whole directory. A link is removed, not what it points at.
pub fn remove(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gfiles-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn directories_first_then_by_order() {
        let e = |name: &str, is_dir, size| Entry { name: name.into(), is_dir, is_link: false, executable: false, size, modified: 0 };
        let mut v = vec![e("b", false, 1), e("A", false, 9), e("z", true, 0)];
        let names = |v: &[Entry]| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        sort(&mut v, Order::Name, false);
        assert_eq!(names(&v), ["z", "A", "b"]);
        sort(&mut v, Order::Size, true);
        assert_eq!(names(&v), ["z", "A", "b"]);
        sort(&mut v, Order::Size, false);
        assert_eq!(names(&v), ["z", "b", "A"]);
    }

    #[test]
    fn copy_move_and_remove() {
        let root = scratch("ops");
        let a = root.join("a");
        fs::create_dir_all(a.join("inner")).unwrap();
        fs::write(a.join("inner/x.txt"), "x").unwrap();
        // A copy beside itself gets a number.
        let b = paste(&a, &root, false).unwrap();
        assert_eq!(b, root.join("a (2)"));
        assert_eq!(fs::read_to_string(b.join("inner/x.txt")).unwrap(), "x");
        assert!(paste(&a, &a.join("inner"), false).is_err());
        assert_eq!(paste(&b.join("inner/x.txt"), &root, true).unwrap(), root.join("x.txt"));
        assert!(!b.join("inner/x.txt").exists());
        assert_eq!(free_name(&root, "x.txt"), root.join("x (2).txt"));
        remove(&a).unwrap();
        assert!(!a.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
