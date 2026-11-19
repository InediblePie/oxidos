//! `std::os::unix::process` for rustos: the extension traits cargo-style code names.

use crate::process::{Command, ExitStatus};

#[stable(feature = "rust1", since = "1.0.0")]
pub trait CommandExt {
    /// Not supported (no `fork`/`exec` split in `Command`): returns the same as `spawn` failing.
    #[stable(feature = "rust1", since = "1.0.0")]
    fn exec(&mut self) -> crate::io::Error;
    #[stable(feature = "rust1", since = "1.0.0")]
    fn arg0<S: AsRef<crate::ffi::OsStr>>(&mut self, arg: S) -> &mut Command;
    #[stable(feature = "rust1", since = "1.0.0")]
    fn process_group(&mut self, pgroup: i32) -> &mut Command;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl CommandExt for Command {
    fn exec(&mut self) -> crate::io::Error {
        match self.status() {
            Ok(st) => crate::process::exit(st.code().unwrap_or(1)),
            Err(e) => e,
        }
    }
    fn arg0<S: AsRef<crate::ffi::OsStr>>(&mut self, _arg: S) -> &mut Command {
        self
    }
    fn process_group(&mut self, _pgroup: i32) -> &mut Command {
        self
    }
}

#[stable(feature = "rust1", since = "1.0.0")]
pub trait ExitStatusExt {
    #[stable(feature = "rust1", since = "1.0.0")]
    fn from_raw(raw: i32) -> Self;
    #[stable(feature = "rust1", since = "1.0.0")]
    fn signal(&self) -> Option<i32>;
    #[stable(feature = "rust1", since = "1.0.0")]
    fn into_raw(self) -> i32;
}

#[stable(feature = "rust1", since = "1.0.0")]
impl ExitStatusExt for ExitStatus {
    fn from_raw(raw: i32) -> Self {
        crate::sys::FromInner::from_inner(crate::sys::process::ExitStatus::from_raw(raw))
    }
    fn signal(&self) -> Option<i32> {
        let raw = crate::sys::AsInner::as_inner(self).raw();
        if raw < 0 { Some(-raw) } else if raw > 128 && raw < 160 { Some(raw - 128) } else { None }
    }
    fn into_raw(self) -> i32 {
        crate::sys::AsInner::as_inner(&self).raw()
    }
}
