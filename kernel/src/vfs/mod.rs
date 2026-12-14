//! Virtual filesystem: inode/file traits, mount table, path resolution and per-process handle tables.
//!
//! Locking: inode implementations use `SpinLock` (imported as `Mutex`) internally and never block while holding it;
//! blocking objects (pipes, tty) use `WaitQueue` + `IrqLock` state.

pub mod devfs;
pub mod eventfd;
pub mod ldisc;
pub mod rawdisk;
pub mod pipe;
pub mod pty;
pub mod rfsfs;
pub mod sysfs;
pub mod tmpfs;
pub mod tty;
pub mod unix;

use abi::perm::{self, Cred};
use abi::{Errno, FileKind, Stat, open};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};
use crate::sync::SpinLock as Mutex;

pub type Result<T> = core::result::Result<T, Errno>;

/// Directory listing item: name, kind, inode number.
pub type DirItem = (String, FileKind, u64);

/// Current wall-clock time in nanoseconds since the epoch (0 without an RTC).
pub fn now_ns() -> u64 {
    crate::rtc::unix_ns().unwrap_or(0)
}

static NEXT_INODE: AtomicU64 = AtomicU64::new(1);
pub fn next_inode_id() -> u64 {
    NEXT_INODE.fetch_add(1, Ordering::Relaxed)
}

/// A node in a filesystem. Methods that don't apply to a kind of node return an error by default.
pub trait Inode: Send + Sync {
    fn id(&self) -> u64;
    fn kind(&self) -> FileKind;
    fn size(&self) -> u64 {
        0
    }
    fn mode(&self) -> u32 {
        if self.kind() == FileKind::Dir { 0o755 } else { 0o644 }
    }
    fn uid(&self) -> u32 {
        0
    }
    fn gid(&self) -> u32 {
        0
    }
    fn nlink(&self) -> u32 {
        1
    }
    /// Access, modification and status-change times in nanoseconds since the Unix epoch
    /// (0 = unknown).
    fn atime_ns(&self) -> u64 {
        0
    }
    fn mtime_ns(&self) -> u64 {
        0
    }
    fn ctime_ns(&self) -> u64 {
        0
    }
    fn stat(&self) -> Stat {
        Stat {
            kind: self.kind() as u32,
            mode: self.mode(),
            uid: self.uid(),
            gid: self.gid(),
            size: self.size(),
            inode: self.id(),
            nlink: self.nlink(),
            _pad: 0,
            atime_ns: self.atime_ns(),
            mtime_ns: self.mtime_ns(),
            ctime_ns: self.ctime_ns(),
            volume: self.volume(),
        }
    }
    /// Identifies the filesystem instance, so `rename` can refuse to cross filesystems that
    /// cannot move nodes between each other, and `Stat::volume` (`st_dev`) can tell filesystems
    /// apart. tmpfs is 1, RFS volumes start at 2, the other in-memory filesystems use 0.
    fn volume(&self) -> u64 {
        0
    }
    /// Change permission bits and/or ownership. Permission checks are done by the VFS.
    fn set_attr(&self, _mode: Option<u32>, _uid: Option<u32>, _gid: Option<u32>) -> Result<()> {
        Err(Errno::Perm)
    }
    /// Set access and/or modification time (nanoseconds since the epoch). Permission checks are
    /// done by the VFS.
    fn set_times(&self, _atime: Option<u64>, _mtime: Option<u64>) -> Result<()> {
        Err(Errno::Perm)
    }
    fn read_at(&self, _off: u64, _buf: &mut [u8]) -> Result<usize> {
        Err(if self.kind() == FileKind::Dir { Errno::IsDir } else { Errno::Inval })
    }
    fn write_at(&self, _off: u64, _buf: &[u8]) -> Result<usize> {
        Err(if self.kind() == FileKind::Dir { Errno::IsDir } else { Errno::Inval })
    }
    fn truncate(&self, _size: u64) -> Result<()> {
        Err(Errno::Inval)
    }
    fn lookup(&self, _name: &str) -> Result<Arc<dyn Inode>> {
        Err(Errno::NotDir)
    }
    /// Create `name` owned by `owner` with the default mode for `kind` (files 0644, directories 0755).
    fn create(&self, _name: &str, _kind: FileKind, _owner: Cred) -> Result<Arc<dyn Inode>> {
        Err(Errno::NotDir)
    }
    /// Add `inode` under `name` (used by rename).
    fn link(&self, _name: &str, _inode: Arc<dyn Inode>) -> Result<()> {
        Err(Errno::NotDir)
    }
    /// Remove the entry `name`; directories must be empty.
    fn unlink(&self, _name: &str) -> Result<()> {
        Err(Errno::NotDir)
    }
    /// Remove the entry `name` without emptiness checks (the node lives on elsewhere, e.g. after rename).
    fn remove_entry(&self, _name: &str) -> Result<()> {
        Err(Errno::NotDir)
    }
    fn readdir_at(&self, _index: usize) -> Result<Option<DirItem>> {
        Err(Errno::NotDir)
    }
    /// Target of a symbolic link.
    fn read_link(&self) -> Result<String> {
        Err(Errno::Inval)
    }
    /// Create the symbolic link `name` -> `target` in this directory.
    fn symlink(&self, _name: &str, _target: &str, _owner: Cred) -> Result<Arc<dyn Inode>> {
        Err(Errno::NotDir)
    }
    /// Move the entry `name` of this directory to `new_name` in `new_dir` (same filesystem),
    /// replacing a compatible existing entry. Filesystems that can do this atomically override it;
    /// the default is link-then-unlink.
    fn rename_entry(&self, name: &str, new_dir: &Arc<dyn Inode>, new_name: &str) -> Result<()> {
        let node = self.lookup(name)?;
        match new_dir.lookup(new_name) {
            Ok(existing) => {
                if existing.id() == node.id() && existing.volume() == node.volume() {
                    return Ok(()); // two names of one file
                }
                match (node.kind() == FileKind::Dir, existing.kind() == FileKind::Dir) {
                    (false, true) => return Err(Errno::IsDir),
                    (true, false) => return Err(Errno::NotDir),
                    _ => {}
                }
                new_dir.unlink(new_name)?; // fails with NotEmpty for non-empty dirs
            }
            Err(Errno::NoEnt) => {}
            Err(e) => return Err(e),
        }
        new_dir.link(new_name, node)?;
        self.remove_entry(name)
    }
    /// A directory entry pointing at this node was removed (in-memory filesystems keep the link
    /// count themselves).
    fn dropped_link(&self) {}
    /// Counterpart of `dropped_link`: a second directory entry now points at this node.
    fn added_link(&self) {}
    /// A frame holding page `idx` of this regular file that is *shared with the filesystem's
    /// own cache* (the unified buffer cache), with one reference taken for the caller (release
    /// with `pmm::frame_put`). `None` if the filesystem has no such frame (a hole, a filesystem
    /// without a disk cache): the page cache then keeps a private copy.
    fn cache_page(&self, _idx: u64) -> Result<Option<u64>> {
        Ok(None)
    }
    /// The page returned by `cache_page` was modified through a mapping: write it back eventually.
    fn cache_page_dirty(&self, _idx: u64) {}
    /// Make this file's data and metadata durable (a no-op for filesystems without a disk).
    fn fsync(&self, _datasync: bool) -> Result<()> {
        Ok(())
    }
    /// Space accounting of the filesystem this node lives on.
    fn statfs(&self) -> Result<abi::StatFs> {
        Err(Errno::NoSys)
    }
    /// Special nodes (tty, pipes) return their own stateful file object instead of the generic offset-based one.
    fn open_special(&self) -> Option<Arc<dyn FileOps>> {
        None
    }
}

