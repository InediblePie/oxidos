use crate::fmt;
use crate::io::ErrorKind;
use crate::sys::pal::abi::Errno;

pub fn errno() -> i32 {
    0
}

pub fn is_interrupted(code: i32) -> bool {
    code == Errno::Intr as i32
}

pub fn decode_error_kind(code: i32) -> ErrorKind {
    use ErrorKind::*;
    match Errno::from_code(-(code as i64)) {
        Some(Errno::Perm | Errno::Acces) => PermissionDenied,
        Some(Errno::NoEnt) => NotFound,
        Some(Errno::Srch) => NotFound,
        Some(Errno::Intr) => Interrupted,
        Some(Errno::Again) => WouldBlock,
        Some(Errno::NoMem) => OutOfMemory,
        Some(Errno::Busy) => ResourceBusy,
        Some(Errno::Exist) => AlreadyExists,
        Some(Errno::NotDir) => NotADirectory,
        Some(Errno::IsDir) => IsADirectory,
        Some(Errno::Inval | Errno::Fault | Errno::BadF) => InvalidInput,
        Some(Errno::NoSpc) => StorageFull,
        Some(Errno::Pipe) => BrokenPipe,
        Some(Errno::NameTooLong) => InvalidFilename,
        Some(Errno::NoSys) => Unsupported,
        Some(Errno::NotEmpty) => DirectoryNotEmpty,
        Some(Errno::TimedOut) => TimedOut,
        Some(Errno::AddrInUse) => AddrInUse,
        Some(Errno::AddrNotAvail) => AddrNotAvailable,
        Some(Errno::NetUnreach) => NetworkUnreachable,
        Some(Errno::HostUnreach) => HostUnreachable,
        Some(Errno::ConnAborted) => ConnectionAborted,
        Some(Errno::ConnReset) => ConnectionReset,
        Some(Errno::ConnRefused) => ConnectionRefused,
        Some(Errno::NotConn) => NotConnected,
        Some(Errno::InProgress) => InProgress,
        Some(Errno::MsgSize | Errno::DestAddrReq | Errno::NotSock | Errno::IsConn) => InvalidInput,
        Some(Errno::OpNotSupp) => Unsupported,
        _ => Uncategorized,
    }
}

pub fn format_error(errno: i32, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match Errno::from_code(-(errno as i64)) {
        Some(e) => f.write_str(e.name()),
        None => write!(f, "unknown error {errno}"),
    }
}
