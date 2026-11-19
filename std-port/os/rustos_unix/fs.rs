//! `std::os::unix::fs` for rustos: the Unix-style metadata/permission/open-option extension
//! traits, built on `std::os::rustos::fs`.

use crate::fs::{DirEntry, File, FileType, Metadata, OpenOptions, Permissions};
use crate::io;
use crate::os::rustos::fs::MetadataExt as RustosMetadataExt;
use crate::path::Path;
use crate::sys::AsInner;
use crate::time::UNIX_EPOCH;

fn split(t: io::Result<crate::time::SystemTime>, ns: u64) -> (i64, i64) {
    // The kernel stores nanoseconds since the epoch; `SystemTime` is only a carrier here.
    let _ = t;
    ((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64)
}

fn ns_of(t: io::Result<crate::time::SystemTime>) -> u64 {
    match t {
        Ok(t) => t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64),
        Err(_) => 0,
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait MetadataExt {
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn dev(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn ino(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn mode(&self) -> u32;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn nlink(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn uid(&self) -> u32;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn gid(&self) -> u32;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn rdev(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn size(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn atime(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn atime_nsec(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn mtime(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn mtime_nsec(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn ctime(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn ctime_nsec(&self) -> i64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn blksize(&self) -> u64;
    #[stable(feature = "metadata_ext", since = "1.1.0")]
    fn blocks(&self) -> u64;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl MetadataExt for Metadata {
    fn dev(&self) -> u64 {
        0
    }
    fn ino(&self) -> u64 {
        RustosMetadataExt::inode(self)
    }
    fn mode(&self) -> u32 {
        // File-type bits (S_IFMT) plus permissions, as Unix code expects.
        let t = match RustosMetadataExt::kind(self) {
            1 => 0o100000,
            2 => 0o040000,
            3 => 0o020000,
            4 => 0o010000,
            5 => 0o020000,
            6 => 0o120000,
            _ => 0,
        };
        t | RustosMetadataExt::mode(self)
    }
    fn nlink(&self) -> u64 {
        RustosMetadataExt::nlink(self) as u64
    }
    fn uid(&self) -> u32 {
        RustosMetadataExt::uid(self)
    }
    fn gid(&self) -> u32 {
        RustosMetadataExt::gid(self)
    }
    fn rdev(&self) -> u64 {
        0
    }
    fn size(&self) -> u64 {
        self.len()
    }
    fn atime(&self) -> i64 {
        split(self.accessed(), ns_of(self.accessed())).0
    }
    fn atime_nsec(&self) -> i64 {
        split(self.accessed(), ns_of(self.accessed())).1
    }
    fn mtime(&self) -> i64 {
        split(self.modified(), ns_of(self.modified())).0
    }
    fn mtime_nsec(&self) -> i64 {
        split(self.modified(), ns_of(self.modified())).1
    }
    fn ctime(&self) -> i64 {
        (RustosMetadataExt::ctime_ns(self) / 1_000_000_000) as i64
    }
    fn ctime_nsec(&self) -> i64 {
        (RustosMetadataExt::ctime_ns(self) % 1_000_000_000) as i64
    }
    fn blksize(&self) -> u64 {
        4096
    }
    fn blocks(&self) -> u64 {
        (self.len() + 511) / 512
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait PermissionsExt {
    #[stable(feature = "fs_ext", since = "1.1.0")]
    fn mode(&self) -> u32;
    #[stable(feature = "fs_ext", since = "1.1.0")]
    fn set_mode(&mut self, mode: u32);
    #[stable(feature = "fs_ext", since = "1.1.0")]
    fn from_mode(mode: u32) -> Self;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl PermissionsExt for Permissions {
    fn mode(&self) -> u32 {
        self.as_inner().mode()
    }
    fn set_mode(&mut self, mode: u32) {
        *self = crate::os::rustos::fs::permissions(mode);
    }
    fn from_mode(mode: u32) -> Self {
        crate::os::rustos::fs::permissions(mode)
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait FileTypeExt {
    #[stable(feature = "file_type_ext", since = "1.5.0")]
    fn is_block_device(&self) -> bool;
    #[stable(feature = "file_type_ext", since = "1.5.0")]
    fn is_char_device(&self) -> bool;
    #[stable(feature = "file_type_ext", since = "1.5.0")]
    fn is_fifo(&self) -> bool;
    #[stable(feature = "file_type_ext", since = "1.5.0")]
    fn is_socket(&self) -> bool;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl FileTypeExt for FileType {
    fn is_block_device(&self) -> bool {
        false
    }
    fn is_char_device(&self) -> bool {
        self.as_inner().kind() == 3
    }
    fn is_fifo(&self) -> bool {
        self.as_inner().kind() == 4
    }
    fn is_socket(&self) -> bool {
        false
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait OpenOptionsExt {
    #[stable(feature = "fs_ext", since = "1.1.0")]
    fn mode(&mut self, mode: u32) -> &mut Self;
    #[stable(feature = "open_options_ext", since = "1.10.0")]
    fn custom_flags(&mut self, flags: i32) -> &mut Self;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl OpenOptionsExt for OpenOptions {
    // The creation mode and extra `open(2)` flags have no equivalent: files are created 0644
    // (the caller can `chmod` afterwards).
    fn mode(&mut self, _mode: u32) -> &mut Self {
        self
    }
    fn custom_flags(&mut self, _flags: i32) -> &mut Self {
        self
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait DirEntryExt {
    #[stable(feature = "dir_entry_ext", since = "1.1.0")]
    fn ino(&self) -> u64;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl DirEntryExt for DirEntry {
    fn ino(&self) -> u64 {
        0
    }
}

/// Create a symbolic link `link` whose target text is `original`.
#[stable(feature = "symlink", since = "1.1.0")]
pub fn symlink<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> io::Result<()> {
    crate::os::rustos::fs::symlink(original, link)
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait FileExt {
    #[stable(feature = "file_offset", since = "1.15.0")]
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    #[stable(feature = "file_offset", since = "1.15.0")]
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize>;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl FileExt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        use crate::io::{Read, Seek, SeekFrom};
        // No `pread`: seek, read, seek back (the offset is shared, so not atomic).
        let mut f = self;
        let old = f.stream_position()?;
        f.seek(SeekFrom::Start(offset))?;
        let r = f.read(buf);
        f.seek(SeekFrom::Start(old))?;
        r
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        use crate::io::{Seek, SeekFrom, Write};
        let mut f = self;
        let old = f.stream_position()?;
        f.seek(SeekFrom::Start(offset))?;
        let r = f.write(buf);
        f.seek(SeekFrom::Start(old))?;
        r
    }
}