/// An open file description: what handles refer to. Shared by `dup`ed handles.
pub trait FileOps: Send + Sync {
    fn read(&self, _buf: &mut [u8]) -> Result<usize> {
        Err(Errno::BadF)
    }
    fn write(&self, _buf: &[u8]) -> Result<usize> {
        Err(Errno::BadF)
    }
    fn seek(&self, _off: i64, _whence: u32) -> Result<u64> {
        Err(Errno::Inval)
    }
    fn stat(&self) -> Result<Stat>;
    fn readdir(&self) -> Result<Option<DirItem>> {
        Err(Errno::NotDir)
    }
    /// The regular file behind this open file and the flags it was opened with (for `mmap`).
    fn mapping(&self) -> Option<(Arc<dyn Inode>, u32)> {
        None
    }
    /// `fsync`/`fdatasync`.
    fn fsync(&self, _datasync: bool) -> Result<()> {
        Ok(())
    }
    /// The inode behind this open file, if it has one (files, directories, devices).
    fn inode(&self) -> Option<Arc<dyn Inode>> {
        None
    }
    /// Readiness for `poll` (`abi::poll::*` bits; `events` says what the caller asks about, ERR
    /// and HUP are always reported). Runs with interrupts off: only atomics and `IrqLock`s.
    /// Plain files are always ready.
    fn poll(&self, events: u16) -> u16 {
        events & (abi::poll::IN | abi::poll::OUT)
    }
    /// File status flags that `fcntl(GETFL)` reports (`abi::open::NONBLOCK`).
    fn status_flags(&self) -> u32 {
        0
    }
    fn set_status_flags(&self, _flags: u32) -> Result<()> {
        Ok(())
    }
    /// Pipe capacity in bytes.
    fn pipe_size(&self) -> Result<usize> {
        Err(Errno::Inval)
    }
    fn set_pipe_size(&self, _size: usize) -> Result<usize> {
        Err(Errno::Inval)
    }
    /// Terminal foreground process group.
    fn tcgetpgrp(&self) -> Result<u64> {
        Err(Errno::NotTty)
    }
    fn tcsetpgrp(&self, _pgid: u64) -> Result<()> {
        Err(Errno::NotTty)
    }
    /// Terminal modes and size (they belong to the terminal, not to the open file).
    fn termios(&self) -> Result<abi::Termios> {
        Err(Errno::NotTty)
    }
    fn set_termios(&self, _t: &abi::Termios) -> Result<()> {
        Err(Errno::NotTty)
    }
    fn winsize(&self) -> Result<abi::WinSize> {
        Err(Errno::NotTty)
    }
    fn set_winsize(&self, _w: &abi::WinSize) -> Result<()> {
        Err(Errno::NotTty)
    }
    /// The socket behind this open file, for the socket calls.
    fn socket(&self) -> Option<&crate::net::SocketFile> {
        None
    }
    /// The local socket (`socketpair`) behind this open file.
    fn unix(&self) -> Option<&unix::UnixSocket> {
        None
    }
    /// This file carries messages of up to this many bytes: one `read` or `write` of the
    /// caller's must be one call here.
    fn message_size(&self) -> Option<usize> {
        None
    }
}

/// Woken whenever a pollable object (pipe, terminal) changes state; `poll` sleeps on it.
pub static POLL_WQ: crate::sync::WaitQueue = crate::sync::WaitQueue::new();

/// Advisory `flock` locks. Keyed by (volume, inode) and owned by the open file description.
mod flock {
    use super::*;
    use crate::sync::{IrqLock, WaitQueue};

    struct Entry {
        key: (u64, u64),
        owner: usize,
        exclusive: bool,
    }
    static LOCKS: IrqLock<Vec<Entry>> = IrqLock::new(Vec::new());
    static WQ: WaitQueue = WaitQueue::new();

    /// Try to take (or convert to) the lock; true on success.
    fn try_take(key: (u64, u64), owner: usize, exclusive: bool) -> bool {
        let mut l = LOCKS.lock();
        let others = l.iter().any(|e| e.key == key && e.owner != owner && (exclusive || e.exclusive));
        if others {
            return false;
        }
        match l.iter_mut().find(|e| e.key == key && e.owner == owner) {
            Some(e) => e.exclusive = exclusive,
            None => l.push(Entry { key, owner, exclusive }),
        }
        true
    }

