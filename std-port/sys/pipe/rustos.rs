use crate::fmt;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::sys::pal::abi::sys;
use crate::sys::pal::call;
use crate::sys::pal::handle::Handle;

pub struct Pipe(Handle);

pub fn pipe() -> io::Result<(Pipe, Pipe)> {
    let mut fds = [0u32; 2];
    call::raw(sys::PIPE, [fds.as_mut_ptr() as u64, 0, 0, 0, 0, 0])?;
    Ok((Pipe(Handle::from_raw(fds[0])), Pipe(Handle::from_raw(fds[1]))))
}

impl Pipe {
    pub fn from_handle(h: Handle) -> Pipe {
        Pipe(h)
    }

    pub fn handle(&self) -> &Handle {
        &self.0
    }

    pub fn into_handle(self) -> Handle {
        self.0
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.duplicate().map(Pipe)
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }

    pub fn read_buf(&self, mut cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        let n = self.0.read(cursor.ensure_init())?;
        // SAFETY: `ensure_init` initialised the whole buffer and `read` filled `n` bytes of it.
        unsafe { cursor.advance(n) };
        Ok(())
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

    pub fn read_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        self.0.read_to_end(buf)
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
}

impl fmt::Debug for Pipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pipe").field("fd", &self.0.raw()).finish()
    }
}
