//! Assorted libc utilities: tokenizing, case-insensitive compare, `getopt`, `getline`, path
//! helpers, environment editing, `strtod` and friends, `mkstemp`.
use crate::alloc::{malloc, realloc};
use crate::stdio::FILE;
use crate::stdlib::environ;
use crate::string::{strchr, strlen, strncmp};
use crate::sys::{call, set_errno};
use abi::sys as nr;
use core::ffi::{c_char, c_double, c_float, c_int, c_void};

// ---- strings ----------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcasecmp(a: *const c_char, b: *const c_char) -> c_int {
    unsafe { strncasecmp(a, b, usize::MAX) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncasecmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: NUL-terminated strings, reads stop at the first difference or NUL.
    unsafe {
        for i in 0..n {
            let (x, y) = ((*a.add(i) as u8).to_ascii_lowercase(), (*b.add(i) as u8).to_ascii_lowercase());
            if x != y || x == 0 {
                return x as c_int - y as c_int;
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strpbrk(s: *const c_char, set: *const c_char) -> *mut c_char {
    let mut p = s;
    // SAFETY: NUL-terminated strings.
    unsafe {
        while *p != 0 {
            if !strchr(set, *p as c_int).is_null() {
                return p as *mut c_char;
            }
            p = p.add(1);
        }
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtok_r(s: *mut c_char, delim: *const c_char, save: *mut *mut c_char) -> *mut c_char {
    // SAFETY: standard strtok_r contract.
    unsafe {
        let mut p = if s.is_null() { *save } else { s };
        if p.is_null() {
            return p;
        }
        while *p != 0 && !strchr(delim, *p as c_int).is_null() {
            p = p.add(1);
        }
        if *p == 0 {
            *save = core::ptr::null_mut();
            return core::ptr::null_mut();
        }
        let start = p;
        while *p != 0 && strchr(delim, *p as c_int).is_null() {
            p = p.add(1);
        }
        if *p != 0 {
            *p = 0;
            *save = p.add(1);
        } else {
            *save = core::ptr::null_mut();
        }
        start
    }
}

static mut STRTOK_SAVE: *mut c_char = core::ptr::null_mut();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtok(s: *mut c_char, delim: *const c_char) -> *mut c_char {
    unsafe { strtok_r(s, delim, &raw mut STRTOK_SAVE) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strsep(sp: *mut *mut c_char, delim: *const c_char) -> *mut c_char {
    // SAFETY: standard strsep contract.
    unsafe {
        let start = *sp;
        if start.is_null() {
            return start;
        }
        let mut p = start;
        while *p != 0 && strchr(delim, *p as c_int).is_null() {
            p = p.add(1);
        }
        if *p != 0 {
            *p = 0;
            *sp = p.add(1);
        } else {
            *sp = core::ptr::null_mut();
        }
        start
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn stpcpy(d: *mut c_char, s: *const c_char) -> *mut c_char {
    // SAFETY: `d` has room.
    unsafe {
        let n = strlen(s);
        core::ptr::copy_nonoverlapping(s, d, n + 1);
        d.add(n)
    }
}

/// `strdup` for internal use.
pub unsafe fn strdup_(s: *const c_char) -> *mut c_char {
    // SAFETY: NUL-terminated.
    unsafe { crate::string::strdup(s) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strndup(s: *const c_char, n: usize) -> *mut c_char {
    // SAFETY: allocates and copies at most n bytes.
    unsafe {
        let l = crate::string::strnlen(s, n);
        let p = malloc(l + 1) as *mut c_char;
        if !p.is_null() {
            core::ptr::copy_nonoverlapping(s, p, l);
            *p.add(l) = 0;
        }
        p
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcoll(a: *const c_char, b: *const c_char) -> c_int {
    unsafe { crate::string::strcmp(a, b) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn memrchr(s: *const c_void, c: c_int, n: usize) -> *mut c_void {
    // SAFETY: reads at most n bytes.
    unsafe {
        for i in (0..n).rev() {
            if *(s as *const u8).add(i) == c as u8 {
                return (s as *const u8).add(i) as *mut c_void;
            }
        }
    }
    core::ptr::null_mut()
}

// ---- number parsing (floating point) --------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtod(s: *const c_char, end: *mut *mut c_char) -> c_double {
    // SAFETY: NUL-terminated input.
    unsafe {
        let bytes = core::slice::from_raw_parts(s as *const u8, strlen(s));
        let (v, used) = cfloat::parse(bytes);
        if !end.is_null() {
            *end = s.add(used) as *mut c_char;
        }
        if v.is_infinite() && used > 0 && !bytes[..used].iter().any(|c| c.eq_ignore_ascii_case(&b'i')) {
            set_errno(34);
        }
        v
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn strtof(s: *const c_char, end: *mut *mut c_char) -> c_float {
    unsafe { strtod(s, end) as c_float }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn atof(s: *const c_char) -> c_double {
    unsafe { strtod(s, core::ptr::null_mut()) }
}

// ---- getopt -------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub static mut optarg: *mut c_char = core::ptr::null_mut();
#[unsafe(no_mangle)]
pub static mut optind: c_int = 1;
#[unsafe(no_mangle)]
pub static mut opterr: c_int = 1;
#[unsafe(no_mangle)]
pub static mut optopt: c_int = 0;
static mut NEXTCHAR: usize = 0;

/// POSIX `getopt` (no argument permutation, no GNU extensions).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getopt(argc: c_int, argv: *const *mut c_char, opts: *const c_char) -> c_int {
    // SAFETY: argv has argc entries; opts is a C string.
    unsafe {
        optarg = core::ptr::null_mut();
        if NEXTCHAR == 0 {
            if optind >= argc {
                return -1;
            }
            let a = *argv.add(optind as usize);
            if a.is_null() || *a != b'-' as c_char || *a.add(1) == 0 {
                return -1;
            }
            if *a.add(1) == b'-' as c_char && *a.add(2) == 0 {
                optind += 1;
                return -1;
            }
            NEXTCHAR = 1;
        }
        let a = *argv.add(optind as usize);
        let c = *a.add(NEXTCHAR) as u8;
        NEXTCHAR += 1;
        let last = *a.add(NEXTCHAR) == 0;
        let spec = if c == b':' { core::ptr::null_mut() } else { strchr(opts, c as c_int) };
        let quiet = *opts == b':' as c_char;
        let mut result = c as c_int;
        if spec.is_null() {
            optopt = c as c_int;
            result = b'?' as c_int;
            if opterr != 0 && !quiet {
                crate::stdio::fprintf_str(b"unknown option -");
                crate::stdio::fputc(c as c_int, crate::stdio::stderr);
                crate::stdio::fputc(b'\n' as c_int, crate::stdio::stderr);
            }
        } else if *spec.add(1) == b':' as c_char {
            if !last {
                optarg = a.add(NEXTCHAR);
            } else if optind + 1 < argc {
                optind += 1;
                optarg = *argv.add(optind as usize);
            } else {
                optopt = c as c_int;
                result = if quiet { b':' as c_int } else { b'?' as c_int };
                if opterr != 0 && !quiet {
                    crate::stdio::fprintf_str(b"option requires an argument -");
                    crate::stdio::fputc(c as c_int, crate::stdio::stderr);
                    crate::stdio::fputc(b'\n' as c_int, crate::stdio::stderr);
                }
            }
            NEXTCHAR = 0;
            optind += 1;
            return result;
        }
        if last {
            NEXTCHAR = 0;
            optind += 1;
        }
        result
    }
}

// ---- getline ------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getdelim(line: *mut *mut c_char, cap: *mut usize, delim: c_int, f: *mut FILE) -> isize {
    // SAFETY: standard getdelim contract.
    unsafe {
        if (*line).is_null() || *cap == 0 {
            *cap = 120;
            *line = malloc(*cap) as *mut c_char;
            if (*line).is_null() {
                return -1;
            }
        }
        let mut n = 0usize;
        loop {
            let c = crate::stdio::fgetc(f);
            if c < 0 {
                if n == 0 {
                    return -1;
                }
                break;
            }
            if n + 2 > *cap {
                *cap *= 2;
                let p = realloc(*line as *mut c_void, *cap) as *mut c_char;
                if p.is_null() {
                    return -1;
                }
                *line = p;
            }
            *(*line).add(n) = c as c_char;
            n += 1;
            if c == delim {
                break;
            }
        }
        *(*line).add(n) = 0;
        n as isize
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn getline(line: *mut *mut c_char, cap: *mut usize, f: *mut FILE) -> isize {
    unsafe { getdelim(line, cap, b'\n' as c_int, f) }
}

// ---- paths --------------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn basename(path: *mut c_char) -> *mut c_char {
    // SAFETY: modifies the string like the POSIX version (trailing slashes removed).
    unsafe {
        if path.is_null() || *path == 0 {
            return c".".as_ptr() as *mut c_char;
        }
        let mut end = strlen(path);
        while end > 1 && *path.add(end - 1) == b'/' as c_char {
            end -= 1;
            *path.add(end) = 0;
        }
        if end == 1 && *path == b'/' as c_char {
            return path;
        }
        let slash = crate::string::strrchr(path, b'/' as c_int);
        if slash.is_null() { path } else { slash.add(1) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dirname(path: *mut c_char) -> *mut c_char {
    // SAFETY: modifies the string like the POSIX version.
    unsafe {
        if path.is_null() || *path == 0 {
            return c".".as_ptr() as *mut c_char;
        }
        let mut end = strlen(path);
        while end > 1 && *path.add(end - 1) == b'/' as c_char {
            end -= 1;
        }
        while end > 0 && *path.add(end - 1) != b'/' as c_char {
            end -= 1;
        }
        if end == 0 {
            return c".".as_ptr() as *mut c_char;
        }
        while end > 1 && *path.add(end - 1) == b'/' as c_char {
            end -= 1;
        }
        *path.add(end) = 0;
        path
    }
}

/// Makes the path absolute and removes `.`/`..`/repeated slashes. Symbolic links are *not*
/// resolved (the result may name a link, not its target).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn realpath(path: *const c_char, out: *mut c_char) -> *mut c_char {
    // SAFETY: `out` is NULL or PATH_MAX (4096) bytes.
    unsafe {
        let mut full = [0u8; 4096];
        let mut n = 0;
        let p = core::slice::from_raw_parts(path as *const u8, strlen(path));
        if p.first() != Some(&b'/') {
            let r = call(nr::GETCWD, [full.as_mut_ptr() as u64, 4000, 0, 0, 0, 0]);
            if r < 0 {
                return core::ptr::null_mut();
            }
            n = r as usize;
        }
        let cwd_len = n;
        // Collect the components of the cwd (if relative) and of the path.
        let mut parts: [&[u8]; 256] = [&[]; 256];
        let mut np: usize = 0;
        let cwd_copy = full;
        for chunk in [&cwd_copy[..cwd_len], p] {
            for c in chunk.split(|&b| b == b'/') {
                if c.is_empty() || c == b"." {
                    continue;
                }
                if c == b".." {
                    np = np.saturating_sub(1);
                } else if np < parts.len() {
                    parts[np] = c;
                    np += 1;
                }
            }
        }
        let dst = if out.is_null() { malloc(4096) as *mut u8 } else { out as *mut u8 };
        if dst.is_null() {
            return core::ptr::null_mut();
        }
        let mut o = 0;
        for part in &parts[..np] {
            if o + part.len() + 2 > 4095 {
                set_errno(36);
                return core::ptr::null_mut();
            }
            *dst.add(o) = b'/';
            o += 1;
            core::ptr::copy_nonoverlapping(part.as_ptr(), dst.add(o), part.len());
            o += part.len();
        }
        if o == 0 {
            *dst = b'/';
            o = 1;
        }
        *dst.add(o) = 0;
        dst as *mut c_char
    }
}

// ---- environment ----------------------------------------------------------------------------

static mut ENV_OWNED: bool = false;

unsafe fn env_len() -> usize {
    crate::thread::start_info(); // initialises `environ` if our start-up code did not run
    // SAFETY: environ is NULL-terminated.
    unsafe {
        let mut n = 0;
        while !environ.is_null() && !(*environ.add(n)).is_null() {
            n += 1;
        }
        n
    }
}

/// Make `environ` a heap array we may modify (first use copies the kernel-provided one).
unsafe fn env_own(extra: usize) -> bool {
    // SAFETY: copies pointers only.
    unsafe {
        let n = env_len();
        let arr = malloc((n + extra + 1) * 8) as *mut *mut c_char;
        if arr.is_null() {
            return false;
        }
        for i in 0..n {
            *arr.add(i) = *environ.add(i);
        }
        *arr.add(n) = core::ptr::null_mut();
        environ = arr;
        ENV_OWNED = true;
        true
    }
}

unsafe fn env_find(name: &[u8]) -> Option<usize> {
    // SAFETY: environ entries are C strings.
    unsafe {
        for i in 0..env_len() {
            let e = *environ.add(i);
            if strncmp(e, name.as_ptr() as *const c_char, name.len()) == 0 && *e.add(name.len()) == b'=' as c_char {
                return Some(i);
            }
        }
    }
    None
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int {
    // SAFETY: C strings.
    unsafe {
        let nl = strlen(name);
        let n = core::slice::from_raw_parts(name as *const u8, nl);
        if nl == 0 || n.contains(&b'=') {
            set_errno(22);
            return -1;
        }
        let existing = env_find(n);
        if existing.is_some() && overwrite == 0 {
            return 0;
        }
        let vl = strlen(value);
        let entry = malloc(nl + vl + 2) as *mut u8;
        if entry.is_null() {
            return -1;
        }
        core::ptr::copy_nonoverlapping(name as *const u8, entry, nl);
        *entry.add(nl) = b'=';
        core::ptr::copy_nonoverlapping(value as *const u8, entry.add(nl + 1), vl + 1);
        if !ENV_OWNED && !env_own(1) {
            return -1;
        }
        match existing {
            Some(i) => *environ.add(i) = entry as *mut c_char,
            None => {
                let len = env_len();
                // grow by one slot
                let arr = malloc((len + 2) * 8) as *mut *mut c_char;
                if arr.is_null() {
                    return -1;
                }
                for i in 0..len {
                    *arr.add(i) = *environ.add(i);
                }
                *arr.add(len) = entry as *mut c_char;
                *arr.add(len + 1) = core::ptr::null_mut();
                environ = arr;
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn unsetenv(name: *const c_char) -> c_int {
    // SAFETY: C string.
    unsafe {
        let n = core::slice::from_raw_parts(name as *const u8, strlen(name));
        if let Some(i) = env_find(n) {
            if !ENV_OWNED && !env_own(0) {
                return -1;
            }
            let len = env_len();
            for j in i..len {
                *environ.add(j) = *environ.add(j + 1);
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn putenv(s: *mut c_char) -> c_int {
    // SAFETY: "NAME=value" C string that stays alive (POSIX semantics: the string itself is used).
    unsafe {
        let eq = strchr(s, b'=' as c_int);
        if eq.is_null() {
            return unsetenv(s);
        }
        let nl = eq.offset_from(s) as usize;
        let n = core::slice::from_raw_parts(s as *const u8, nl);
        if !ENV_OWNED && !env_own(1) {
            return -1;
        }
        match env_find(n) {
            Some(i) => *environ.add(i) = s,
            None => {
                let len = env_len();
                let arr = malloc((len + 2) * 8) as *mut *mut c_char;
                if arr.is_null() {
                    return -1;
                }
                for i in 0..len {
                    *arr.add(i) = *environ.add(i);
                }
                *arr.add(len) = s;
                *arr.add(len + 1) = core::ptr::null_mut();
                environ = arr;
            }
        }
    }
    0
}

// ---- temporary files --------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkstemp(template: *mut c_char) -> c_int {
    // SAFETY: template ends in "XXXXXX".
    unsafe {
        let l = strlen(template);
        if l < 6 || strncmp(template.add(l - 6), c"XXXXXX".as_ptr(), 6) != 0 {
            set_errno(22);
            return -1;
        }
        let mut seed = crate::unistd::getpid() as u64 ^ crate::stdlib::rand() as u64;
        for _ in 0..100 {
            for i in 0..6 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *template.add(l - 6 + i) = b"abcdefghijklmnopqrstuvwxyz0123456789"[((seed >> 33) % 36) as usize] as c_char;
            }
            let fd = crate::unistd::open(template, 0o2 | 0o100 | 0o200, 0o600);
            if fd >= 0 || crate::sys::errno() != 17 {
                return fd;
            }
        }
    }
    set_errno(17);
    -1
}

/// A file in `/tmp` with no name: gone when the stream is closed.
#[unsafe(no_mangle)]
pub extern "C" fn tmpfile() -> *mut crate::stdio::FILE {
    let mut name = *b"/tmp/tmpfile-XXXXXX\0";
    // SAFETY: a writable template ending in `XXXXXX`, a path afterwards.
    unsafe {
        let template = name.as_mut_ptr() as *mut c_char;
        let fd = mkstemp(template);
        if fd < 0 {
            return core::ptr::null_mut();
        }
        crate::unistd::unlink(template);
        let stream = crate::stdio::fdopen(fd, c"w+".as_ptr());
        if stream.is_null() {
            crate::unistd::close(fd);
        }
        stream
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkostemp(template: *mut c_char, flags: c_int) -> c_int {
    // SAFETY: as `mkstemp`.
    let fd = unsafe { mkstemp(template) };
    if fd >= 0 && flags & 0o2000000 != 0 {
        call(nr::FCNTL, [fd as u64, abi::fcntl::SETFD, abi::fcntl::CLOEXEC, 0, 0, 0]);
    }
    fd
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mkdtemp(template: *mut c_char) -> *mut c_char {
    // SAFETY: template ends in "XXXXXX".
    unsafe {
        let l = strlen(template);
        if l < 6 || strncmp(template.add(l - 6), c"XXXXXX".as_ptr(), 6) != 0 {
            set_errno(22);
            return core::ptr::null_mut();
        }
        let mut seed = crate::unistd::getpid() as u64 ^ crate::stdlib::rand() as u64;
        for _ in 0..100 {
            for i in 0..6 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *template.add(l - 6 + i) = b"abcdefghijklmnopqrstuvwxyz0123456789"[((seed >> 33) % 36) as usize] as c_char;
            }
            if crate::unistd::mkdir(template, 0o700) == 0 {
                return template;
            }
            if crate::sys::errno() != 17 {
                return core::ptr::null_mut();
            }
        }
    }
    set_errno(17);
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strxfrm(dst: *mut c_char, src: *const c_char, n: usize) -> usize {
    // SAFETY: standard contract (C locale: a plain copy).
    unsafe {
        let len = crate::string::strlen(src);
        if n > 0 {
            let k = len.min(n - 1);
            core::ptr::copy_nonoverlapping(src, dst, k);
            *dst.add(k) = 0;
        }
        len
    }
}