    pub fn lock(key: (u64, u64), owner: usize, op: u32, nonblock: bool) -> Result<()> {
        use abi::flock::*;
        if op & UN != 0 {
            release(owner, Some(key));
            return Ok(());
        }
        let exclusive = match op & (SH | EX) {
            SH => false,
            EX => true,
            _ => return Err(Errno::Inval),
        };
        if try_take(key, owner, exclusive) {
            return Ok(());
        }
        if op & NB != 0 || nonblock {
            return Err(Errno::Again);
        }
        loop {
            let ok = WQ.wait_until(|| {
                let l = LOCKS.lock();
                !l.iter().any(|e| e.key == key && e.owner != owner && (exclusive || e.exclusive))
            });
            if !ok {
                return Err(Errno::Intr);
            }
            if try_take(key, owner, exclusive) {
                return Ok(());
            }
        }
    }

    /// Drop `owner`'s lock on `key` (or all of its locks).
    pub fn release(owner: usize, key: Option<(u64, u64)>) {
        LOCKS.lock().retain(|e| !(e.owner == owner && key.is_none_or(|k| k == e.key)));
        WQ.wake_all();
    }
}

pub trait FileSystem: Send + Sync {
    fn root(&self) -> Arc<dyn Inode>;
    /// Write cached data back to stable storage.
    fn sync(&self) -> Result<()> {
        Ok(())
    }
}

/// Generic offset-based file over an inode.
struct InodeFile {
    inode: Arc<dyn Inode>,
    /// The file offset. A sleeping lock: it is held across the filesystem call, which may wait
    /// for the disk (like Linux's `f_pos_lock`).
    pos: crate::sync::Mutex<u64>,
    flags: u32,
}

impl FileOps for InodeFile {
    fn read(&self, buf: &mut [u8]) -> Result<usize> {
        if self.flags & open::READ == 0 && self.inode.kind() != FileKind::Dir {
            return Err(Errno::BadF);
        }
        let mut pos = self.pos.lock();
        crate::pagecache::before_read(&self.inode);
        let n = self.inode.read_at(*pos, buf)?;
        *pos += n as u64;
        Ok(n)
    }
    fn write(&self, buf: &[u8]) -> Result<usize> {
        if self.flags & open::WRITE == 0 {
            return Err(Errno::BadF);
        }
        let mut pos = self.pos.lock();
        if self.flags & open::APPEND != 0 {
            *pos = self.inode.size();
        }
        let n = self.inode.write_at(*pos, buf)?;
        crate::pagecache::note_write(&self.inode, *pos, &buf[..n]);
        *pos += n as u64;
        Ok(n)
    }
    fn seek(&self, off: i64, whence: u32) -> Result<u64> {
        if self.inode.kind() == FileKind::Dir {
            return Err(Errno::IsDir);
        }
        let mut pos = self.pos.lock();
        let base = match whence {
            abi::whence::SET => 0,
            abi::whence::CUR => *pos as i64,
            abi::whence::END => self.inode.size() as i64,
            _ => return Err(Errno::Inval),
        };
        let new = base.checked_add(off).filter(|&n| n >= 0).ok_or(Errno::Inval)?;
        *pos = new as u64;
        Ok(*pos)
    }
    fn stat(&self) -> Result<Stat> {
        Ok(self.inode.stat())
    }
    fn mapping(&self) -> Option<(Arc<dyn Inode>, u32)> {
        (self.inode.kind() == FileKind::File).then(|| (self.inode.clone(), self.flags))
    }
    fn fsync(&self, datasync: bool) -> Result<()> {
        crate::pagecache::before_read(&self.inode); // stores through shared mappings first
        self.inode.fsync(datasync)
    }
    fn inode(&self) -> Option<Arc<dyn Inode>> {
        Some(self.inode.clone())
    }
    fn status_flags(&self) -> u32 {
        self.flags
    }
    fn readdir(&self) -> Result<Option<DirItem>> {
        let mut pos = self.pos.lock();
        let item = self.inode.readdir_at(*pos as usize)?;
        if item.is_some() {
            *pos += 1;
        }
        Ok(item)
    }
}

impl Drop for InodeFile {
    fn drop(&mut self) {
        flock::release(self as *const _ as usize, None);
    }
}

/// `flock` on an open file (any file with an inode).
pub fn flock_handle(file: &Arc<dyn FileOps>, op: u32) -> Result<()> {
    let inode = file.inode().ok_or(Errno::Inval)?;
    // Lock identity is the open file description (the `Arc` allocation), shared by `dup`s.
    let owner = Arc::as_ptr(file) as *const () as usize;
    flock::lock((inode.volume(), inode.id()), owner, op, false)
}

/// Releases the `flock` locks of descriptions that are not `InodeFile`s (wrappers) - none yet.
pub fn open_inode(inode: Arc<dyn Inode>, flags: u32) -> Arc<dyn FileOps> {
    inode.open_special().unwrap_or_else(|| Arc::new(InodeFile { inode, pos: crate::sync::Mutex::new(0), flags }))
}

// ---------------------------------------------------------------------------------------------
// Mount table and path resolution
// ---------------------------------------------------------------------------------------------

struct Mount {
    path: Vec<String>,
    root: Arc<dyn Inode>,
    fs: Arc<dyn FileSystem>,
}

static MOUNTS: Mutex<Vec<Mount>> = Mutex::new(Vec::new());

/// Mount `fs` at the absolute `path` (which must already exist as a directory, except for "/").
pub fn mount(path: &str, fs: Arc<dyn FileSystem>) -> Result<()> {
    let comps = vfspath::normalize("/", path).map_err(|_| Errno::Inval)?;
    if !comps.is_empty() {
        let node = resolve_components(Cred::ROOT, &comps)?;
        if node.kind() != FileKind::Dir {
            return Err(Errno::NotDir);
        }
    }
    let mut m = MOUNTS.lock();
    m.retain(|x| x.path != comps);
    m.push(Mount { path: comps, root: fs.root(), fs });
    Ok(())
}

fn mount_at(comps: &[String]) -> Option<Arc<dyn Inode>> {
    MOUNTS.lock().iter().find(|m| m.path == comps).map(|m| m.root.clone())
}

/// May `cred` do `want` (mask of `perm::R/W/X`) to `node`?
pub fn check_access(cred: Cred, node: &dyn Inode, want: u32) -> Result<()> {
    if perm::allowed(cred, node.mode(), node.uid(), node.gid(), node.kind() == FileKind::Dir, want) {
        Ok(())
    } else {
        Err(Errno::Acces)
    }
}

