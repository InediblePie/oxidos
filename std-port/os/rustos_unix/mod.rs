//! A thin `std::os::unix` for rustos, so the crates that `cfg(unix)`-gate on `std::os::unix::*`
//! (rustc, cargo and their dependencies) build. Only what they need exists; rustos is not
//! `cfg(unix)`.

#[stable(feature = "rust1", since = "1.0.0")]
pub mod ffi;
#[stable(feature = "rust1", since = "1.0.0")]
pub mod fs;
#[stable(feature = "rust1", since = "1.0.0")]
pub mod io;
#[stable(feature = "rust1", since = "1.0.0")]
pub mod process;
/// `std::os::fd` lives at this level on Unix; the same items here.
#[stable(feature = "rust1", since = "1.0.0")]
pub mod fd {
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::io::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
}

#[stable(feature = "rust1", since = "1.0.0")]
pub mod prelude {
    #[doc(no_inline)]
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::ffi::{OsStrExt, OsStringExt};
    #[doc(no_inline)]
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::fs::{DirEntryExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    #[doc(no_inline)]
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::io::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
    #[doc(no_inline)]
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::process::{CommandExt, ExitStatusExt};
}
