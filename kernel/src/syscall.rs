//! `syscall`/`sysret` entry and dispatch. ABI: number in rax; args rdi, rsi, rdx, r10, r8, r9;
//! result in rax (negative = -errno). rcx and r11 are clobbered by the instruction.

use crate::{usercopy, vfs};
use abi::{Errno, SysResult, sys};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::arch::global_asm;
use x86_64::registers::model_specific::{Efer, EferFlags, LStar, SFMask, Star};
use x86_64::registers::rflags::RFlags;

/// Register state saved by the entry stub (layout matches the push order in the asm).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SyscallFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub rcx: u64, // user rip
    pub r11: u64, // user rflags
    pub rsp: u64, // user rsp
}

global_asm!(
    r#"
    .global syscall_entry
    syscall_entry:
        // GS base permanently points at PerCpu: [0] = kernel rsp, [8] = scratch.
        mov gs:[8], rsp
        mov rsp, gs:[0]
        push qword ptr gs:[8]
        push r11
        push rcx
        push rax
        push rbx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r12
        push r13
        push r14
        push r15
        mov rdi, rsp
        cld
        call syscall_dispatch
        cli
        pop r15
        pop r14
        pop r13
        pop r12
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rbx
        pop rax
        pop rcx
        pop r11
        pop rsp
        sysretq
    "#
);

unsafe extern "C" {
    fn syscall_entry();
}

pub fn init() {
    let g = crate::gdt::selectors();
    Star::write(g.user_code, g.user_data, g.kernel_code, g.kernel_data).expect("invalid STAR selectors");
    LStar::write(x86_64::VirtAddr::new(syscall_entry as *const () as usize as u64));
    SFMask::write(RFlags::INTERRUPT_FLAG | RFlags::DIRECTION_FLAG | RFlags::TRAP_FLAG);
    // SAFETY: enabling SCE only makes `syscall` legal; the entry point is set above.
    unsafe { Efer::update(|f| *f |= EferFlags::SYSTEM_CALL_EXTENSIONS) };
}

#[unsafe(no_mangle)]
extern "C" fn syscall_dispatch(f: &mut SyscallFrame) {
    // Syscalls run preemptibly; SFMASK entered with IF clear.
    x86_64::instructions::interrupts::enable();
    let args = [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9];
    let nr = f.rax;
    let r = match f.rax {
        sys::FORK => sys_fork(f),
        sys::SIGRETURN => crate::signal::sigreturn(f),
        sys::SIGALTSTACK => crate::signal::sys_sigaltstack(f.rsp, args[0], args[1]),
        n => dispatch(n, args),
    };
    let intr = r == Err(Errno::Intr);
    f.rax = abi::encode(r) as u64;
    crate::proc::check_killed();
    crate::signal::on_syscall_return(f, nr, intr);
}

type Proc = Arc<crate::proc::Process>;

fn cred(me: &Proc) -> abi::perm::Cred {
    *me.cred.lock()
}

fn sys_fork(f: &SyscallFrame) -> SysResult {
    let me = crate::proc::current().ok_or(Errno::Srch)?;
    crate::proc::fork(&me, f)
}

/// `exec`: build the new image, then switch to it. Returns only on failure. Like `exit`, the
/// success path must not leave an `Arc<Process>` on this stack (the stack is abandoned).
fn sys_exec(a: [u64; 6]) -> SysResult {
    let go = {
        let me = crate::proc::current().ok_or(Errno::Srch)?;
        let path = usercopy::string_from_user(a[0], a[1])?;
        let argv = read_str_array(a[2], a[3] as usize)?;
        let envp = read_str_array(a[4], a[5] as usize)?;
        let (inode, canon) = vfs::open_exec(cred(&me), &cwd_of(&me), &path)?;
        let new_cred = crate::proc::exec_cred(cred(&me), &*inode);
        let image = crate::proc::FileImage(inode, canon);
        let name = path.rsplit('/').next().unwrap_or(&path);
        let go = crate::proc::exec_replace(&me, &image, name, &argv, &envp)?;
        *me.cred.lock() = new_cred; // a set-user-id program: the real ids stay
        go
    };
    crate::proc::enter_exec(go)
}

