//! `fork` and the `exec` family. `fork` copies the calling thread's process (copy-on-write); in
//! the child only that thread exists. Locks of other threads (pthread mutexes) stay as they
//! were, as POSIX specifies; the library's own heap and stream-list locks are held across the
//! fork so the child gets them consistent.
use crate::alloc::{free, malloc};
use crate::stdlib::environ;
use crate::string::strlen;
use crate::sys::{call, errno, set_errno};
use abi::sys as nr;
use core::ffi::{c_char, c_int, c_void};

#[unsafe(no_mangle)]
pub extern "C" fn fork() -> c_int {
    crate::alloc::atfork_lock();
    crate::stdio::atfork_lock();
    let r = call(nr::FORK, [0; 6]);
    crate::stdio::atfork_unlock();
    crate::alloc::atfork_unlock();
    r as c_int
}

/// Replace the process image. `argv` and `envp` are NULL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn execve(path: *const c_char, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int {
    // SAFETY: C strings and NULL-terminated arrays per the contract.
    unsafe {
        let count = |p: *const *mut c_char| {
            let mut n = 0;
            while !p.is_null() && !(*p.add(n)).is_null() {
                n += 1;
            }
            n
        };
        let (argc, envc) = (count(argv), count(envp));
        let refs = malloc((argc + envc + 2) * core::mem::size_of::<abi::StrRef>()) as *mut abi::StrRef;
        if refs.is_null() {
            set_errno(12);
            return -1;
        }
        for i in 0..argc {
            let s = *argv.add(i);
            *refs.add(i) = abi::StrRef { ptr: s as *const u8, len: strlen(s) };
        }
        let env_refs = refs.add(argc + 1);
        for i in 0..envc {
            let s = *envp.add(i);
            *env_refs.add(i) = abi::StrRef { ptr: s as *const u8, len: strlen(s) };
        }
        call(nr::EXEC, [path as u64, strlen(path) as u64, refs as u64, argc as u64, env_refs as u64, envc as u64]);
        let e = errno();
        free(refs as *mut c_void);
        set_errno(e);
        -1
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execv(path: *const c_char, argv: *const *mut c_char) -> c_int {
    crate::thread::start_info(); // initialises `environ` if our start-up code did not run
    unsafe { execve(path, argv, environ as *const *mut c_char) }
}

/// `execv` that searches `$PATH` (default `/bin:/usr/bin`) for a name without `/`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn execvp(file: *const c_char, argv: *const *mut c_char) -> c_int {
    // SAFETY: C strings.
    unsafe {
        if !crate::string::strchr(file, b'/' as c_int).is_null() {
            return execv(file, argv);
        }
        let path = crate::stdlib::getenv(c"PATH".as_ptr());
        let path: &[u8] = if path.is_null() { b"/bin:/usr/bin" } else { core::slice::from_raw_parts(path as *const u8, strlen(path)) };
        let name = core::slice::from_raw_parts(file as *const u8, strlen(file));
        let mut buf = [0u8; 1024];
        let mut last = 2;
        for dir in path.split(|&c| c == b':') {
            let dir: &[u8] = if dir.is_empty() { b"." } else { dir };
            if dir.len() + name.len() + 2 > buf.len() {
                continue;
            }
            buf[..dir.len()].copy_from_slice(dir);
            buf[dir.len()] = b'/';
            buf[dir.len() + 1..dir.len() + 1 + name.len()].copy_from_slice(name);
            buf[dir.len() + 1 + name.len()] = 0;
            execv(buf.as_ptr() as *const c_char, argv);
            last = errno();
            if last != 2 && last != 20 {
                break; // found but not runnable: report that
            }
        }
        set_errno(last);
        -1
    }
}

unsafe fn collect(first: *const c_char, mut ap: core::ffi::VaList<'_>, out: &mut [*mut c_char; 64]) -> usize {
    // SAFETY: variadic NULL-terminated list of `char *`.
    unsafe {
        out[0] = first as *mut c_char;
        let mut n = 1;
        while n < 63 {
            let p = ap.next_arg::<*mut c_char>();
            out[n] = p;
            if p.is_null() {
                break;
            }
            n += 1;
        }
        out[n] = core::ptr::null_mut();
        n
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execl(path: *const c_char, arg0: *const c_char, args: ...) -> c_int {
    let mut v = [core::ptr::null_mut(); 64];
    // SAFETY: see `collect`.
    unsafe {
        collect(arg0, args, &mut v);
        execv(path, v.as_ptr())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn execlp(file: *const c_char, arg0: *const c_char, args: ...) -> c_int {
    let mut v = [core::ptr::null_mut(); 64];
    // SAFETY: see `collect`.
    unsafe {
        collect(arg0, args, &mut v);
        execvp(file, v.as_ptr())
    }
}
