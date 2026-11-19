//! Owned kernel handle (file, directory, pipe end or device), closed on drop.
use super::call;
use super::abi::sys;
use crate::io;

#[derive(Debug)]
pub struct Handle(u32);

impl Handle {
    pub const fn from_raw(fd: u32) -> Handle {
        Handle(fd)
    }
    pub fn raw(&self) -> u32 {
        self.0
    }
    pub fn into_raw(self) -> u32 {
        let fd = self.0;
        crate::mem::forget(self);
        fd
    }
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        call::read(self.0, buf)
    }
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        call::write(self.0, buf)
    }
    pub fn duplicate(&self) -> io::Result<Handle> {
        call::raw(sys::DUP, [self.0 as u64, 0, 0, 0, 0, 0]).map(|n| Handle(n as u32))
    }
    pub fn read_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let start = buf.len();
        let mut chunk = [0u8; 4096];
        loop {
            match self.read(&mut chunk) {
                Ok(0) => return Ok(buf.len() - start),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.is_interrupted() => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        call::close(self.0);
    }
}