fn dispatch(num: u64, a: [u64; 6]) -> SysResult {
    if num == sys::EXEC {
        return sys_exec(a);
    }
    if num == sys::EXIT {
        // Handled before taking any `Arc<Process>` on this stack: exit never returns, so
        // such a reference would leak and keep the address space alive.
        crate::proc::exit_current_process(a[0] as i32);
    }
    if num == sys::THREAD_EXIT {
        crate::proc::exit_current_thread(a[0], a[1]);
    }
    let me = crate::proc::current().ok_or(Errno::Srch)?;
    match num {
        sys::THREAD_CREATE => crate::proc::thread_create(&me, a[0], a[1], a[2], a[3]),
        sys::FUTEX_WAIT => crate::futex::wait(&me, a[0], a[1] as u32, a[2]),
        sys::FUTEX_WAKE => Ok(crate::futex::wake(&me, a[0], a[1])),
        sys::SET_FS_BASE => {
            if a[0] >= crate::vmm::USER_END {
                return Err(Errno::Inval);
            }
            let t = crate::sched::current();
            t.set_fs_base(a[0]);
            x86_64::registers::model_specific::FsBase::write(x86_64::VirtAddr::new(a[0]));
            Ok(0)
        }
        sys::YIELD => {
            crate::sched::yield_now();
            Ok(0)
        }
        sys::GETPID => Ok(me.pid),
        sys::WRITE => sys_write(&me, a[0], a[1], a[2]),
        sys::READ => sys_read(&me, a[0], a[1], a[2]),
        sys::OPEN => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            let f = vfs::open_path(cred(&me), &cwd, &path, a[2] as u32)?;
            Ok(me.handles.lock().alloc(f)? as u64)
        }
        sys::CLOSE => {
            let file = me.handles.lock().close(a[0] as u32)?;
            drop(file); // outside the table lock: closing may wake peers or free a file
            Ok(0)
        }
        sys::SEEK => Ok(me.handles.lock().get(a[0] as u32)?.seek(a[1] as i64, a[2] as u32)?),
        sys::STAT => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            let st = vfs::stat_path(cred(&me), &cwd, &path)?;
            usercopy::write_struct(a[2], &st)?;
            Ok(0)
        }
        sys::LSTAT => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            let st = vfs::lstat_path(cred(&me), &cwd, &path)?;
            usercopy::write_struct(a[2], &st)?;
            Ok(0)
        }
        sys::STATFS => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            let st = vfs::statfs_path(cred(&me), &cwd, &path)?;
            usercopy::write_struct(a[2], &st)?;
            Ok(0)
        }
        sys::SYMLINK => {
            let target = usercopy::string_from_user(a[0], a[1])?;
            let path = usercopy::string_from_user(a[2], a[3])?;
            let cwd = me.cwd.lock().clone();
            vfs::symlink(cred(&me), &cwd, &target, &path).map(|_| 0)
        }
        sys::READLINK => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            let target = vfs::readlink(cred(&me), &cwd, &path)?;
            if target.len() as u64 > a[3] {
                return Err(Errno::Range);
            }
            usercopy::copy_to_user(a[2], target.as_bytes())?;
            Ok(target.len() as u64)
        }
        sys::LINK => {
            let old = usercopy::string_from_user(a[0], a[1])?;
            let new = usercopy::string_from_user(a[2], a[3])?;
            let cwd = me.cwd.lock().clone();
            vfs::link(cred(&me), &cwd, &old, &new).map(|_| 0)
        }
        sys::FSYNC => {
            let f = me.handles.lock().get(a[0] as u32)?;
            f.fsync(a[1] != 0).map(|_| 0)
        }
        sys::FSTAT => {
            let st = me.handles.lock().get(a[0] as u32)?.stat()?;
            usercopy::write_struct(a[1], &st)?;
            Ok(0)
        }
        sys::DUP => {
            let mut h = me.handles.lock();
            let f = h.get(a[0] as u32)?;
            Ok(h.alloc(f)? as u64)
        }
        sys::DUP2 => {
            let mut h = me.handles.lock();
            let f = h.get(a[0] as u32)?;
            let replaced = h.set(a[1] as u32, f)?;
            drop(h);
            drop(replaced);
            Ok(a[1])
        }
        sys::READDIR => {
            let f = me.handles.lock().get(a[0] as u32)?;
            match f.readdir()? {
                None => Ok(0),
                Some((name, kind, inode)) => {
                    let mut e = abi::DirEntry::empty();
                    let n = name.len().min(abi::NAME_MAX);
                    e.name[..n].copy_from_slice(&name.as_bytes()[..n]);
                    e.name_len = n as u32;
                    e.kind = kind as u32;
                    e.inode = inode;
                    usercopy::write_struct(a[1], &e)?;
                    Ok(1)
                }
            }
        }
        sys::MKDIR => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            vfs::mkdir(cred(&me), &cwd_of(&me), &path).map(|_| 0)
        }
        sys::UNLINK => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            vfs::unlink(cred(&me), &cwd_of(&me), &path).map(|_| 0)
        }
        sys::RENAME => {
            let from = usercopy::string_from_user(a[0], a[1])?;
            let to = usercopy::string_from_user(a[2], a[3])?;
            vfs::rename(cred(&me), &cwd_of(&me), &from, &to).map(|_| 0)
        }
        sys::PIPE => {
            let (r, w) = vfs::pipe::create();
            let mut h = me.handles.lock();
            let rh = h.alloc(r)?;
            let wh = match h.alloc(w) {
                Ok(x) => x,
                Err(e) => {
                    let _ = h.close(rh);
                    return Err(e);
                }
            };
            drop(h);
            usercopy::write_struct(a[0], &[rh, wh])?;
            Ok(0)
        }
        sys::SPAWN => sys_spawn(&me, a[0]),
        sys::WAIT => {
            let (pid, status) = crate::proc::wait_child(&me, a[0], a[2] & abi::wait::NOHANG != 0)?;
            if a[1] != 0 && pid != 0 {
                usercopy::write_struct(a[1], &status)?;
            }
            Ok(pid)
        }
        sys::KILL => crate::proc::send_signal_from(&me, a[0], abi::sig::KILL).map(|_| 0),
        sys::MAP => {
            if a[0] == 0 || a[0] > (1 << 32) {
                return Err(Errno::Inval);
            }
            me.map_region(mm::align_up(a[0], 4096), a[1] as u32, a[2])
        }
        sys::UNMAP => me.unmap_region(a[0], a[1]).map(|_| 0),
        sys::MMAP => sys_mmap(&me, a),
        sys::MSYNC => crate::pagecache::msync(&me, a[0], a[1]).map(|_| 0),
        sys::MEM_LIMIT => {
            let old = me.mem_limit.load(core::sync::atomic::Ordering::Relaxed);
            if a[0] != u64::MAX {
                me.mem_limit.store(a[0].min(abi::MEM_UNLIMITED), core::sync::atomic::Ordering::Relaxed);
            }
            Ok(old)
        }
        sys::MPROTECT => me.protect_region(a[0], a[1], a[2] as u32).map(|_| 0),
        sys::GETCWD => {
            let cwd = me.cwd.lock().clone();
            if cwd.len() as u64 > a[1] {
                return Err(Errno::Range);
            }
            usercopy::copy_to_user(a[0], cwd.as_bytes())?;
            Ok(cwd.len() as u64)
        }
        sys::CHDIR => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            if vfs::resolve(cred(&me), &cwd, &path)?.kind() != abi::FileKind::Dir {
                return Err(Errno::NotDir);
            }
            let comps = vfspath::normalize(&cwd, &path).map_err(|_| Errno::Inval)?;
            *me.cwd.lock() = vfspath::join(&comps);
            Ok(0)
        }
        sys::SLEEP_MS => {
            crate::sched::sleep_ms(a[0]);
            Ok(0)
        }
        sys::UPTIME_MS => Ok(crate::time::uptime_ms()),
        sys::CLOCK_NS => match a[0] {
            abi::clock::MONOTONIC => Ok(crate::time::monotonic_ns()),
            abi::clock::REALTIME => crate::rtc::unix_ns().ok_or(Errno::NoSys),
            _ => Err(Errno::Inval),
        },
        sys::NANOSLEEP => {
            crate::sched::sleep_ns(a[0]);
            if crate::sched::current().interrupted() { Err(Errno::Intr) } else { Ok(0) }
        }
        sys::REALTIME_MS => crate::rtc::unix_ms().ok_or(Errno::NoSys),
        sys::SYNC => vfs::sync_all().map(|_| 0),
        sys::GETUID => Ok(me.real.lock().uid as u64),
        sys::GETGID => Ok(me.real.lock().gid as u64),
        sys::GETEUID => Ok(cred(&me).uid as u64),
        sys::GETEGID => Ok(cred(&me).gid as u64),
        sys::SETUID | sys::SETGID => {
            // No saved ids. A process whose effective user is root may become anyone: real and
            // effective id both change, and it cannot return. (So drop the group before the
            // user.) Anyone else may only make the effective id equal to the real one, which
            // is how a set-user-id program gives up its privilege.
            let id = u32::try_from(a[0]).map_err(|_| Errno::Inval)?;
            let setuid = num == sys::SETUID;
            let mut eff = me.cred.lock();
            let mut real = me.real.lock();
            if eff.is_root() {
                if setuid { (eff.uid, real.uid) = (id, id) } else { (eff.gid, real.gid) = (id, id) }
                return Ok(0);
            }
            let (e, r) = if setuid { (&mut eff.uid, real.uid) } else { (&mut eff.gid, real.gid) };
            if id != r && id != *e {
                return Err(Errno::Perm);
            }
            *e = id;
            Ok(0)
        }
        sys::CHMOD => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            vfs::chmod(cred(&me), &cwd, &path, a[2] as u32).map(|_| 0)
        }
        sys::CHOWN => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            vfs::chown(cred(&me), &cwd, &path, a[2] as u32, a[3] as u32).map(|_| 0)
        }
        sys::FCHMOD => {
            let f = me.handles.lock().get(a[0] as u32)?;
            vfs::fchmod(cred(&me), &f, a[1] as u32).map(|_| 0)
        }
        sys::FCHOWN => {
            let f = me.handles.lock().get(a[0] as u32)?;
            vfs::fchown(cred(&me), &f, a[1] as u32, a[2] as u32).map(|_| 0)
        }
        sys::FTRUNCATE => {
            let f = me.handles.lock().get(a[0] as u32)?;
            vfs::ftruncate(&f, a[1]).map(|_| 0)
        }
        sys::UTIMES => {
            let path = usercopy::string_from_user(a[0], a[1])?;
            let cwd = me.cwd.lock().clone();
            vfs::utimes(cred(&me), &cwd, &path, a[2], a[3], a[4]).map(|_| 0)
        }
        sys::FUTIMES => {
            let f = me.handles.lock().get(a[0] as u32)?;
            vfs::futimes(cred(&me), &f, a[1], a[2]).map(|_| 0)
        }
        sys::FLOCK => {
            let f = me.handles.lock().get(a[0] as u32)?;
            vfs::flock_handle(&f, a[1] as u32).map(|_| 0)
        }
        sys::FCNTL => sys_fcntl(&me, a[0] as u32, a[1], a[2]),
        sys::POLL => sys_poll(a[0], a[1], a[2] as i64),
        sys::SETPGID => crate::proc::setpgid(&me, a[0], a[1]).map(|_| 0),
        sys::GETPGID => {
            let p = if a[0] == 0 { me.clone() } else { crate::proc::get(a[0]).ok_or(Errno::Srch)? };
            Ok(p.pgid.load(core::sync::atomic::Ordering::Relaxed))
        }
        sys::SETSID => crate::proc::setsid(&me),
        sys::TCSETPGRP => {
            if a[1] == 0 {
                return Err(Errno::Inval);
            }
            me.handles.lock().get(a[0] as u32)?.tcsetpgrp(a[1]).map(|_| 0)
        }
        sys::TCGETPGRP => me.handles.lock().get(a[0] as u32)?.tcgetpgrp(),
        sys::TCGETATTR => {
            let t = me.handles.lock().get(a[0] as u32)?.termios()?;
            usercopy::write_struct(a[1], &t).map(|_| 0)
        }
        sys::TCSETATTR => {
            let t: abi::Termios = usercopy::read_struct(a[1])?;
            let f = me.handles.lock().get(a[0] as u32)?;
            f.set_termios(&t).map(|_| 0)
        }
        sys::TCGETWINSIZE => {
            let w = me.handles.lock().get(a[0] as u32)?.winsize()?;
            usercopy::write_struct(a[1], &w).map(|_| 0)
        }
        sys::TCSETWINSIZE => {
            let w: abi::WinSize = usercopy::read_struct(a[1])?;
            let f = me.handles.lock().get(a[0] as u32)?;
            f.set_winsize(&w).map(|_| 0)
        }
        sys::PIPE2 => {
            if a[1] as u32 & !abi::open::NONBLOCK != 0 || a[2] > (1 << 20) {
                return Err(Errno::Inval);
            }
            let (r, w) = vfs::pipe::create_with(a[1] as u32, a[2] as usize);
            let mut h = me.handles.lock();
            let rh = h.alloc(r)?;
            let wh = match h.alloc(w) {
                Ok(x) => x,
                Err(e) => {
                    let _ = h.close(rh);
                    return Err(e);
                }
            };
            drop(h);
            usercopy::write_struct(a[0], &[rh, wh])?;
            Ok(0)
        }
        sys::SIGNAL => {
            let sig = u32::try_from(a[1]).map_err(|_| Errno::Inval)?;
            let target = a[0] as i64;
            if target > 0 {
                crate::proc::send_signal_from(&me, target as u64, sig).map(|_| 0)
            } else if target < 0 {
                if sig > 63 {
                    return Err(Errno::Inval);
                }
                crate::proc::signal_group_from(&me, target.unsigned_abs(), sig).map(|_| 0)
            } else {
                Err(Errno::Inval)
            }
        }
        sys::SPAWN2 => {
            let sa2: abi::SpawnArgs2 = usercopy::read_struct(a[0])?;
            sys_spawn_common(&me, sa2.base, Some((sa2.cwd as u64, sa2.cwd_len as u64)), sa2.flags, sa2.pgid as u64)
        }
        sys::OPENPTY => {
            let (m, s) = vfs::pty::open_pair();
            let mut h = me.handles.lock();
            let mh = h.alloc(m)?;
            let sh = match h.alloc(s) {
                Ok(x) => x,
                Err(e) => {
                    let _ = h.close(mh);
                    return Err(e);
                }
            };
            drop(h);
            usercopy::write_struct(a[0], &[mh, sh])?;
            Ok(0)
        }
        sys::START_INFO => {
            let info = *me.start.lock();
            let size = core::mem::size_of::<abi::StartInfo>();
            // SAFETY: StartInfo is plain repr(C) data.
            let bytes = unsafe { core::slice::from_raw_parts(&info as *const _ as *const u8, size) };
            usercopy::copy_to_user(a[0], &bytes[..size.min(a[1] as usize)])?;
            Ok(size as u64)
        }
        sys::EXE_PATH => {
            let exe = me.exe.lock().clone();
            if exe.is_empty() {
                return Err(Errno::NoEnt);
            }
            if (a[1] as usize) < exe.len() {
                return Err(Errno::Range);
            }
            usercopy::copy_to_user(a[0], exe.as_bytes())?;
            Ok(exe.len() as u64)
        }
        sys::GETPPID => Ok(me.ppid.load(core::sync::atomic::Ordering::Relaxed)),
        sys::NCPUS => Ok(crate::percpu::online_count().max(1) as u64),
        sys::GETTID => Ok(crate::sched::current().id),
        sys::SIGIGNORE => Ok(crate::signal::set_ignored_mask(&me, a[0])),
        sys::SIGACTION => crate::signal::sys_sigaction(&me, a[0], a[1], a[2]),
        sys::SIGPROCMASK => crate::signal::sys_sigprocmask(&me, a[0], a[1], a[2]),
        sys::SIGSUSPEND => crate::signal::sys_sigsuspend(&me, a[0]),
        sys::SIGPENDING => crate::signal::sys_sigpending(&me, a[0]),
        sys::TKILL => crate::signal::send_thread(&me, a[0], u32::try_from(a[1]).map_err(|_| Errno::Inval)?).map(|_| 0),
        sys::POWER => {
            if !cred(&me).is_root() {
                return Err(Errno::Perm);
            }
            if a[0] != abi::power::OFF && a[0] != abi::power::REBOOT {
                return Err(Errno::Inval);
            }
            let pid = me.pid;
            crate::power::shutdown(a[0], pid)
        }
        sys::SOCKET..=sys::NETIF_CONFIG => crate::net::syscalls::dispatch(&me, num, a),
        sys::SOCKETPAIR..=sys::EVENTFD => crate::ipc::dispatch(&me, num, a),
        _ => Err(Errno::NoSys),
    }
}

