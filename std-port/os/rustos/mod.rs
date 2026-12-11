//! rustos-specific extensions to `std`.
#![stable(feature = "rustos_ext", since = "1.100.0")]

#[stable(feature = "rustos_ext", since = "1.100.0")]
pub mod dl;
pub mod fs;
pub mod io;
pub mod mem;
pub mod net;
pub mod power;
pub mod process;
pub mod signal;
pub mod tty;
