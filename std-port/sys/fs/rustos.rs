//! Filesystem on top of the rustos VFS syscalls.
use crate::ffi::OsString;
use crate::fmt;
use crate::fs::TryLockError;
use crate::hash::{Hash, Hasher};
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut, SeekFrom};
use crate::path::{Path, PathBuf};
pub use crate::sys::fs::common::Dir;
use crate::sys::pal::abi::{self, FileKind, open, sys, whence};
use crate::sys::pal::call;
use crate::sys::pal::handle::Handle;
use crate::sys::time::SystemTime;
use crate::sys::unsupported;

fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_encoded_bytes()
}

fn path_call(n: u64, p: &Path) -> io::Result<u64> {
    let b = bytes(p);
    call::raw(n, [b.as_ptr() as u64, b.len() as u64, 0, 0, 0, 0])
}

pub struct File(Handle);

#[derive(Clone)]
pub struct FileAttr(abi::Stat);

/// A directory listing, snapshotted when opened: the kernel's directory cursor is positional, so
/// iterating lazily while the caller removes entries (as `remove_dir_all` does) would skip some.
pub struct ReadDir {
    entries: crate::vec::IntoIter<(OsString, u32)>,
    root: PathBuf,
}

pub struct DirEntry {
    root: PathBuf,
    name: OsString,
    kind: u32,
}

#[derive(Clone, Debug)]
pub struct OpenOptions {
    flags: u32,
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FileTimes {
    accessed: Option<SystemTime>,
    modified: Option<SystemTime>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct FilePermissions(u32);

#[derive(Copy, Clone)]
pub struct FileType(u32);

#[derive(Debug)]
pub struct DirBuilder {}

impl FileAttr {
    pub fn size(&self) -> u64 {
        self.0.size
    }
    pub fn mode(&self) -> u32 {
        self.0.mode
    }
    pub fn kind(&self) -> u32 {
        self.0.kind
    }
    pub fn inode(&self) -> u64 {
        self.0.inode
    }
    pub fn uid(&self) -> u32 {
        self.0.uid
    }
    pub fn gid(&self) -> u32 {
        self.0.gid
    }
    pub fn nlink(&self) -> u32 {
        self.0.nlink
    }
    pub fn perm(&self) -> FilePermissions {
        FilePermissions(self.0.mode)
    }
    pub fn file_type(&self) -> FileType {
        FileType(self.0.kind)
    }
    pub fn modified(&self) -> io::Result<SystemTime> {
        time_of(self.0.mtime_ns)
    }
    pub fn accessed(&self) -> io::Result<SystemTime> {
        time_of(self.0.atime_ns)
    }
    /// There is no creation time; the last status change is the closest thing.
    pub fn created(&self) -> io::Result<SystemTime> {
        unsupported()
    }
    pub fn changed_ns(&self) -> u64 {
        self.0.ctime_ns
    }
    pub fn volume(&self) -> u64 {
        self.0.volume
    }
}

/// A file timestamp, or "unsupported" when the filesystem recorded none (0).
fn time_of(ns: u64) -> io::Result<SystemTime> {
    if ns == 0 { unsupported() } else { Ok(SystemTime::from_epoch_nanos(ns)) }
}

impl FilePermissions {
    pub fn mode(&self) -> u32 {
        self.0
    }
    pub fn from_mode(mode: u32) -> FilePermissions {
        FilePermissions(mode & 0o7777)
    }
    pub fn readonly(&self) -> bool {
        self.0 & 0o222 == 0
    }
    pub fn set_readonly(&mut self, readonly: bool) {
        if readonly {
            self.0 &= !0o222;
        } else {
            self.0 |= 0o222;
        }
    }
}

impl fmt::Debug for FilePermissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilePermissions").field("mode", &format_args!("{:o}", self.0)).finish()
    }
}

impl FileTimes {
    pub fn set_accessed(&mut self, t: SystemTime) {
        self.accessed = Some(t);
    }
    pub fn set_modified(&mut self, t: SystemTime) {
        self.modified = Some(t);
    }
    fn args(&self) -> (u64, u64) {
        let f = |t: &Option<SystemTime>| t.as_ref().map_or(abi::TIME_OMIT, |t| t.to_epoch_nanos());
        (f(&self.accessed), f(&self.modified))
    }
}