fn sys_write(me: &Proc, fd: u64, buf: u64, len: u64) -> SysResult {
    let file = me.handles.lock().get(fd as u32)?;
    if let Some(max) = file.message_size() {
        // One write is one message.
        if len > max as u64 {
            return Err(Errno::MsgSize);
        }
        let mut data = alloc::vec![0u8; len as usize];
        usercopy::copy_from_user(buf, &mut data)?;
        return file.write(&data).map(|n| n as u64);
    }
    let mut done = 0u64;
    let mut chunk = [0u8; 2048];
    while done < len {
        let n = (len - done).min(chunk.len() as u64) as usize;
        usercopy::copy_from_user(buf + done, &mut chunk[..n])?;
        let w = match file.write(&chunk[..n]) {
            Ok(w) => w,
            Err(e) if done > 0 => {
                let _ = e;
                break;
            }
            Err(e) => return Err(e),
        };
        done += w as u64;
        if w < n {
            break;
        }
    }
    Ok(done)
}

fn sys_read(me: &Proc, fd: u64, buf: u64, len: u64) -> SysResult {
    let file = me.handles.lock().get(fd as u32)?;
    let most = file.message_size().unwrap_or(16 * 1024);
    let mut tmp = alloc::vec![0u8; len.min(most as u64) as usize];
    let n = file.read(&mut tmp)?;
    usercopy::copy_to_user(buf, &tmp[..n])?;
    Ok(n as u64)
}

