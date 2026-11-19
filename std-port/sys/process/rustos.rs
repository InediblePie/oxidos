//! Processes via the `spawn`/`wait`/`kill` syscalls. `Command` never forks; `exec` (replace
//! this program) is available through `std::os::rustos::process::CommandExt`.
use super::env::{CommandEnv, CommandEnvs, CommandResolvedEnvs};
pub use crate::ffi::OsString as EnvKey;
use crate::ffi::{OsStr, OsString};
use crate::num::NonZero;
use crate::path::Path;
use crate::process::StdioPipes;
use crate::sys::fs::File;
use crate::sys::pal::abi::{self, sys};
use crate::sys::pal::call;
use crate::sys::pal::handle::Handle;
use crate::sys::pipe::{self, Pipe};
use crate::{fmt, io};

pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env: CommandEnv,
    cwd: Option<OsString>,
    pgroup: Option<u32>,
    foreground: bool,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
}

#[derive(Debug)]
pub enum Stdio {
    Inherit,
    Null,
    MakePipe,
    ParentStdout,
    ParentStderr,
    Handle(Handle),
}

impl Command {
    pub fn new(program: &OsStr) -> Command {
        Command {
            program: program.to_owned(),
            args: vec![program.to_owned()],
            env: Default::default(),
            cwd: None,
            pgroup: None,
            foreground: false,
            stdin: None,
            stdout: None,
            stderr: None,
        }
    }

    pub fn arg(&mut self, arg: &OsStr) {
        self.args.push(arg.to_owned());
    }

    /// Replace `argv[0]` (what the program sees as its own name), e.g. `-sh` for a login shell.
    pub fn arg0(&mut self, arg: &OsStr) {
        self.args[0] = arg.to_owned();
    }

    /// Replace the calling program with this command (`exec`): same process, same handles.
    /// The stdio settings are not applied. Returns only on failure.
    pub fn exec(&mut self) -> io::Error {
        let env = self.env.capture();
        let path = resolve_program(self.program.as_encoded_bytes(), env.get(OsStr::new("PATH")).map(|v| v.as_encoded_bytes()));
        let argv: Vec<abi::StrRef> =
            self.args.iter().map(|a| abi::StrRef { ptr: a.as_encoded_bytes().as_ptr(), len: a.len() }).collect();
        let env_strings: Vec<Vec<u8>> = env
            .into_iter()
            .map(|(k, v)| {
                let mut s = k.as_encoded_bytes().to_vec();
                s.push(b'=');
                s.extend_from_slice(v.as_encoded_bytes());
                s
            })
            .collect();
        let envp: Vec<abi::StrRef> = env_strings.iter().map(|s| abi::StrRef { ptr: s.as_ptr(), len: s.len() }).collect();
        if let Some(cwd) = &self.cwd {
            let c = cwd.as_encoded_bytes();
            if let Err(e) = call::raw(sys::CHDIR, [c.as_ptr() as u64, c.len() as u64, 0, 0, 0, 0]) {
                return e;
            }
        }
        // Buffered output must not be lost with the old program image.
        let _ = io::Write::flush(&mut io::stdout());
        match call::raw(sys::EXEC, [path.as_ptr() as u64, path.len() as u64, argv.as_ptr() as u64, argv.len() as u64, envp.as_ptr() as u64, envp.len() as u64]) {
            Err(e) => e,
            Ok(_) => io::Error::other("exec returned"),
        }
    }

    pub fn env_mut(&mut self) -> &mut CommandEnv {
        &mut self.env
    }

    /// Put the child in process group `pgroup` (0 = a new group led by the child).
    pub fn pgroup(&mut self, pgroup: u32) {
        self.pgroup = Some(pgroup);
    }

    /// Make the child's group the foreground group of the terminal on its stdin.
    pub fn foreground(&mut self) {
        self.foreground = true;
    }

    pub fn cwd(&mut self, dir: &OsStr) {
        self.cwd = Some(dir.to_owned());
    }

    pub fn stdin(&mut self, stdin: Stdio) {
        self.stdin = Some(stdin);
    }

