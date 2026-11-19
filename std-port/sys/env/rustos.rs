pub use super::common::Env;
use crate::ffi::{CStr, OsStr, OsString};
use crate::io;
use crate::sync::Mutex;
use crate::sys::pal::start::ENVP;
use crate::sync::atomic::Ordering;

/// The environment, copied out of the initial `envp` on first use.
static ENV: Mutex<Option<Vec<(OsString, OsString)>>> = Mutex::new(None);

fn with_env<R>(f: impl FnOnce(&mut Vec<(OsString, OsString)>) -> R) -> R {
    let mut guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let env = guard.get_or_insert_with(|| {
        let mut v = Vec::new();
        let mut p = ENVP.load(Ordering::Relaxed);
        if !p.is_null() {
            // SAFETY: the kernel built a NULL-terminated array of NUL-terminated strings.
            unsafe {
                while !(*p).is_null() {
                    let bytes = CStr::from_ptr(*p as *const _).to_bytes();
                    if let Some(eq) = bytes.iter().skip(1).position(|&b| b == b'=') {
                        let (k, val) = bytes.split_at(eq + 1);
                        v.push((
                            OsString::from_encoded_bytes_unchecked(k.to_vec()),
                            OsString::from_encoded_bytes_unchecked(val[1..].to_vec()),
                        ));
                    }
                    p = p.add(1);
                }
            }
        }
        v
    });
    f(env)
}

pub fn env() -> Env {
    Env::new(with_env(|e| e.clone()))
}

pub fn getenv(k: &OsStr) -> Option<OsString> {
    with_env(|e| e.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()))
}

pub unsafe fn setenv(k: &OsStr, v: &OsStr) -> io::Result<()> {
    with_env(|e| match e.iter_mut().find(|(key, _)| key == k) {
        Some(slot) => slot.1 = v.to_owned(),
        None => e.push((k.to_owned(), v.to_owned())),
    });
    Ok(())
}

pub unsafe fn unsetenv(k: &OsStr) -> io::Result<()> {
    with_env(|e| e.retain(|(key, _)| key != k));
    Ok(())
}
