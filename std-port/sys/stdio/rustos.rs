use crate::io::{self, IoSlice, IoSliceMut};
use crate::sys::pal::call;

pub struct Stdin;
pub struct Stdout;
pub struct Stderr;

impl Stdin {
    pub const fn new() -> Stdin {
        Stdin
    }
}

impl io::Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        call::read(0, buf)
    }

    fn read_vectored(&mut self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        match bufs.iter_mut().find(|b| !b.is_empty()) {
            Some(b) => call::read(0, b),
            None => Ok(0),
        }
    }
}

macro_rules! writer {
    ($t:ident, $fd:expr) => {
        impl $t {
            pub const fn new() -> $t {
                $t
            }
        }
        impl io::Write for $t {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                call::write($fd, buf)
            }
            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                match bufs.iter().find(|b| !b.is_empty()) {
                    Some(b) => call::write($fd, b),
                    None => Ok(0),
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
    };
}
writer!(Stdout, 1);
writer!(Stderr, 2);

pub const STDIN_BUF_SIZE: usize = 8192;

pub fn is_ebadf(err: &io::Error) -> bool {
    err.raw_os_error() == Some(crate::sys::pal::abi::Errno::BadF as i32)
}

pub fn panic_output() -> Option<impl io::Write> {
    Some(Stderr::new())
}