fn read_str_array(ptr: u64, count: usize) -> Result<Vec<String>, Errno> {
    if count > 256 {
        return Err(Errno::Inval);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let r: abi::StrRef = usercopy::read_struct(ptr + (i * core::mem::size_of::<abi::StrRef>()) as u64)?;
        out.push(usercopy::string_from_user(r.ptr as u64, r.len as u64)?);
    }
    Ok(out)
}

fn sys_spawn(me: &Proc, args_ptr: u64) -> SysResult {
    let sa: abi::SpawnArgs = usercopy::read_struct(args_ptr)?;
    sys_spawn_common(me, sa, None, 0, 0)
}

/// `spawn` and `spawn2`. `extra` = (cwd ptr, len) of `spawn2`; `flags` are `abi::spawn2` bits.
fn sys_spawn_common(me: &Proc, sa: abi::SpawnArgs, extra: Option<(u64, u64)>, flags: u32, pgid: u64) -> SysResult {
    use core::sync::atomic::Ordering;
    if flags & !(abi::spawn2::PGROUP | abi::spawn2::FOREGROUND | abi::spawn2::INHERIT) != 0 {
        return Err(Errno::Inval);
    }
    let path = usercopy::string_from_user(sa.path as u64, sa.path_len as u64)?;
    let argv = read_str_array(sa.argv as u64, sa.argc)?;
    let envp = read_str_array(sa.envp as u64, sa.envc)?;
    if sa.nhandles > 64 {
        return Err(Errno::Inval);
    }
    let mut handles = if flags & abi::spawn2::INHERIT != 0 { me.handles.lock().inheritable() } else { Vec::new() };
    for i in 0..sa.nhandles {
        let pair: [u32; 2] = usercopy::read_struct(sa.handles as u64 + (i * 8) as u64)?;
        handles.push((pair[1], me.handles.lock().get(pair[0])?));
    }
    let mut cwd = me.cwd.lock().clone();
    if let Some((ptr, len)) = extra.filter(|e| e.1 != 0) {
        let dir = usercopy::string_from_user(ptr, len)?;
        if vfs::resolve(cred(me), &cwd, &dir)?.kind() != abi::FileKind::Dir {
            return Err(Errno::NotDir);
        }
        let comps = vfspath::normalize(&cwd, &dir).map_err(|_| Errno::Inval)?;
        cwd = vfspath::join(&comps);
    }
    let (inode, canon) = vfs::open_exec(cred(me), &cwd_of(me), &path)?;
    let child_cred = crate::proc::exec_cred(cred(me), &*inode);
    let real = *me.real.lock();
    let image = crate::proc::FileImage(inode, canon);
    let name = path.rsplit('/').next().unwrap_or(&path);
    let group = if flags & abi::spawn2::PGROUP != 0 { Some(pgid) } else { None };
    let stdin = handles.iter().rev().find(|(h, _)| *h == 0).map(|(_, f)| f.clone());
    let child = crate::proc::spawn_as(
        &image,
        crate::proc::SpawnSpec { name, args: &argv, env: &envp, ppid: me.pid, cwd, cred: child_cred, handles },
        group,
        real,
    )?;
    if flags & abi::spawn2::FOREGROUND != 0 {
        if let Some(f) = stdin {
            let _ = f.tcsetpgrp(child.pgid.load(Ordering::Relaxed));
        }
    }
    Ok(child.pid)
}