    pub fn stdout(&mut self, stdout: Stdio) {
        self.stdout = Some(stdout);
    }

    pub fn stderr(&mut self, stderr: Stdio) {
        self.stderr = Some(stderr);
    }

    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    pub fn get_args(&self) -> CommandArgs<'_> {
        let mut iter = self.args.iter();
        iter.next();
        CommandArgs { iter }
    }

    pub fn get_envs(&self) -> CommandEnvs<'_> {
        self.env.iter()
    }

    pub fn get_env_clear(&self) -> bool {
        self.env.does_clear()
    }

    pub fn get_resolved_envs(&self) -> CommandResolvedEnvs {
        CommandResolvedEnvs::new(self.env.capture())
    }

    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_ref().map(|cs| Path::new(cs))
    }

    /// Resolve `stdio` for child fd `child_fd`. Returns the handle the child receives and, for
    /// `MakePipe`, the parent's end.
    fn setup(
        stdio: Stdio,
        child_fd: u32,
    ) -> io::Result<(Option<Handle>, Option<Pipe>, Option<u32>)> {
        // (owned handle for the child, parent's pipe end, borrowed parent fd to pass through)
        Ok(match stdio {
            Stdio::Inherit => (None, None, Some(child_fd)),
            Stdio::ParentStdout => (None, None, Some(1)),
            Stdio::ParentStderr => (None, None, Some(2)),
            Stdio::Handle(h) => (Some(h), None, None),
            Stdio::Null => {
                let path = b"/dev/null";
                let flags = if child_fd == 0 { abi::open::READ } else { abi::open::WRITE };
                let fd = call::raw(sys::OPEN, [path.as_ptr() as u64, path.len() as u64, flags as u64, 0, 0, 0])?;
                (Some(Handle::from_raw(fd as u32)), None, None)
            }
            Stdio::MakePipe => {
                let (r, w) = pipe::pipe()?;
                if child_fd == 0 {
                    (Some(r.into_handle()), Some(w), None)
                } else {
                    (Some(w.into_handle()), Some(r), None)
                }
            }
        })
    }

    pub fn spawn(&mut self, default: Stdio, needs_stdin: bool) -> io::Result<(Process, StdioPipes)> {
        let default_in = if needs_stdin { default_clone(&default) } else { Stdio::Null };
        let slots = [
            (0u32, self.stdin.take().unwrap_or(default_in)),
            (1u32, self.stdout.take().unwrap_or_else(|| default_clone(&default))),
            (2u32, self.stderr.take().unwrap_or_else(|| default_clone(&default))),
        ];
        let mut keep = Vec::new(); // handles that must outlive the spawn call
        let mut pairs: Vec<[u32; 2]> = Vec::new();
        let mut pipes = StdioPipes { stdin: None, stdout: None, stderr: None };
        for (child_fd, stdio) in slots {
            let (own, parent_end, passthrough) = Self::setup(stdio, child_fd)?;
            if let Some(h) = own {
                pairs.push([h.raw(), child_fd]);
                keep.push(h);
            } else if let Some(p) = passthrough {
                pairs.push([p, child_fd]);
            }
            match (child_fd, parent_end) {
                (0, p) => pipes.stdin = p,
                (1, p) => pipes.stdout = p,
                (_, p) => pipes.stderr = p,
            }
        }

        let env = self.env.capture();
        let path = resolve_program(self.program.as_encoded_bytes(), env.get(OsStr::new("PATH")).map(|v| v.as_encoded_bytes()));
        let argv: Vec<abi::StrRef> =
            self.args.iter().map(|a| abi::StrRef { ptr: a.as_encoded_bytes().as_ptr(), len: a.len() }).collect();
        let env_strings: Vec<Vec<u8>> = env
            .into_iter()
            .map(|(k, v)| {
                let mut s = k.as_encoded_bytes().to_vec();
                s.push(b'=');
                s.extend_from_slice(v.as_encoded_bytes());
                s
            })
            .collect();
        let envp: Vec<abi::StrRef> = env_strings.iter().map(|s| abi::StrRef { ptr: s.as_ptr(), len: s.len() }).collect();
        let args = abi::SpawnArgs {
            path: path.as_ptr(),
            path_len: path.len(),
            argv: argv.as_ptr(),
            argc: argv.len(),
            envp: envp.as_ptr(),
            envc: envp.len(),
            handles: pairs.as_ptr(),
            nhandles: pairs.len(),
        };
        let cwd = self.cwd.as_ref().map(|c| c.as_encoded_bytes().to_vec());
        let pid = if cwd.is_none() && self.pgroup.is_none() && !self.foreground {
            call::raw(sys::SPAWN, [&args as *const _ as u64, 0, 0, 0, 0, 0])?
        } else {
            let mut flags = 0;
            if self.pgroup.is_some() {
                flags |= abi::spawn2::PGROUP;
            }
            if self.foreground {
                flags |= abi::spawn2::FOREGROUND;
            }
            let args2 = abi::SpawnArgs2 {
                base: args,
                cwd: cwd.as_ref().map_or(crate::ptr::null(), |c| c.as_ptr()),
                cwd_len: cwd.as_ref().map_or(0, |c| c.len()),
                flags,
                pgid: self.pgroup.unwrap_or(0),
            };
            call::raw(sys::SPAWN2, [&args2 as *const _ as u64, 0, 0, 0, 0, 0])?
        };
        drop(keep); // close the child's ends in the parent
        Ok((Process { pid: pid as u32, status: None }, pipes))
    }
}

