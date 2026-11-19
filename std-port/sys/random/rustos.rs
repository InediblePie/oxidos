use crate::sys::pal::{abi::open, abi::sys, call};

/// Fill `buf` from `/dev/random`.
pub fn fill_bytes(buf: &mut [u8]) {
    let path = b"/dev/random";
    let fd = match call::raw(sys::OPEN, [path.as_ptr() as u64, path.len() as u64, open::READ as u64, 0, 0, 0]) {
        Ok(fd) => fd as u32,
        Err(_) => panic!("cannot open /dev/random"),
    };
    let mut done = 0;
    while done < buf.len() {
        match call::read(fd, &mut buf[done..]) {
            Ok(0) | Err(_) => panic!("short read from /dev/random"),
            Ok(n) => done += n,
        }
    }
    call::close(fd);
}
