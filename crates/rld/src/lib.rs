//! `rld`: a small static linker for rust_os. Links x86-64 ELF relocatable objects and `ar`
//! archives into a static-PIE executable (the format `dynlink::relocate_self` and the kernel
//! loader expect): R / RX / RW `PT_LOAD` segments, a `PT_DYNAMIC` with `R_X86_64_RELATIVE`
//! relocations only, an optional `PT_TLS`, and no section headers.
//!
//! Shared objects (`-shared`) and dynamically linked executables (`.so` inputs become
//! `DT_NEEDED`; calls to their functions go through PLT stubs bound eagerly) are supported, with
//! the same restrictions as `ld-rustos.so`: general-dynamic TLS in libraries, SysV hash only.
//!
//! Not supported (yet): `.eh_frame` (dropped, so no
//! unwinding), common symbols, `SHT_REL`, 32-bit absolute relocations, string merging.
pub mod cli;
mod link;
pub mod object;
pub mod script;

pub use link::link;

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub fn new(s: impl Into<String>) -> Self {
        Error(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// One input file: an object (`ET_REL`) or an archive, told apart by its magic.
pub struct Input<'a> {
    pub name: String,
    pub data: &'a [u8],
    /// Pull in every member of an archive (`--whole-archive`).
    pub whole_archive: bool,
}

impl<'a> Input<'a> {
    pub fn new(name: impl Into<String>, data: &'a [u8]) -> Self {
        Input { name: name.into(), data, whole_archive: false }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Entry symbol; `None` means `_start` for executables and no entry for shared objects.
    pub entry: Option<String>,
    /// Drop input sections not reachable from the entry point (or the exports).
    pub gc_sections: bool,
    /// Produce a shared object (`-shared`) instead of an executable.
    pub shared: bool,
    pub soname: Option<String>,
    /// `PT_INTERP` path of a dynamically linked executable.
    pub interp: Option<String>,
    /// Export patterns from a version script (`global:` names; a trailing `*` is a prefix
    /// match). `None` exports every global symbol of a shared object.
    pub exports: Option<Vec<String>>,
    /// Export all global symbols of an executable too (`-E`).
    pub export_dynamic: bool,
    /// Shared objects: undefined symbols that no input library provides are errors (`-z defs`).
    pub no_undefined: bool,
    /// First definition wins instead of a "duplicate symbol" error (`--allow-multiple-definition`).
    pub muldefs: bool,
    /// Text of a linker script (`-T`): fixed-address, non-PIE output laid out by the script.
    pub script: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options { entry: None, gc_sections: true, shared: false, soname: None, interp: None, exports: None, export_dynamic: false, no_undefined: false, muldefs: false, script: None }
    }
}