/// Walk `comps` from the root; every directory passed through needs search (execute) permission.
/// Symbolic links are followed (at most `abi::SYMLOOP_MAX` in one walk, else `Loop`); the last
/// component only if `follow_last`. `..` in a link target is applied to the path resolved so far
/// (a `..` in the caller's own path was already collapsed lexically by `norm`).
fn walk(cred: Cred, comps: &[String], follow_last: bool) -> Result<Arc<dyn Inode>> {
    walk_path(cred, comps, follow_last).map(|(n, _)| n)
}

/// `walk` that also returns the physical path of the result (every symbolic link it followed
/// replaced by its target, `..` applied).
fn walk_path(cred: Cred, comps: &[String], follow_last: bool) -> Result<(Arc<dyn Inode>, Vec<String>)> {
    use alloc::collections::VecDeque;
    let root = mount_at(&[]).ok_or(Errno::NoEnt)?;
    let mut pending: VecDeque<String> = comps.iter().cloned().collect();
    let mut stack: Vec<(String, Arc<dyn Inode>)> = Vec::new();
    let mut links = 0;
    while let Some(comp) = pending.pop_front() {
        if comp == "." || comp.is_empty() {
            continue;
        }
        if comp == ".." {
            stack.pop();
            continue;
        }
        let cur = stack.last().map_or(&root, |(_, n)| n).clone();
        if cur.kind() != FileKind::Dir {
            return Err(Errno::NotDir);
        }
        check_access(cred, &*cur, perm::X)?;
        let mut node = cur.lookup(&comp)?;
        let mut path: Vec<String> = stack.iter().map(|(n, _)| n.clone()).collect();
        path.push(comp.clone());
        if let Some(r) = mount_at(&path) {
            node = r;
        }
        if node.kind() == FileKind::Symlink && (follow_last || !pending.is_empty()) {
            links += 1;
            if links > abi::SYMLOOP_MAX {
                return Err(Errno::Loop);
            }
            let target = node.read_link()?;
            if target.starts_with('/') {
                stack.clear();
            }
            for t in target.split('/').rev().filter(|t| !t.is_empty()) {
                pending.push_front(String::from(t));
            }
            continue;
        }
        stack.push((comp, node));
    }
    let node = stack.last().map_or(root, |(_, n)| n.clone());
    Ok((node, stack.into_iter().map(|(c, _)| c).collect()))
}

fn resolve_components(cred: Cred, comps: &[String]) -> Result<Arc<dyn Inode>> {
    walk(cred, comps, true)
}

fn norm(cwd: &str, path: &str) -> Result<Vec<String>> {
    vfspath::normalize(cwd, path).map_err(|e| match e {
        vfspath::PathError::NameTooLong => Errno::NameTooLong,
        vfspath::PathError::Empty => Errno::NoEnt,
    })
}

/// Resolve `path`, following a symbolic link in the last component.
pub fn resolve(cred: Cred, cwd: &str, path: &str) -> Result<Arc<dyn Inode>> {
    resolve_components(cred, &norm(cwd, path)?)
}

/// Resolve `path` without following a symbolic link in the last component.
pub fn resolve_nofollow(cred: Cred, cwd: &str, path: &str) -> Result<Arc<dyn Inode>> {
    walk(cred, &norm(cwd, path)?, false)
}

/// Resolve the directory containing `path` and return it with the final name.
fn resolve_parent(cred: Cred, cwd: &str, path: &str) -> Result<(Arc<dyn Inode>, String)> {
    let mut comps = norm(cwd, path)?;
    let name = comps.pop().ok_or(Errno::Inval)?; // "/" has no parent entry
    let dir = resolve_components(cred, &comps)?;
    if dir.kind() != FileKind::Dir {
        return Err(Errno::NotDir);
    }
    Ok((dir, name))
}

/// Like `resolve_parent`, and additionally requires write+search permission on the directory
/// (needed to add, remove or rename entries).
fn resolve_parent_for_write(cred: Cred, cwd: &str, path: &str) -> Result<(Arc<dyn Inode>, String)> {
    let (dir, name) = resolve_parent(cred, cwd, path)?;
    check_access(cred, &*dir, perm::W | perm::X)?;
    Ok((dir, name))
}

pub fn open_path(cred: Cred, cwd: &str, path: &str, flags: u32) -> Result<Arc<dyn FileOps>> {
    let inode = match resolve(cred, cwd, path) {
        Ok(i) => {
            if flags & open::CREATE != 0 && flags & open::EXCL != 0 {
                return Err(Errno::Exist);
            }
            i
        }
        Err(Errno::NoEnt) if flags & open::CREATE != 0 => {
            let (dir, name) = resolve_parent_for_write(cred, cwd, path)?;
            dir.create(&name, FileKind::File, cred)?
        }
        Err(e) => return Err(e),
    };
    if inode.kind() == FileKind::Dir && flags & open::WRITE != 0 {
        return Err(Errno::IsDir);
    }
    if flags & open::DIR != 0 && inode.kind() != FileKind::Dir {
        return Err(Errno::NotDir);
    }
    let mut want = 0;
    if flags & open::READ != 0 {
        want |= perm::R;
    }
    if flags & open::WRITE != 0 {
        want |= perm::W;
    }
    if want == 0 {
        want = perm::R;
    }
    check_access(cred, &*inode, want)?;
    if flags & open::TRUNC != 0 && flags & open::WRITE != 0 && inode.kind() == FileKind::File {
        inode.truncate(0)?;
        crate::pagecache::note_truncate(&inode, 0);
    }
    Ok(open_inode(inode, flags))
}

pub fn stat_path(cred: Cred, cwd: &str, path: &str) -> Result<Stat> {
    Ok(resolve(cred, cwd, path)?.stat())
}

/// `stat` that reports a final symbolic link itself.
pub fn lstat_path(cred: Cred, cwd: &str, path: &str) -> Result<Stat> {
    Ok(resolve_nofollow(cred, cwd, path)?.stat())
}

pub fn statfs_path(cred: Cred, cwd: &str, path: &str) -> Result<abi::StatFs> {
    resolve(cred, cwd, path)?.statfs()
}

