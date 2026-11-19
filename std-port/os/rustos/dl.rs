//! Run-time dynamic loading (`dlopen` & co.), provided by the program interpreter
//! `ld-rustos.so`. A program that uses this module must be linked dynamically: add
//! `-C link-arg=--dynamic-linker=/lib/ld-rustos.so -C link-arg=-l:ld-rustos.so` (a build
//! script with `cargo:rustc-link-arg-bins=...` does it). Static programs fail to link.
use crate::ffi::{CStr, CString, c_char, c_int, c_void};
use crate::io;
use crate::marker::PhantomData;

unsafe extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

fn last_error(what: &str) -> io::Error {
    // SAFETY: dlerror returns NULL or a NUL-terminated string valid until the next dl call.
    let msg = unsafe {
        let p = dlerror();
        if p.is_null() { crate::borrow::Cow::Borrowed(what) } else { CStr::from_ptr(p).to_string_lossy() }
    };
    io::Error::new(io::ErrorKind::Other, msg.into_owned())
}

/// A loaded shared object. Dropping it releases the reference (`dlclose`).
#[stable(feature = "rustos_ext", since = "1.100.0")]
pub struct Library {
    handle: *mut c_void,
    _not_send: PhantomData<*mut ()>,
}

impl Library {
    /// Load the shared object `name` (a bare name is searched in `/lib`).
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub fn open(name: &str) -> io::Result<Library> {
        let c = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "nul in library name"))?;
        // SAFETY: `c` is a valid C string.
        let handle = unsafe { dlopen(c.as_ptr(), 0) };
        if handle.is_null() { Err(last_error("dlopen failed")) } else { Ok(Library { handle, _not_send: PhantomData }) }
    }

    /// The address of the exported symbol `name`.
    ///
    /// # Safety
    /// The caller must use the address according to the symbol's real type, and not after the
    /// library is dropped.
    #[stable(feature = "rustos_ext", since = "1.100.0")]
    pub unsafe fn symbol(&self, name: &str) -> io::Result<*mut c_void> {
        let c = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "nul in symbol name"))?;
        // SAFETY: valid handle and C string.
        let p = unsafe { dlsym(self.handle, c.as_ptr()) };
        if p.is_null() { Err(last_error("symbol not found")) } else { Ok(p) }
    }
}

#[stable(feature = "rustos_ext", since = "1.100.0")]
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the handle came from `dlopen` and is closed once.
        unsafe { dlclose(self.handle) };
    }
}
