use crate::io;
use crate::path::{self, PathBuf};
use crate::sys::pal::{abi::sys, call};

pub fn getcwd() -> io::Result<PathBuf> {
    let mut buf = [0u8; 4096];
    let n = call::raw(sys::GETCWD, [buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0])? as usize;
    // SAFETY: paths are bytes; the kernel returns UTF-8.
    Ok(PathBuf::from(unsafe { crate::ffi::OsString::from_encoded_bytes_unchecked(buf[..n].to_vec()) }))
}

pub fn chdir(p: &path::Path) -> io::Result<()> {
    let b = p.as_os_str().as_encoded_bytes();
    call::raw(sys::CHDIR, [b.as_ptr() as u64, b.len() as u64, 0, 0, 0, 0]).map(|_| ())
}

pub fn temp_dir() -> PathBuf {
    PathBuf::from("/tmp")
}

// ---- PATH-style lists, current_exe and home_dir (byte-string paths, ':' separated) ----
use crate::ffi::{OsStr, OsString};
use crate::os::unix::ffi::{OsStrExt, OsStringExt};
use crate::{fmt, iter, slice};

const PATH_SEPARATOR: u8 = b':';

pub type SplitPaths<'a> = iter::Map<
    slice::Split<'a, u8, impl FnMut(&u8) -> bool + 'static>,
    impl FnMut(&[u8]) -> PathBuf + 'static,
>;

#[define_opaque(SplitPaths)]
pub fn split_paths(unparsed: &OsStr) -> SplitPaths<'_> {
    fn is_separator(&b: &u8) -> bool {
        b == PATH_SEPARATOR
    }
    fn into_pathbuf(part: &[u8]) -> PathBuf {
        PathBuf::from(OsStr::from_bytes(part))
    }
    unparsed.as_bytes().split(is_separator).map(into_pathbuf)
}

#[derive(Debug)]
pub struct JoinPathsError;

pub fn join_paths<I, T>(paths: I) -> Result<OsString, JoinPathsError>
where
    I: Iterator<Item = T>,
    T: AsRef<OsStr>,
{
    let mut joined = Vec::new();
    for (i, path) in paths.enumerate() {
        let path = path.as_ref().as_bytes();
        if i > 0 {
            joined.push(PATH_SEPARATOR)
        }
        if path.contains(&PATH_SEPARATOR) {
            return Err(JoinPathsError);
        }
        joined.extend_from_slice(path);
    }
    Ok(OsStringExt::from_vec(joined))
}

impl fmt::Display for JoinPathsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "path segment contains separator `{}`", char::from(PATH_SEPARATOR))
    }
}

impl crate::error::Error for JoinPathsError {}

/// The kernel records the program's canonical path at `spawn`/`exec` (`EXE_PATH`).
pub fn current_exe() -> io::Result<PathBuf> {
    let mut buf = crate::vec![0u8; 256];
    loop {
        match call::raw(sys::EXE_PATH, [buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0, 0]) {
            Ok(n) => {
                buf.truncate(n as usize);
                // SAFETY: paths are bytes; the kernel returns UTF-8.
                return Ok(PathBuf::from(unsafe { crate::ffi::OsString::from_encoded_bytes_unchecked(buf) }));
            }
            Err(e) if e.raw_os_error() == Some(crate::sys::pal::abi::Errno::Range as i32) && buf.len() < 65536 => {
                let n = buf.len() * 2;
                buf.resize(n, 0);
            }
            Err(e) => return Err(e),
        }
    }
}

/// `$HOME`, else the home directory of the calling user in `/etc/passwd` (as on Unix).
pub fn home_dir() -> Option<PathBuf> {
    if let Some(h) = crate::env::var_os("HOME") {
        return Some(PathBuf::from(h));
    }
    let uid = call::raw(sys::GETUID, [0; 6]).ok()?;
    let passwd = crate::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|l| {
        let f: crate::vec::Vec<&str> = l.split(':').collect();
        (f.len() >= 6 && f[2].parse::<u64>().ok() == Some(uid)).then(|| PathBuf::from(f[5]))
    })
}
