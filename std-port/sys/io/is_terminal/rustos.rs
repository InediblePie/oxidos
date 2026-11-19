use crate::io::{Stderr, StderrLock, Stdin, StdinLock, Stdout, StdoutLock};
use crate::sys::AsInner;
use crate::sys::pal::{abi, call};

/// Std types that wrap a kernel handle.
pub trait HasHandle {
    fn handle_number(&self) -> u32;
}

impl HasHandle for crate::fs::File {
    fn handle_number(&self) -> u32 {
        self.as_inner().handle().raw()
    }
}
impl HasHandle for Stdin {
    fn handle_number(&self) -> u32 {
        0
    }
}
impl HasHandle for StdinLock<'_> {
    fn handle_number(&self) -> u32 {
        0
    }
}
impl HasHandle for Stdout {
    fn handle_number(&self) -> u32 {
        1
    }
}
impl HasHandle for StdoutLock<'_> {
    fn handle_number(&self) -> u32 {
        1
    }
}
impl HasHandle for Stderr {
    fn handle_number(&self) -> u32 {
        2
    }
}
impl HasHandle for StderrLock<'_> {
    fn handle_number(&self) -> u32 {
        2
    }
}

pub fn is_terminal<T: HasHandle>(h: &T) -> bool {
    call::fstat(h.handle_number()).is_ok_and(|st| st.kind == abi::FileKind::Tty as u32)
}