fn default_clone(s: &Stdio) -> Stdio {
    match s {
        Stdio::MakePipe => Stdio::MakePipe,
        Stdio::Null => Stdio::Null,
        Stdio::ParentStdout => Stdio::ParentStdout,
        Stdio::ParentStderr => Stdio::ParentStderr,
        _ => Stdio::Inherit,
    }
}

pub fn output(cmd: &mut Command) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut process, mut pipes) = cmd.spawn(Stdio::MakePipe, false)?;
    drop(pipes.stdin.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    match (pipes.stdout.take(), pipes.stderr.take()) {
        (None, None) => {}
        (Some(out), None) => {
            out.read_to_end(&mut stdout)?;
        }
        (None, Some(err)) => {
            err.read_to_end(&mut stderr)?;
        }
        (Some(out), Some(err)) => read_output(out, &mut stdout, err, &mut stderr)?,
    }
    let status = process.wait()?;
    Ok((status, stdout, stderr))
}

impl From<ChildPipe> for Stdio {
    fn from(pipe: ChildPipe) -> Stdio {
        Stdio::Handle(pipe.into_handle())
    }
}

impl From<io::Stdout> for Stdio {
    fn from(_: io::Stdout) -> Stdio {
        Stdio::ParentStdout
    }
}

impl From<io::Stderr> for Stdio {
    fn from(_: io::Stderr) -> Stdio {
        Stdio::ParentStderr
    }
}

impl From<File> for Stdio {
    fn from(file: File) -> Stdio {
        // Hand over a duplicate so the original keeps working if the caller still uses it.
        match file.handle().duplicate() {
            Ok(h) => Stdio::Handle(h),
            Err(_) => Stdio::Null,
        }
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.program)?;
        for arg in &self.args[1..] {
            write!(f, " {:?}", arg)?;
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug, Default)]
pub struct ExitStatus(i32);

impl ExitStatus {
    pub fn from_raw(raw: i32) -> ExitStatus {
        ExitStatus(raw)
    }
    pub fn raw(&self) -> i32 {
        self.0
    }
    pub fn exit_ok(&self) -> Result<(), ExitStatusError> {
        match NonZero::new(self.0) {
            None => Ok(()),
            Some(n) => Err(ExitStatusError(n)),
        }
    }