/// A copy of the caller's working directory. Use this (or a `let`) rather than
/// `&cwd_of(&me)` inside a call: that guard would live to the end of the statement,
/// holding the spin lock across the filesystem call (which may block).
fn cwd_of(me: &Proc) -> String {
    me.cwd.lock().clone()
}

fn sys_fcntl(me: &Proc, h: u32, cmd: u64, arg: u64) -> SysResult {
    use abi::fcntl::*;
    match cmd {
        DUPFD => {
            let mut t = me.handles.lock();
            let f = t.get(h)?;
            Ok(t.alloc_from(u32::try_from(arg).map_err(|_| Errno::Inval)?, f)? as u64)
        }
        GETFD => Ok(me.handles.lock().flags(h)? as u64),
        SETFD => me.handles.lock().set_flags(h, (arg & CLOEXEC) as u32).map(|_| 0),
        GETFL => Ok(me.handles.lock().get(h)?.status_flags() as u64),
        SETFL => me.handles.lock().get(h)?.set_status_flags(arg as u32).map(|_| 0),
        GETPIPE_SZ => Ok(me.handles.lock().get(h)?.pipe_size()? as u64),
        SETPIPE_SZ => Ok(me.handles.lock().get(h)?.set_pipe_size(arg as usize)? as u64),
        _ => Err(Errno::Inval),
    }
}