/// Create the symbolic link `path` pointing at `target` (not interpreted until followed).
pub fn symlink(cred: Cred, cwd: &str, target: &str, path: &str) -> Result<()> {
    if target.is_empty() || target.len() >= abi::MAX_PATH {
        return Err(if target.is_empty() { Errno::NoEnt } else { Errno::NameTooLong });
    }
    let (dir, name) = resolve_parent_for_write(cred, cwd, path)?;
    dir.symlink(&name, target, cred).map(|_| ())
}

pub fn readlink(cred: Cred, cwd: &str, path: &str) -> Result<String> {
    let node = resolve_nofollow(cred, cwd, path)?;
    if node.kind() != FileKind::Symlink {
        return Err(Errno::Inval);
    }
    node.read_link()
}

/// Add the hard link `new` to the existing non-directory `existing`.
pub fn link(cred: Cred, cwd: &str, existing: &str, new: &str) -> Result<()> {
    let node = resolve_nofollow(cred, cwd, existing)?;
    if node.kind() == FileKind::Dir {
        return Err(Errno::Perm);
    }
    let (dir, name) = resolve_parent_for_write(cred, cwd, new)?;
    if dir.volume() != node.volume() {
        return Err(Errno::XDev);
    }
    dir.link(&name, node)
}

pub fn mkdir(cred: Cred, cwd: &str, path: &str) -> Result<()> {
    let (dir, name) = resolve_parent_for_write(cred, cwd, path)?;
    dir.create(&name, FileKind::Dir, cred).map(|_| ())
}

pub fn unlink(cred: Cred, cwd: &str, path: &str) -> Result<()> {
    let (dir, name) = resolve_parent_for_write(cred, cwd, path)?;
    check_sticky(cred, &*dir, &name)?;
    dir.unlink(&name)
}

/// In a sticky directory (`/tmp`) write permission is not enough to remove or rename somebody
/// else's entry.
fn check_sticky(cred: Cred, dir: &dyn Inode, name: &str) -> Result<()> {
    if dir.mode() & perm::STICKY == 0 || cred.is_root() {
        return Ok(());
    }
    let node = dir.lookup(name)?;
    if perm::may_delete(cred, dir.mode(), dir.uid(), node.uid()) { Ok(()) } else { Err(Errno::Perm) }
}

pub fn rename(cred: Cred, cwd: &str, from: &str, to: &str) -> Result<()> {
    let from_c = norm(cwd, from)?;
    let to_c = norm(cwd, to)?;
    if from_c.is_empty() || to_c.is_empty() || mount_at(&from_c).is_some() {
        return Err(Errno::Busy);
    }
    if to_c.len() > from_c.len() && to_c[..from_c.len()] == from_c[..] {
        return Err(Errno::Inval); // moving a directory into itself
    }
    let (src_dir, src_name) = resolve_parent_for_write(cred, cwd, from)?;
    let (dst_dir, dst_name) = resolve_parent_for_write(cred, cwd, to)?;
    if src_dir.volume() != dst_dir.volume() {
        return Err(Errno::XDev);
    }
    src_dir.lookup(&src_name)?; // must exist
    if from_c == to_c {
        return Ok(());
    }
    check_sticky(cred, &*src_dir, &src_name)?;
    match check_sticky(cred, &*dst_dir, &dst_name) {
        Err(Errno::NoEnt) => {} // nothing is replaced
        r => r?,
    }
    src_dir.rename_entry(&src_name, &dst_dir, &dst_name)
}

/// Change permission bits: only the owner (or root) may.
pub fn chmod(cred: Cred, cwd: &str, path: &str, mode: u32) -> Result<()> {
    let node = resolve(cred, cwd, path)?;
    if !cred.is_root() && cred.uid != node.uid() {
        return Err(Errno::Perm);
    }
    node.set_attr(Some(mode & 0o7777), None, None)
}

/// Change owner and/or group (`abi::ID_UNCHANGED` leaves a field alone). Root only.
pub fn chown(cred: Cred, cwd: &str, path: &str, uid: u32, gid: u32) -> Result<()> {
    let node = resolve(cred, cwd, path)?;
    if !cred.is_root() {
        return Err(Errno::Perm);
    }
    let keep = |v: u32| (v != abi::ID_UNCHANGED).then_some(v);
    node.set_attr(None, keep(uid), keep(gid))
}

fn check_chmod(cred: Cred, node: &dyn Inode) -> Result<()> {
    if !cred.is_root() && cred.uid != node.uid() { Err(Errno::Perm) } else { Ok(()) }
}

pub fn fchmod(cred: Cred, file: &Arc<dyn FileOps>, mode: u32) -> Result<()> {
    let node = file.inode().ok_or(Errno::Inval)?;
    check_chmod(cred, &*node)?;
    node.set_attr(Some(mode & 0o7777), None, None)
}

pub fn fchown(cred: Cred, file: &Arc<dyn FileOps>, uid: u32, gid: u32) -> Result<()> {
    let node = file.inode().ok_or(Errno::Inval)?;
    if !cred.is_root() {
        return Err(Errno::Perm);
    }
    let keep = |v: u32| (v != abi::ID_UNCHANGED).then_some(v);
    node.set_attr(None, keep(uid), keep(gid))
}

/// `ftruncate`: the file must be a regular file opened for writing.
pub fn ftruncate(file: &Arc<dyn FileOps>, size: u64) -> Result<()> {
    let node = file.inode().ok_or(Errno::Inval)?;
    if file.status_flags() & open::WRITE == 0 {
        return Err(Errno::BadF);
    }
    if node.kind() != FileKind::File {
        return Err(Errno::Inval);
    }
    crate::pagecache::before_read(&node);
    node.truncate(size)?;
    crate::pagecache::note_truncate(&node, size);
    Ok(())
}

/// Resolve the `TIME_OMIT`/`TIME_NOW` conventions of `utimes`/`futimes`.
fn time_arg(v: u64) -> Option<u64> {
    match v {
        abi::TIME_OMIT => None,
        abi::TIME_NOW => Some(now_ns()),
        t => Some(t),
    }
}