    pub fn code(&self) -> Option<i32> {
        // Negative statuses mean "killed" (-9 for `kill`).
        (self.0 >= 0).then_some(self.0)
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 >= 0 { write!(f, "exit status: {}", self.0) } else { write!(f, "killed (status {})", self.0) }
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct ExitStatusError(NonZero<i32>);

impl Into<ExitStatus> for ExitStatusError {
    fn into(self) -> ExitStatus {
        ExitStatus(self.0.get())
    }
}

impl ExitStatusError {
    pub fn code(self) -> Option<NonZero<i32>> {
        (self.0.get() >= 0).then_some(self.0)
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct ExitCode(u8);

impl ExitCode {
    pub const SUCCESS: ExitCode = ExitCode(0);
    pub const FAILURE: ExitCode = ExitCode(1);

    pub fn as_i32(&self) -> i32 {
        self.0 as i32
    }
}

impl From<u8> for ExitCode {
    fn from(code: u8) -> Self {
        Self(code)
    }
}

pub struct Process {
    pid: u32,
    status: Option<ExitStatus>,
}

impl Process {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn kill(&mut self) -> io::Result<()> {
        call::raw(sys::KILL, [self.pid as u64, 0, 0, 0, 0, 0]).map(|_| ())
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(s) = self.status {
            return Ok(s);
        }
        loop {
            let mut st: i32 = 0;
            match call::raw(sys::WAIT, [self.pid as u64, &mut st as *mut _ as u64, 0, 0, 0, 0]) {
                Ok(_) => {
                    let s = ExitStatus(st);
                    self.status = Some(s);
                    return Ok(s);
                }
                Err(e) if e.is_interrupted() => {}
                Err(e) => return Err(e),
            }
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(s) = self.status {
            return Ok(Some(s));
        }
        let mut st: i32 = 0;
        match call::raw(sys::WAIT, [self.pid as u64, &mut st as *mut _ as u64, abi::wait::NOHANG, 0, 0, 0])? {
            0 => Ok(None),
            _ => {
                let s = ExitStatus(st);
                self.status = Some(s);
                Ok(Some(s))
            }
        }
    }
}

pub struct CommandArgs<'a> {
    iter: crate::slice::Iter<'a, OsString>,
}

impl<'a> Iterator for CommandArgs<'a> {
    type Item = &'a OsStr;
    fn next(&mut self) -> Option<&'a OsStr> {
        self.iter.next().map(|os| &**os)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<'a> ExactSizeIterator for CommandArgs<'a> {
    fn len(&self) -> usize {
        self.iter.len()
    }
    fn is_empty(&self) -> bool {
        self.iter.is_empty()
    }
}

impl<'a> fmt::Debug for CommandArgs<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter.clone()).finish()
    }
}

pub type ChildPipe = Pipe;

pub fn read_output(out: ChildPipe, stdout: &mut Vec<u8>, err: ChildPipe, stderr: &mut Vec<u8>) -> io::Result<()> {
    // Drain stderr on a helper thread so a chatty child cannot block on a full pipe.
    crate::thread::scope(|s| {
        let h = s.spawn(|| err.read_to_end(stderr));
        let r = out.read_to_end(stdout);
        let r2 = h.join().unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::Other)));
        r.and(r2).map(|_| ())
    })
}

pub fn getpid() -> u32 {
    call::getpid() as u32
}

/// Search path used when the environment has no `PATH`.
const DEFAULT_PATH: &[u8] = b"/bin:/usr/bin";

/// `execvp`-style lookup: a program name with a slash is used as given; a bare name is searched
/// in the child's `PATH` (the parent's unless the command changes it; `DEFAULT_PATH` if neither
/// has one). An empty entry means the current directory. If nothing matches, the first candidate
/// is returned so that spawning fails with "not found".
fn resolve_program(prog: &[u8], path: Option<&[u8]>) -> Vec<u8> {
    if prog.contains(&b'/') {
        return prog.to_vec();
    }
    let mut first = None;
    for dir in path.unwrap_or(DEFAULT_PATH).split(|&b| b == b':') {
        let mut cand = if dir.is_empty() { b".".to_vec() } else { dir.to_vec() };
        cand.push(b'/');
        cand.extend_from_slice(prog);
        // SAFETY: built from the bytes of OS strings.
        let p = unsafe { OsStr::from_encoded_bytes_unchecked(&cand) };
        if crate::fs::metadata(p).is_ok_and(|m| m.is_file()) {
            return cand;
        }
        first.get_or_insert(cand);
    }
    first.unwrap_or_else(|| prog.to_vec())
}