/// `poll`: scan the entries; if none is ready, sleep until a pollable object changes state.
fn sys_poll(ptr: u64, count: u64, timeout_ms: i64) -> SysResult {
    use abi::poll::*;
    if count > vfs::MAX_HANDLES as u64 {
        return Err(Errno::Inval);
    }
    let me = crate::proc::current().ok_or(Errno::Srch)?;
    let size = core::mem::size_of::<abi::PollFd>() as u64;
    let mut fds: Vec<abi::PollFd> = Vec::new();
    for i in 0..count {
        fds.push(usercopy::read_struct(ptr + i * size)?);
    }
    let files: Vec<Option<Arc<dyn vfs::FileOps>>> = {
        let t = me.handles.lock();
        fds.iter().map(|f| u32::try_from(f.handle).ok().and_then(|h| t.get(h).ok())).collect()
    };
    drop(me);
    let scan = |fds: &mut [abi::PollFd]| -> usize {
        let mut n = 0;
        for (fd, f) in fds.iter_mut().zip(&files) {
            fd.revents = match f {
                Some(f) => f.poll(fd.events) & (fd.events | ERR | HUP),
                None if fd.handle < 0 => 0,
                None => NVAL,
            };
            n += usize::from(fd.revents != 0);
        }
        n
    };
    let deadline = if timeout_ms < 0 { u64::MAX } else { crate::time::ticks() + (timeout_ms as u64).div_ceil(10) };
    let mut ready = scan(&mut fds);
    while ready == 0 && timeout_ms != 0 {
        let r = vfs::POLL_WQ.wait_until_deadline(
            || fds.iter().zip(&files).any(|(fd, f)| match f {
                Some(f) => f.poll(fd.events) & (fd.events | ERR | HUP) != 0,
                None => fd.handle >= 0,
            }),
            deadline,
        );
        match r {
            crate::sync::WaitResult::Killed => return Err(Errno::Intr),
            crate::sync::WaitResult::TimedOut => break,
            crate::sync::WaitResult::Ready => {}
        }
        ready = scan(&mut fds);
    }
    for (i, fd) in fds.iter().enumerate() {
        usercopy::write_struct(ptr + i as u64 * size, fd)?;
    }
    Ok(ready as u64)
}