fn set_times_checked(cred: Cred, node: &dyn Inode, atime: u64, mtime: u64) -> Result<()> {
    // Setting explicit times needs ownership; "now" only needs write permission (as in Unix).
    let explicit = (atime != abi::TIME_OMIT && atime != abi::TIME_NOW) || (mtime != abi::TIME_OMIT && mtime != abi::TIME_NOW);
    if explicit {
        check_chmod(cred, node)?;
    } else if !cred.is_root() && cred.uid != node.uid() {
        check_access(cred, node, perm::W)?;
    }
    node.set_times(time_arg(atime), time_arg(mtime))
}

pub fn utimes(cred: Cred, cwd: &str, path: &str, atime: u64, mtime: u64, flags: u64) -> Result<()> {
    let node = if flags & abi::utimes::NOFOLLOW != 0 { resolve_nofollow(cred, cwd, path)? } else { resolve(cred, cwd, path)? };
    set_times_checked(cred, &*node, atime, mtime)
}

pub fn futimes(cred: Cred, file: &Arc<dyn FileOps>, atime: u64, mtime: u64) -> Result<()> {
    let node = file.inode().ok_or(Errno::Inval)?;
    set_times_checked(cred, &*node, atime, mtime)
}

/// Write all cached filesystem data back to its device.
pub fn sync_all() -> Result<()> {
    crate::pagecache::sync_all();
    let _ = rawdisk::flush_all();
    let fss: Vec<Arc<dyn FileSystem>> = MOUNTS.lock().iter().map(|m| m.fs.clone()).collect();
    let mut result = Ok(());
    for fs in fss {
        if let Err(e) = fs.sync() {
            result = Err(e);
        }
    }
    result
}

/// Read a whole file; `want` is the permission needed (`perm::R` for reading, `perm::X` to load
/// an executable).
/// Open a regular file for executing (permission-checked) without reading it.
/// Open a program for `exec`/`spawn`: the file and its canonical absolute path.
pub fn open_exec(cred: Cred, cwd: &str, path: &str) -> Result<(Arc<dyn Inode>, String)> {
    let (inode, comps) = walk_path(cred, &norm(cwd, path)?, true)?;
    if inode.kind() != FileKind::File {
        return Err(if inode.kind() == FileKind::Dir { Errno::IsDir } else { Errno::Acces });
    }
    check_access(cred, &*inode, abi::perm::X)?;
    Ok((inode, vfspath::join(&comps)))
}

pub fn read_file(cred: Cred, cwd: &str, path: &str, want: u32) -> Result<Vec<u8>> {
    let inode = resolve(cred, cwd, path)?;
    if inode.kind() != FileKind::File {
        return Err(if inode.kind() == FileKind::Dir { Errno::IsDir } else { Errno::Acces });
    }
    check_access(cred, &*inode, want)?;
    let mut data = alloc::vec![0u8; inode.size() as usize];
    let mut done = 0;
    while done < data.len() {
        let n = inode.read_at(done as u64, &mut data[done..])?;
        if n == 0 {
            data.truncate(done);
            break;
        }
        done += n;
    }
    Ok(data)
}

// ---------------------------------------------------------------------------------------------
// Handle table
// ---------------------------------------------------------------------------------------------

pub const MAX_HANDLES: usize = 1024;

#[derive(Default)]
pub struct HandleTable {
    slots: Vec<Option<(Arc<dyn FileOps>, u32)>>,
}

impl HandleTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alloc(&mut self, f: Arc<dyn FileOps>) -> Result<u32> {
        self.alloc_from(0, f)
    }

    /// Install at the lowest free handle >= `min` (fresh handles have no flags).
    pub fn alloc_from(&mut self, min: u32, f: Arc<dyn FileOps>) -> Result<u32> {
        let min = min as usize;
        if let Some(i) = (min..self.slots.len()).find(|&i| self.slots[i].is_none()) {
            self.slots[i] = Some((f, 0));
            return Ok(i as u32);
        }
        let i = self.slots.len().max(min);
        if i >= MAX_HANDLES {
            return Err(Errno::MFile);
        }
        self.slots.resize(i + 1, None);
        self.slots[i] = Some((f, 0));
        Ok(i as u32)
    }

    /// Install `f` as handle `h`. Returns what was there, for the caller to drop outside the
    /// table's lock (dropping the last reference to a file may block).
    pub fn set(&mut self, h: u32, f: Arc<dyn FileOps>) -> Result<Option<Arc<dyn FileOps>>> {
        let h = h as usize;
        if h >= MAX_HANDLES {
            return Err(Errno::BadF);
        }
        if self.slots.len() <= h {
            self.slots.resize(h + 1, None);
        }
        Ok(self.slots[h].replace((f, 0)).map(|s| s.0))
    }

    pub fn get(&self, h: u32) -> Result<Arc<dyn FileOps>> {
        self.slots.get(h as usize).and_then(|s| s.as_ref().map(|s| s.0.clone())).ok_or(Errno::BadF)
    }

    /// Per-handle flags (`abi::fcntl::CLOEXEC`).
    pub fn flags(&self, h: u32) -> Result<u32> {
        self.slots.get(h as usize).and_then(|s| s.as_ref().map(|s| s.1)).ok_or(Errno::BadF)
    }

    pub fn set_flags(&mut self, h: u32, flags: u32) -> Result<()> {
        match self.slots.get_mut(h as usize) {
            Some(Some(s)) => {
                s.1 = flags;
                Ok(())
            }
            _ => Err(Errno::BadF),
        }
    }

    /// A copy for a forked child: same open files (shared offsets), same flags.
    pub fn fork_clone(&self) -> Self {
        Self { slots: self.slots.clone() }
    }

    /// Close every handle marked `CLOEXEC` (`exec`).
    pub fn close_on_exec(&mut self) -> Vec<Arc<dyn FileOps>> {
        let mut closed = Vec::new();
        for s in self.slots.iter_mut() {
            if s.as_ref().is_some_and(|s| s.1 & abi::fcntl::CLOEXEC as u32 != 0) {
                closed.extend(s.take().map(|s| s.0));
            }
        }
        closed
    }

    /// Every open handle without `CLOEXEC`, as (number, file): what `spawn2(INHERIT)` passes on.
    pub fn inheritable(&self) -> Vec<(u32, Arc<dyn FileOps>)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().filter(|s| s.1 & abi::fcntl::CLOEXEC as u32 == 0).map(|s| (i as u32, s.0.clone())))
            .collect()
    }

    /// Remove handle `h` and give back its file; drop it outside the table's lock.
    pub fn close(&mut self, h: u32) -> Result<Arc<dyn FileOps>> {
        match self.slots.get_mut(h as usize).and_then(Option::take) {
            Some(s) => Ok(s.0),
            None => Err(Errno::BadF),
        }
    }

    /// Copy of the table (for inheritance by selected handles the caller picks).
    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

