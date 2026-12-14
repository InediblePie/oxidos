//! `posix_spawn`, `system`, `popen`. rust_os has `spawn`, not `fork`+`exec`; file actions are
//! turned into the (parent handle, child handle) pairs `spawn2` takes.
use crate::alloc::{free, malloc, realloc};
use crate::stdio::FILE;
use crate::stdlib::environ;
use crate::string::strlen;
use crate::sys::{call, set_errno};
use abi::sys as nr;
use core::ffi::{c_char, c_int, c_void};

const MAX_FDS: usize = 256;

enum Action {
    Dup2(c_int, c_int),
    Close(c_int),
    Open(c_int, *mut c_char, c_int, c_int),
}

#[repr(C)]
pub struct FileActions {
    items: *mut Action,
    len: usize,
    cap: usize,
}

unsafe fn push(fa: *mut FileActions, a: Action) -> c_int {
    // SAFETY: initialised by posix_spawn_file_actions_init.
    unsafe {
        let f = &mut *fa;
        if f.len == f.cap {
            let cap = (f.cap * 2).max(8);
            let p = realloc(f.items as *mut c_void, cap * core::mem::size_of::<Action>()) as *mut Action;
            if p.is_null() {
                return 12;
            }
            f.items = p;
            f.cap = cap;
        }
        f.items.add(f.len).write(a);
        f.len += 1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_init(fa: *mut FileActions) -> c_int {
    // SAFETY: caller's struct.
    unsafe { *fa = FileActions { items: core::ptr::null_mut(), len: 0, cap: 0 } };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_destroy(fa: *mut FileActions) -> c_int {
    // SAFETY: initialised struct.
    unsafe {
        for i in 0..(*fa).len {
            if let Action::Open(_, path, _, _) = &*(*fa).items.add(i) {
                free(*path as *mut c_void);
            }
        }
        free((*fa).items as *mut c_void);
        *fa = FileActions { items: core::ptr::null_mut(), len: 0, cap: 0 };
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_adddup2(fa: *mut FileActions, fd: c_int, newfd: c_int) -> c_int {
    unsafe { push(fa, Action::Dup2(fd, newfd)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_addclose(fa: *mut FileActions, fd: c_int) -> c_int {
    unsafe { push(fa, Action::Close(fd)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn_file_actions_addopen(fa: *mut FileActions, fd: c_int, path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    // SAFETY: C string copied.
    unsafe {
        let copy = crate::util::strdup_(path);
        if copy.is_null() {
            return 12;
        }
        push(fa, Action::Open(fd, copy, flags, mode))
    }
}

#[repr(C)]
pub struct SpawnAttr {
    flags: c_int,
    pgroup: c_int,
}
pub const POSIX_SPAWN_SETPGROUP: c_int = 2;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnattr_init(a: *mut SpawnAttr) -> c_int {
    unsafe { *a = SpawnAttr { flags: 0, pgroup: 0 } };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnattr_destroy(_a: *mut SpawnAttr) -> c_int {
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnattr_setflags(a: *mut SpawnAttr, f: i16) -> c_int {
    unsafe { (*a).flags = f as c_int };
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnattr_setpgroup(a: *mut SpawnAttr, g: c_int) -> c_int {
    unsafe { (*a).pgroup = g };
    0
}

/// Handles the child inherits by default: every open one that is not close-on-exec.
fn inheritable() -> [Option<u32>; MAX_FDS] {
    let mut map = [None; MAX_FDS];
    for (fd, slot) in map.iter_mut().enumerate() {
        let mut st = abi::Stat::default();
        if call(nr::FSTAT, [fd as u64, &mut st as *mut _ as u64, 0, 0, 0, 0]) < 0 {
            continue;
        }
        let fl = call(nr::FCNTL, [fd as u64, abi::fcntl::GETFD, 0, 0, 0, 0]);
        if fl >= 0 && fl as u64 & abi::fcntl::CLOEXEC == 0 {
            *slot = Some(fd as u32);
        }
    }
    map
}

fn is_open(fd: u32) -> bool {
    call(nr::FCNTL, [fd as u64, abi::fcntl::GETFD, 0, 0, 0, 0]) >= 0
}

unsafe fn do_spawn(pid: *mut c_int, path: *const c_char, fa: *const FileActions, attr: *const SpawnAttr, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int {
    // SAFETY: C strings and arrays per the posix_spawn contract.
    unsafe {
        let mut map = inheritable();
        // The kernel can take the inherited handles itself, all at once: listing them here
        // goes wrong when another thread closes one before the call, and `spawn2` takes only
        // 64 by name. It cannot leave one out, so file actions that close one (`spell`) get
        // the list made here. `set` marks the child handles the file actions decided.
        let mut set = [false; MAX_FDS];
        let mut closed = [false; MAX_FDS];
        let mut spell = false;
        let mut temp = [0u32; 16];
        let mut ntemp = 0;
        if !fa.is_null() {
            for i in 0..(*fa).len {
                match &*(*fa).items.add(i) {
                    Action::Dup2(from, to) => {
                        if !(0..MAX_FDS as c_int).contains(to) || !(0..MAX_FDS as c_int).contains(from) {
                            return 9;
                        }
                        // A close-on-exec handle is not in the list, but its copy stays open.
                        let (from, to) = (*from as usize, *to as usize);
                        map[to] = map[from].or_else(|| (!closed[from] && is_open(from as u32)).then_some(from as u32));
                        closed[to] = map[to].is_none();
                        spell |= closed[to];
                        set[to] = true;
                    }
                    Action::Close(fd) => {
                        if (0..MAX_FDS as c_int).contains(fd) {
                            map[*fd as usize] = None;
                            closed[*fd as usize] = true;
                            spell = true;
                        }
                    }
                    Action::Open(fd, p, flags, mode) => {
                        let h = crate::unistd::open(*p, *flags, *mode);
                        if h < 0 || !(0..MAX_FDS as c_int).contains(fd) || ntemp == temp.len() {
                            return crate::sys::errno();
                        }
                        // The child gets it as `fd` only, not under this number too.
                        call(nr::FCNTL, [h as u64, abi::fcntl::SETFD, abi::fcntl::CLOEXEC, 0, 0, 0]);
                        temp[ntemp] = h as u32;
                        ntemp += 1;
                        map[*fd as usize] = Some(h as u32);
                        closed[*fd as usize] = false;
                        set[*fd as usize] = true;
                    }
                }
            }
        }
        let count = |p: *const *mut c_char| {
            let mut n = 0;
            while !p.is_null() && !(*p.add(n)).is_null() {
                n += 1;
            }
            n
        };
        let (argc, envc) = (count(argv), count(envp));
        let mkrefs = |p: *const *mut c_char, n: usize| -> *mut abi::StrRef {
            let a = malloc((n + 1) * core::mem::size_of::<abi::StrRef>()) as *mut abi::StrRef;
            for i in 0..n {
                let s = *p.add(i);
                *a.add(i) = abi::StrRef { ptr: s as *const u8, len: strlen(s) };
            }
            a
        };
        let (av, ev) = (mkrefs(argv, argc), mkrefs(envp, envc));
        let mut flags = if spell { 0 } else { abi::spawn2::INHERIT };
        let mut pgid = 0;
        if !attr.is_null() && (*attr).flags & POSIX_SPAWN_SETPGROUP != 0 {
            flags |= abi::spawn2::PGROUP;
            pgid = (*attr).pgroup as u32;
        }
        let mut tries = 0;
        let (r, err) = loop {
            let mut pairs = [[0u32; 2]; MAX_FDS];
            let mut np = 0;
            for (child, src) in map.iter().enumerate() {
                if let Some(s) = src
                    && (spell || set[child])
                {
                    pairs[np] = [*s, child as u32];
                    np += 1;
                }
            }
            let base = abi::SpawnArgs {
                path: path as *const u8,
                path_len: strlen(path),
                argv: av,
                argc,
                envp: ev,
                envc,
                handles: pairs.as_ptr(),
                nhandles: np,
            };
            let args = abi::SpawnArgs2 { base, cwd: core::ptr::null(), cwd_len: 0, flags, pgid };
            let r = call(nr::SPAWN2, [&args as *const _ as u64, 0, 0, 0, 0, 0]);
            let err = crate::sys::errno();
            // A spelled-out list: drop the inherited handles closed meanwhile and try again.
            if r >= 0 || err != 9 || !spell || tries == 8 {
                break (r, err);
            }
            tries += 1;
            for (child, src) in map.iter_mut().enumerate() {
                if !set[child] && src.is_some_and(|s| !is_open(s)) {
                    *src = None;
                }
            }
        };
        free(av as *mut c_void);
        free(ev as *mut c_void);
        for h in &temp[..ntemp] {
            call(nr::CLOSE, [*h as u64, 0, 0, 0, 0, 0]);
        }
        if r < 0 {
            return err;
        }
        if !pid.is_null() {
            *pid = r as c_int;
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawn(pid: *mut c_int, path: *const c_char, fa: *const FileActions, attr: *const SpawnAttr, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int {
    unsafe { do_spawn(pid, path, fa, attr, argv, envp) }
}

/// Like `posix_spawn`, but a name without `/` is searched in `$PATH` (default `/bin:/usr/bin`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnp(pid: *mut c_int, file: *const c_char, fa: *const FileActions, attr: *const SpawnAttr, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int {
    // SAFETY: C strings.
    unsafe {
        if !crate::string::strchr(file, b'/' as c_int).is_null() {
            return do_spawn(pid, file, fa, attr, argv, envp);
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
            if crate::posix::access(buf.as_ptr() as *const c_char, 1) == 0 {
                return do_spawn(pid, buf.as_ptr() as *const c_char, fa, attr, argv, envp);
            }
            last = crate::sys::errno();
        }
        last
    }
}

unsafe fn spawn_sh(cmd: *const c_char, fa: *const FileActions) -> Result<c_int, c_int> {
    let argv = [c"sh".as_ptr() as *mut c_char, c"-c".as_ptr() as *mut c_char, cmd as *mut c_char, core::ptr::null_mut()];
    let mut pid = 0;
    crate::thread::start_info(); // initialises `environ` if our start-up code did not run
    // SAFETY: valid argv; environ is the process environment.
    let e = unsafe { do_spawn(&mut pid, c"/bin/sh".as_ptr(), fa, core::ptr::null(), argv.as_ptr(), environ as *const *mut c_char) };
    if e == 0 { Ok(pid) } else { Err(e) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn system(cmd: *const c_char) -> c_int {
    if cmd.is_null() {
        return 1;
    }
    // SAFETY: C string.
    unsafe {
        match spawn_sh(cmd, core::ptr::null()) {
            Ok(pid) => {
                let mut st = 0;
                if crate::posix::waitpid(pid, &mut st, 0) < 0 { -1 } else { st }
            }
            Err(e) => {
                set_errno(e);
                -1
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn popen(cmd: *const c_char, mode: *const c_char) -> *mut FILE {
    // SAFETY: C strings.
    unsafe {
        let read = *mode as u8 == b'r';
        if !read && *mode as u8 != b'w' {
            set_errno(22);
            return core::ptr::null_mut();
        }
        let mut fds = [0 as c_int; 2];
        if crate::posix::pipe(fds.as_mut_ptr()) < 0 {
            return core::ptr::null_mut();
        }
        // The child gets its end of the pipe as stdin/stdout; the parent's end stays out of it.
        let (mine, theirs, target) = if read { (fds[0], fds[1], 1) } else { (fds[1], fds[0], 0) };
        let mut fa = FileActions { items: core::ptr::null_mut(), len: 0, cap: 0 };
        posix_spawn_file_actions_adddup2(&mut fa, theirs, target);
        posix_spawn_file_actions_addclose(&mut fa, mine);
        posix_spawn_file_actions_addclose(&mut fa, theirs);
        let r = spawn_sh(cmd, &fa);
        posix_spawn_file_actions_destroy(&mut fa);
        call(nr::CLOSE, [theirs as u64, 0, 0, 0, 0, 0]);
        match r {
            Ok(pid) => {
                let f = crate::stdio::fdopen(mine, if read { c"r".as_ptr() } else { c"w".as_ptr() });
                if f.is_null() {
                    call(nr::CLOSE, [mine as u64, 0, 0, 0, 0, 0]);
                    return f;
                }
                (*f).pid = pid;
                f
            }
            Err(e) => {
                call(nr::CLOSE, [mine as u64, 0, 0, 0, 0, 0]);
                set_errno(e);
                core::ptr::null_mut()
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pclose(f: *mut FILE) -> c_int {
    // SAFETY: `f` came from popen.
    unsafe {
        let pid = (*f).pid;
        crate::stdio::fclose(f);
        let mut st = 0;
        if crate::posix::waitpid(pid, &mut st, 0) < 0 { -1 } else { st }
    }
}
