//! rustos extensions to `std::fs`.
#![stable(feature = "rustos_ext", since = "1.100.0")]

use crate::fs::Metadata;
use crate::sys::AsInner;

/// Kernel-level file metadata that has no portable `std` equivalent.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub trait MetadataExt {
    /// Permission bits (`0o...`), as reported by the VFS.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn mode(&self) -> u32;
    /// Raw `abi::FileKind` value (1 file, 2 dir, 3 char device, 4 pipe, 5 terminal).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn kind(&self) -> u32;
    /// Inode number.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn inode(&self) -> u64;
    /// Owning user id.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn uid(&self) -> u32;
    /// Owning group id.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn gid(&self) -> u32;
    /// Number of directory entries referring to the file.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn nlink(&self) -> u32;
    /// Time of the last change to the file's data or metadata, nanoseconds since the Unix epoch
    /// (0 if the filesystem does not record it).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn ctime_ns(&self) -> u64;
    /// The filesystem the file is on (like Unix `st_dev`): two files are on the same
    /// filesystem exactly when their `dev()` is equal.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    fn dev(&self) -> u64;
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl MetadataExt for Metadata {
    fn mode(&self) -> u32 {
        self.as_inner().mode()
    }
    fn kind(&self) -> u32 {
        self.as_inner().kind()
    }
    fn inode(&self) -> u64 {
        self.as_inner().inode()
    }
    fn uid(&self) -> u32 {
        self.as_inner().uid()
    }
    fn gid(&self) -> u32 {
        self.as_inner().gid()
    }
    fn nlink(&self) -> u32 {
        self.as_inner().nlink()
    }
    fn ctime_ns(&self) -> u64 {
        self.as_inner().changed_ns()
    }
    fn dev(&self) -> u64 {
        self.as_inner().volume()
    }
}

/// Space accounting of a filesystem (`statfs`).
#[stable(feature = "rustos_ext", since = "1.100.0")]
#[derive(Debug, Clone, Copy)]
pub struct FsStats {
    pub block_size: u32,
    pub blocks: u64,
    pub free_blocks: u64,
    pub files: u64,
    pub free_files: u64,
}

/// Space and inode usage of the filesystem that holds `path`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn statfs<P: AsRef<crate::path::Path>>(path: P) -> crate::io::Result<FsStats> {
    let b = path.as_ref().as_os_str().as_encoded_bytes();
    let mut st = crate::sys::abi::StatFs::default();
    crate::sys::call::raw(crate::sys::abi::sys::STATFS, [b.as_ptr() as u64, b.len() as u64, &mut st as *mut _ as u64, 0, 0, 0])?;
    Ok(FsStats { block_size: st.block_size, blocks: st.blocks, free_blocks: st.free_blocks, files: st.files, free_files: st.free_files })
}

/// A [`Permissions`](crate::fs::Permissions) value with exactly these mode bits (for
/// `File::set_permissions` / `fs::set_permissions`).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn permissions(mode: u32) -> crate::fs::Permissions {
    crate::sys::FromInner::from_inner(crate::sys::fs::FilePermissions::from_mode(mode))
}

/// Change the permission bits of `path` (owner or root only).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn chmod<P: AsRef<crate::path::Path>>(path: P, mode: u32) -> crate::io::Result<()> {
    let b = path.as_ref().as_os_str().as_encoded_bytes();
    crate::sys::call::raw(crate::sys::abi::sys::CHMOD, [b.as_ptr() as u64, b.len() as u64, mode as u64, 0, 0, 0]).map(|_| ())
}

/// Change the owner and/or group of `path` (root only). `None` leaves a field unchanged.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn chown<P: AsRef<crate::path::Path>>(path: P, uid: Option<u32>, gid: Option<u32>) -> crate::io::Result<()> {
    let b = path.as_ref().as_os_str().as_encoded_bytes();
    let keep = crate::sys::abi::ID_UNCHANGED as u64;
    crate::sys::call::raw(
        crate::sys::abi::sys::CHOWN,
        [b.as_ptr() as u64, b.len() as u64, uid.map_or(keep, |v| v as u64), gid.map_or(keep, |v| v as u64), 0, 0],
    )
    .map(|_| ())
}

/// Write all cached filesystem data back to disk.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn sync() -> crate::io::Result<()> {
    crate::sys::call::raw(crate::sys::abi::sys::SYNC, [0; 6]).map(|_| ())
}

/// Create a symbolic link `link` whose target text is `original`.
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn symlink<P: AsRef<crate::path::Path>, Q: AsRef<crate::path::Path>>(original: P, link: Q) -> crate::io::Result<()> {
    crate::sys::fs::symlink(original.as_ref(), link.as_ref())
}

/// Flush one open file to stable storage (same as `File::sync_all`).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub fn fsync(f: &crate::fs::File) -> crate::io::Result<()> {
    f.sync_all()
}