// ---------------------------------------------------------------------------------------------

/// Mount the root filesystem and the virtual filesystems on it (ADR 0012).
///
/// The root is the RFS volume of a `rustos-root` partition (`gpt::TYPE_RUSTOS_ROOT`): the one on
/// the disk the kernel was booted from, else the first disk that has one (a plain RFS image on a
/// virtio disk counts too: the emulator's development disk). It is mounted at `/` and holds the
/// whole system (`/bin`, `/lib`, `/etc`, `/boot`, `/usr`, `/home`, ...). `/dev`, `/sys` and a
/// fresh tmpfs at `/tmp` are mounted on top. Every other disk is offered raw as `/dev/diskN`
/// (root only), for the installer. A second tmpfs at `/run` holds what is only true until the
/// next boot (ADR 0020).
///
/// Without a usable root volume (none found, no `/bin/init` on it, or the `root=ram` flag) the
/// system runs from RAM: the root is a tmpfs filled from the initramfs, and a root volume that
/// was found anyway is mounted at `/mnt` so it can be repaired.
pub fn init(disks: alloc::vec::Vec<crate::storage::AnyDisk>) {
    tty::start();
    use blockcache::BlockDevice as _;
    struct Cand {
        name: String,
        dev: crate::storage::AnyDisk,
        range: Option<(u64, u64)>,
        /// Where on this disk the partition the kernel was booted from is.
        boot_part: Option<(u64, u64)>,
    }
    let boot_guid = crate::boot::boot_partition_guid();
    let mut cands: Vec<Cand> = disks
        .into_iter()
        .enumerate()
        .map(|(i, mut dev)| {
            let range = root_partition(&mut dev);
            let boot_part = boot_guid.and_then(|g| find_partition(&mut dev, &g));
            Cand { name: alloc::format!("disk{i}"), dev, range, boot_part }
        })
        .collect();
    let chosen = cands.iter().position(|c| c.boot_part.is_some() && c.range.is_some()).or_else(|| cands.iter().position(|c| c.range.is_some()));
    for c in cands.iter().filter(|c| c.boot_part.is_some()) {
        info!("vfs: booted from {} ({})", c.name, c.dev.kind());
    }
    let ram_wanted = crate::boot::has_flag("root=ram");
    // The root volume (or, when it cannot be the root, the volume to show at /mnt).
    let mut root_fs: Option<Arc<rfsfs::RfsFs>> = None;
    let mut spare: Option<Arc<rfsfs::RfsFs>> = None;
    let mut raw_nodes: Vec<(String, Arc<dyn Inode>)> = Vec::new();
    for (idx, Cand { name, dev, range, boot_part }) in cands.drain(..).enumerate() {
        let (bus, model, bytes) = (dev.kind(), dev.describe(), dev.block_count() * 4096);
        let row = |reserved| crate::storage::DiskInfo { name: name.clone(), bus, model: model.clone(), bytes, reserved };
        if chosen == Some(idx) {
            let (start, len) = range.unwrap();
            let dev = crate::storage::SharedDisk::new(dev);
            if let Some(esp) = boot_part.and_then(|(first, count)| blockcache::Partition::new(dev.clone(), first, count)) {
                let node = rawdisk::RawDisk::new(esp);
                rawdisk::register(&node);
                raw_nodes.push(("esp".into(), node));
            }
            match rfsfs::RfsFs::mount(blockcache::Partition::new(dev, start, len).expect("range checked")) {
                Ok(fs) => {
                    let has_init = fs.root().lookup("bin").and_then(|b| b.lookup("init")).is_ok();
                    if ram_wanted || !has_init {
                        if !has_init {
                            warn!("vfs: the root volume on {bus} has no /bin/init; running from RAM, the volume is at /mnt");
                        }
                        spare = Some(fs);
                        crate::storage::register_info(row(Some("in-use(mnt)")));
                    } else {
                        root_fs = Some(fs);
                        crate::storage::register_info(row(Some("in-use(root)")));
                    }
                }
                Err(e) => warn!("vfs: the root partition on {bus} is not a valid rfs volume ({e:?}); running from RAM"),
            }
        } else {
            let info = row(None);
            let node = rawdisk::RawDisk::new(dev);
            rawdisk::register(&node);
            raw_nodes.push((name, node));
            crate::storage::register_info(info);
        }
    }
    let on_disk = root_fs.is_some();
    match root_fs {
        Some(fs) => mount("/", fs).expect("mount /"),
        None => ram_root(),
    }
    let top = resolve_components(Cred::ROOT, &[]).expect("root");
    let mut points: Vec<&str> = alloc::vec!["dev", "sys", "tmp", "run"];
    if spare.is_some() {
        points.push("mnt");
    }
    for d in points {
        if top.lookup(d).is_err() {
            info!("vfs: creating the mount point /{d}");
            if let Err(e) = top.create(d, FileKind::Dir, Cred::ROOT) {
                panic!("vfs: cannot create /{d} on the root filesystem: {e:?}");
            }
        }
    }
    mount("/sys", sysfs::SysFs::new()).expect("mount /sys");
    let tmp = tmpfs::TmpFs::new();
    tmp.root().set_attr(Some(0o1777), None, None).unwrap(); // world-writable, sticky scratch space
    mount("/tmp", tmp).expect("mount /tmp");
    mount("/run", tmpfs::TmpFs::new()).expect("mount /run"); // state of running services; root's
    mount("/dev", devfs::DevFs::new(raw_nodes)).expect("mount /dev");
    if let Some(fs) = spare {
        mount("/mnt", fs).expect("mount /mnt");
    }
    if on_disk {
        info!("vfs: root filesystem on disk; /dev, /sys, /tmp, /run mounted");
    } else {
        info!("vfs: running from RAM (root tmpfs from the initramfs); /dev, /sys, /tmp, /run mounted");
    }
}