impl FileType {
    pub fn kind(&self) -> u32 {
        self.0
    }
    pub fn is_dir(&self) -> bool {
        self.0 == FileKind::Dir as u32
    }
    pub fn is_file(&self) -> bool {
        self.0 == FileKind::File as u32
    }
    pub fn is_symlink(&self) -> bool {
        self.0 == FileKind::Symlink as u32
    }
}

impl PartialEq for FileType {
    fn eq(&self, other: &FileType) -> bool {
        self.0 == other.0
    }
}
impl Eq for FileType {}

impl Hash for FileType {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.hash(h)
    }
}

impl fmt::Debug for FileType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileType").field("kind", &self.0).finish()
    }
}

impl fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadDir").field("root", &self.root).finish()
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<io::Result<DirEntry>> {
        let (name, kind) = self.entries.next()?;
        Some(Ok(DirEntry { root: self.root.clone(), name, kind }))
    }
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }
    pub fn file_name(&self) -> OsString {
        self.name.clone()
    }
    pub fn metadata(&self) -> io::Result<FileAttr> {
        lstat(&self.path())
    }
    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(FileType(self.kind))
    }
}

impl OpenOptions {
    pub fn new() -> OpenOptions {
        OpenOptions { flags: 0, read: false, write: false, append: false, truncate: false, create: false, create_new: false }
    }
    pub fn read(&mut self, read: bool) {
        self.read = read;
    }
    pub fn write(&mut self, write: bool) {
        self.write = write;
    }
    pub fn append(&mut self, append: bool) {
        self.append = append;
    }
    pub fn truncate(&mut self, truncate: bool) {
        self.truncate = truncate;
    }
    pub fn create(&mut self, create: bool) {
        self.create = create;
    }
    pub fn create_new(&mut self, create_new: bool) {
        self.create_new = create_new;
    }

    fn to_flags(&self) -> io::Result<u32> {
        let writing = self.write || self.append;
        if !self.read && !writing {
            return Err(io::Error::from_raw_os_error(abi::Errno::Inval as i32));
        }
        if !writing && (self.truncate || self.create || self.create_new) {
            return Err(io::Error::from_raw_os_error(abi::Errno::Inval as i32));
        }
        let mut f = self.flags;
        if self.read {
            f |= open::READ;
        }
        if writing {
            f |= open::WRITE;
        }
        if self.append {
            f |= open::APPEND;
        }
        if self.truncate {
            f |= open::TRUNC;
        }
        if self.create || self.create_new {
            f |= open::CREATE;
        }
        if self.create_new {
            f |= open::EXCL;
        }
        Ok(f)
    }
}

impl File {
    pub fn raw_handle(&self) -> u32 {
        self.0.raw()
    }

    pub fn handle(&self) -> &Handle {
        &self.0
    }

