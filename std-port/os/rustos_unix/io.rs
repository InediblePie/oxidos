//! `std::os::unix::io`: raw descriptors are rustos handle numbers.

#[stable(feature = "rust1", since = "1.0.0")]
pub type RawFd = i32;

#[stable(feature = "rust1", since = "1.0.0")]
pub trait AsRawFd {
    #[stable(feature = "rust1", since = "1.0.0")]
    fn as_raw_fd(&self) -> RawFd;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl<T: crate::os::rustos::io::AsRawHandle> AsRawFd for T {
    fn as_raw_fd(&self) -> RawFd {
        self.as_raw_handle() as RawFd
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait IntoRawFd {
    #[stable(feature = "rust1", since = "1.0.0")]
    fn into_raw_fd(self) -> RawFd;
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait FromRawFd {
    #[stable(feature = "rust1", since = "1.0.0")]
    unsafe fn from_raw_fd(fd: RawFd) -> Self;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl FromRawFd for crate::fs::File {
    unsafe fn from_raw_fd(fd: RawFd) -> Self {
        let h = crate::sys::handle::Handle::from_raw(fd as u32);
        crate::sys::FromInner::from_inner(crate::sys::fs::File::from_handle(h))
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
impl IntoRawFd for crate::fs::File {
    fn into_raw_fd(self) -> RawFd {
        crate::sys::IntoInner::into_inner(self).into_handle().into_raw() as RawFd
    }
}