/// Is the root mounted from a disk (rather than a tmpfs from the initramfs)?
pub fn root_on_disk() -> bool {
    resolve_components(Cred::ROOT, &[]).is_ok_and(|r| r.volume() != 1)
}

/// The root as a tmpfs filled from the initramfs (no root disk, `root=ram`).
fn ram_root() {
    let root = tmpfs::TmpFs::new();
    mount("/", root.clone()).expect("mount /");
    let r = root.root();
    for e in crate::initramfs::entries() {
        if e.path.is_empty() {
            continue;
        }
        let comps = vfspath::normalize("/", e.path).expect("bad initramfs path");
        let (name, parents) = comps.split_last().unwrap();
        let mut dir = r.clone();
        for p in parents {
            dir = match dir.lookup(p) {
                Ok(d) => d,
                Err(_) => dir.create(p, FileKind::Dir, Cred::ROOT).expect("initramfs mkdir"),
            };
        }
        let node = match e.kind {
            ustar::Kind::Dir => match dir.lookup(name) {
                Ok(d) => d,
                Err(_) => dir.create(name, FileKind::Dir, Cred::ROOT).expect("initramfs mkdir"),
            },
            ustar::Kind::File => {
                let f = dir.create(name, FileKind::File, Cred::ROOT).expect("initramfs create");
                if let Err(err) = f.write_at(0, e.data) {
                    panic!("initramfs: no memory for {} ({} bytes): {err:?}", e.path, e.data.len());
                }
                f
            }
            ustar::Kind::Symlink => {
                let target = core::str::from_utf8(e.data).unwrap_or("");
                if dir.symlink(name, target, Cred::ROOT).is_err() {
                    warn!("initramfs: cannot create the link {}", e.path);
                }
                continue;
            }
            ustar::Kind::Other => continue,
        };
        // Keep the archive's permission bits (everything is owned by root).
        let _ = node.set_attr(Some(e.mode & 0o7777), None, None);
    }
}

/// `(first block, block count)` of the partition with this unique GUID, if it is on `dev` and
/// 4 KiB aligned.
fn find_partition(dev: &mut crate::storage::AnyDisk, guid: &[u8; 16]) -> Option<(u64, u64)> {
    use blockcache::{BLOCK_SIZE, BlockDevice};
    let blocks = (gpt::PRIMARY_SECTORS * gpt::SECTOR).div_ceil(BLOCK_SIZE);
    let mut raw = alloc::vec![0u8; blocks * BLOCK_SIZE];
    for i in 0..blocks {
        let mut b = [0u8; BLOCK_SIZE];
        dev.read_block(i as u64, &mut b).ok()?;
        raw[i * BLOCK_SIZE..(i + 1) * BLOCK_SIZE].copy_from_slice(&b);
    }
    let p = gpt::parse(&raw).ok()?.into_iter().find(|p| &p.unique_guid == guid)?;
    let per_block = (BLOCK_SIZE / gpt::SECTOR) as u64;
    (p.first_lba % per_block == 0 && p.sectors() % per_block == 0).then(|| (p.first_lba / per_block, p.sectors() / per_block))
}

/// Find the root volume of `dev`: `(first block, block count)`. A disk with a GPT must have a
/// partition of type `gpt::TYPE_RUSTOS_ROOT` (installed disks and sticks, where the same disk
/// also carries the EFI system partition). Only the emulated virtio disk may be used whole (the
/// plain RFS image `cargo xtask run`/`test` attach).
fn root_partition(dev: &mut crate::storage::AnyDisk) -> Option<(u64, u64)> {
    use blockcache::{BLOCK_SIZE, BlockDevice};
    let blocks = (gpt::PRIMARY_SECTORS * gpt::SECTOR).div_ceil(BLOCK_SIZE);
    let mut raw = alloc::vec![0u8; blocks * BLOCK_SIZE];
    let readable = (0..blocks).all(|i| {
        let mut b = [0u8; BLOCK_SIZE];
        let ok = dev.read_block(i as u64, &mut b).is_ok();
        raw[i * BLOCK_SIZE..(i + 1) * BLOCK_SIZE].copy_from_slice(&b);
        ok
    });
    if !readable {
        warn!("vfs: cannot read the start of a {} disk", dev.kind());
        return None;
    }
    let entries = match gpt::parse(&raw) {
        Ok(e) => e,
        Err(gpt::Error::NoSignature) if matches!(dev, crate::storage::AnyDisk::Virtio(_)) => return Some((0, dev.block_count())),
        Err(gpt::Error::NoSignature) => return None,
        Err(e) => {
            warn!("vfs: damaged partition table ({e:?})");
            return None;
        }
    };
    for e in &entries {
        info!("gpt: partition {:?} lba {}..={} ({} MiB)", e.name, e.first_lba, e.last_lba, e.sectors() / 2048);
    }
    let Some(p) = gpt::find_type(&entries, &gpt::TYPE_RUSTOS_ROOT) else {
        if gpt::find_type(&entries, &gpt::TYPE_RUSTOS_DATA_OLD).is_some() {
            warn!("vfs: this {} disk has an old rustos-data partition (the /data layout before ADR 0012); it is not used, reinstall it", dev.kind());
        } else {
            debug!("vfs: no rustos-root partition on this {} disk", dev.kind());
        }
        return None;
    };
    let per_block = (BLOCK_SIZE / gpt::SECTOR) as u64;
    if p.first_lba % per_block != 0 || p.sectors() % per_block != 0 {
        warn!("vfs: the rustos-root partition is not 4 KiB aligned");
        return None;
    }
    let (start, len) = (p.first_lba / per_block, p.sectors() / per_block);
    if start + len > dev.block_count() {
        warn!("vfs: the rustos-root partition extends past the end of the disk");
        return None;
    }
    Some((start, len))
}