    pub fn from_handle(h: Handle) -> File {
        File(h)
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<File> {
        let b = bytes(path);
        let fd = call::raw(sys::OPEN, [b.as_ptr() as u64, b.len() as u64, opts.to_flags()? as u64, 0, 0, 0])?;
        Ok(File(Handle::from_raw(fd as u32)))
    }

    pub fn file_attr(&self) -> io::Result<FileAttr> {
        call::fstat(self.0.raw()).map(FileAttr)
    }

    pub fn fsync(&self) -> io::Result<()> {
        call::raw(sys::FSYNC, [self.0.raw() as u64, 0, 0, 0, 0, 0]).map(|_| ())
    }
    pub fn datasync(&self) -> io::Result<()> {
        call::raw(sys::FSYNC, [self.0.raw() as u64, 1, 0, 0, 0, 0]).map(|_| ())
    }
    fn flock(&self, op: u32) -> io::Result<()> {
        call::raw(sys::FLOCK, [self.0.raw() as u64, op as u64, 0, 0, 0, 0]).map(|_| ())
    }
    fn try_flock(&self, op: u32) -> Result<(), TryLockError> {
        match self.flock(op | abi::flock::NB) {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(abi::Errno::Again as i32) => Err(TryLockError::WouldBlock),
            Err(e) => Err(TryLockError::Error(e)),
        }
    }
    pub fn lock(&self) -> io::Result<()> {
        self.flock(abi::flock::EX)
    }
    pub fn lock_shared(&self) -> io::Result<()> {
        self.flock(abi::flock::SH)
    }
    pub fn try_lock(&self) -> Result<(), TryLockError> {
        self.try_flock(abi::flock::EX)
    }
    pub fn try_lock_shared(&self) -> Result<(), TryLockError> {
        self.try_flock(abi::flock::SH)
    }
    pub fn unlock(&self) -> io::Result<()> {
        self.flock(abi::flock::UN)
    }
    pub fn truncate(&self, size: u64) -> io::Result<()> {
        call::raw(sys::FTRUNCATE, [self.0.raw() as u64, size, 0, 0, 0, 0]).map(|_| ())
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match bufs.iter_mut().find(|b| !b.is_empty()) {
            Some(b) => self.0.read(b),
            None => Ok(0),
        }
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn read_buf(&self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let n = self.0.read(cursor.ensure_init())?;
        // SAFETY: `ensure_init` initialised the whole buffer and `read` filled `n` bytes of it.
        unsafe { cursor.advance(n) };
        Ok(())
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|b| !b.is_empty()) {
            Some(b) => self.0.write(b),
            None => Ok(0),
        }
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn flush(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn seek(&self, pos: SeekFrom) -> io::Result<u64> {
        let (off, wh) = match pos {
            SeekFrom::Start(n) => (n as i64, whence::SET),
            SeekFrom::Current(n) => (n, whence::CUR),
            SeekFrom::End(n) => (n, whence::END),
        };
        call::raw(sys::SEEK, [self.0.raw() as u64, off as u64, wh as u64, 0, 0, 0])
    }

    pub fn size(&self) -> Option<io::Result<u64>> {
        Some(self.file_attr().map(|a| a.size()))
    }

    pub fn tell(&self) -> io::Result<u64> {
        self.seek(SeekFrom::Current(0))
    }

    pub fn duplicate(&self) -> io::Result<File> {
        self.0.duplicate().map(File)
    }

    pub fn set_permissions(&self, perm: FilePermissions) -> io::Result<()> {
        call::raw(sys::FCHMOD, [self.0.raw() as u64, perm.0 as u64, 0, 0, 0, 0]).map(|_| ())
    }

    pub fn set_times(&self, times: FileTimes) -> io::Result<()> {
        let (a, m) = times.args();
        call::raw(sys::FUTIMES, [self.0.raw() as u64, a, m, 0, 0, 0]).map(|_| ())
    }
}

impl DirBuilder {
    pub fn new() -> DirBuilder {
        DirBuilder {}
    }

    pub fn mkdir(&self, p: &Path) -> io::Result<()> {
        path_call(sys::MKDIR, p).map(|_| ())
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File").field("fd", &self.0.raw()).finish()
    }
}

pub fn readdir(p: &Path) -> io::Result<ReadDir> {
    let b = bytes(p);
    let fd = call::raw(sys::OPEN, [b.as_ptr() as u64, b.len() as u64, (open::READ | open::DIR) as u64, 0, 0, 0])?;
    let handle = Handle::from_raw(fd as u32);
    let mut entries = Vec::new();
    loop {
        let mut e = abi::DirEntry::empty();
        if call::raw(sys::READDIR, [handle.raw() as u64, &mut e as *mut _ as u64, 0, 0, 0, 0])? == 0 {
            break;
        }
        let name = e.name();
        if name == b"." || name == b".." {
            continue;
        }
        // SAFETY: names are bytes of a UTF-8 path component.
        entries.push((unsafe { OsString::from_encoded_bytes_unchecked(name.to_vec()) }, e.kind));
    }
    Ok(ReadDir { entries: entries.into_iter(), root: p.to_path_buf() })
}

pub fn unlink(p: &Path) -> io::Result<()> {
    // The kernel's `unlink` removes files and empty directories alike; keep `remove_file`
    // from deleting directories.
    if lstat(p)?.file_type().is_dir() {
        return Err(io::Error::from_raw_os_error(abi::Errno::IsDir as i32));
    }
    path_call(sys::UNLINK, p).map(|_| ())
}

pub fn rename(old: &Path, new: &Path) -> io::Result<()> {
    let (a, b) = (bytes(old), bytes(new));
    call::raw(sys::RENAME, [a.as_ptr() as u64, a.len() as u64, b.as_ptr() as u64, b.len() as u64, 0, 0]).map(|_| ())
}

pub fn set_perm(p: &Path, perm: FilePermissions) -> io::Result<()> {
    let b = bytes(p);
    call::raw(sys::CHMOD, [b.as_ptr() as u64, b.len() as u64, perm.0 as u64, 0, 0, 0]).map(|_| ())
}

pub fn set_perm_nofollow(p: &Path, perm: FilePermissions) -> io::Result<()> {
    set_perm(p, perm)
}

fn utimes(p: &Path, times: FileTimes, flags: u64) -> io::Result<()> {
    let b = bytes(p);
    let (a, m) = times.args();
    call::raw(sys::UTIMES, [b.as_ptr() as u64, b.len() as u64, a, m, flags, 0]).map(|_| ())
}

pub fn set_times(p: &Path, times: FileTimes) -> io::Result<()> {
    utimes(p, times, 0)
}

pub fn set_times_nofollow(p: &Path, times: FileTimes) -> io::Result<()> {
    utimes(p, times, abi::utimes::NOFOLLOW)
}

pub fn rmdir(p: &Path) -> io::Result<()> {
    if !lstat(p)?.file_type().is_dir() {
        return Err(io::Error::from_raw_os_error(abi::Errno::NotDir as i32));
    }
    path_call(sys::UNLINK, p).map(|_| ())
}

pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    crate::sys::fs::common::remove_dir_all(path)
}

pub fn exists(path: &Path) -> io::Result<bool> {
    crate::sys::fs::common::exists(path)
}

pub fn readlink(p: &Path) -> io::Result<PathBuf> {
    let b = bytes(p);
    let mut buf = vec![0u8; abi::MAX_PATH];
    let n = call::raw(sys::READLINK, [b.as_ptr() as u64, b.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0])?;
    buf.truncate(n as usize);
    // SAFETY: the kernel stores link targets as UTF-8 strings.
    Ok(PathBuf::from(unsafe { OsString::from_encoded_bytes_unchecked(buf) }))
}

pub fn symlink(original: &Path, link: &Path) -> io::Result<()> {
    let (a, b) = (bytes(original), bytes(link));
    call::raw(sys::SYMLINK, [a.as_ptr() as u64, a.len() as u64, b.as_ptr() as u64, b.len() as u64, 0, 0]).map(|_| ())
}

pub fn link(src: &Path, dst: &Path) -> io::Result<()> {
    let (a, b) = (bytes(src), bytes(dst));
    call::raw(sys::LINK, [a.as_ptr() as u64, a.len() as u64, b.as_ptr() as u64, b.len() as u64, 0, 0]).map(|_| ())
}

pub fn stat(p: &Path) -> io::Result<FileAttr> {
    let mut st = abi::Stat::default();
    let b = bytes(p);
    call::raw(sys::STAT, [b.as_ptr() as u64, b.len() as u64, &mut st as *mut _ as u64, 0, 0, 0])?;
    Ok(FileAttr(st))
}

pub fn lstat(p: &Path) -> io::Result<FileAttr> {
    let mut st = abi::Stat::default();
    let b = bytes(p);
    call::raw(sys::LSTAT, [b.as_ptr() as u64, b.len() as u64, &mut st as *mut _ as u64, 0, 0, 0])?;
    Ok(FileAttr(st))
}

/// Make `p` absolute, resolve `.`, `..` and symbolic links.
pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
    use crate::collections::VecDeque;
    use crate::path::Component::*;
    stat(p)?;
    let abs = if p.is_absolute() { p.to_path_buf() } else { crate::sys::paths::getcwd()?.join(p) };
    let mut pending: VecDeque<OsString> = VecDeque::new();
    for c in abs.components() {
        if let Normal(n) = c {
            pending.push_back(n.to_os_string());
        } else if let ParentDir = c {
            pending.push_back(OsString::from(".."));
        }
    }
    let mut out = PathBuf::from("/");
    let mut links = 0;
    while let Some(n) = pending.pop_front() {
        if n == ".." {
            out.pop();
            continue;
        }
        let cand = out.join(&n);
        match readlink(&cand) {
            Ok(target) => {
                links += 1;
                if links > abi::SYMLOOP_MAX {
                    return Err(io::Error::from_raw_os_error(abi::Errno::Loop as i32));
                }
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                let mut front: Vec<OsString> = Vec::new();
                for c in target.components() {
                    match c {
                        Normal(x) => front.push(x.to_os_string()),
                        ParentDir => front.push(OsString::from("..")),
                        _ => {}
                    }
                }
                for x in front.into_iter().rev() {
                    pending.push_front(x);
                }
            }
            Err(_) => out = cand, // not a link
        }
    }
    Ok(out)
}

pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
    crate::sys::fs::common::copy(from, to)
}