fn sys_mmap(me: &Proc, a: [u64; 6]) -> SysResult {
    let [handle, offset, len, prot, flags, hint] = a;
    let prot = prot as u32;
    if len == 0 || len > (1 << 40) || offset % 4096 != 0 || prot & !(7 | abi::prot::FIXED) != 0 {
        return Err(Errno::Inval);
    }
    let shared = flags as u32 & abi::mmap::SHARED != 0;
    let file = me.handles.lock().get(handle as u32)?;
    let (inode, oflags) = file.mapping().ok_or(Errno::NoSys)?;
    if oflags & abi::open::READ == 0 {
        return Err(Errno::Acces);
    }
    // Shared writable mappings need the file open for writing; private ones copy on write.
    if shared && prot & abi::prot::WRITE != 0 && oflags & abi::open::WRITE == 0 {
        return Err(Errno::Acces);
    }
    let len = mm::align_up(len, 4096);
    let map = crate::pagecache::FileMap {
        file: crate::pagecache::file_for(&inode),
        off: offset,
        shared,
        max_prot: abi::prot::READ | abi::prot::EXEC | if shared && oflags & abi::open::WRITE == 0 { 0 } else { abi::prot::WRITE },
    };
    let mut vmas = me.vmas.lock();
    let base = me.make_room(&mut vmas, len, prot, hint)?;
    vmas.insert(base, len, prot & !abi::prot::FIXED, crate::umem::Back::File(map)).map_err(|_| Errno::Inval)?;
    Ok(base)
}
