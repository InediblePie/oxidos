//! The executor: runs the syntax tree from `shlang` with processes, pipes and files.
//!
//! External commands are started with `spawn` (cheap: no copy of the shell). Everything that
//! has to run *as the shell* but in another process (a builtin or loop inside a pipeline, a
//! `( subshell )`, `$(command substitution)`, a compound command in the background) uses
//! `fork`.

use alloc::{collections::BTreeMap, format, rc::Rc, string::String, vec, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};
use libsys::abi::{Errno, FileKind};
use libsys::io::{self, open};
use libsys::{eprintln, println};
use shlang::{AndOr, Cmd, Item, List, ParseError, Pipeline, Redir, RedirKind, Word};

/// Set by the SIGINT handler: Ctrl-C arrived while the shell itself was in the foreground.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub extern "C" fn on_sigint(_sig: u64) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub struct Var {
    pub value: String,
    pub exported: bool,
}

/// Why the commands being run should stop early.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    None,
    Break(u32),
    Continue(u32),
    Return,
    Exit,
    /// Ctrl-C at the prompt's level: back to the prompt.
    Interrupt,
}

pub struct Job {
    pub id: u32,
    pub pids: Vec<u64>,
}

pub struct Shell {
    pub vars: BTreeMap<String, Var>,
    pub funcs: BTreeMap<String, Rc<Cmd>>,
    pub aliases: BTreeMap<String, String>,
    /// Positional parameters and `$0`.
    pub args: Vec<String>,
    pub name: String,
    pub status: i32,
    pub last_bg: u64,
    pub flow: Flow,
    pub loops: u32,
    pub func_depth: u32,
    pub jobs: Vec<Job>,
    /// An interactive shell on a terminal: every job gets its own process group and the
    /// terminal while it runs in the foreground. `tty` is our handle to that terminal.
    pub job_control: bool,
    pub tty: u32,
    pub pgid: u64,
    /// The terminal modes to return to after each foreground job.
    pub sane: Option<libsys::abi::Termios>,
    /// The line editor (and with it the command history) of an interactive shell.
    pub editor: lineedit::Editor,
}

/// A simple command after expansion.
pub struct Simple {
    pub argv: Vec<String>,
    pub assigns: Vec<(String, String)>,
    pub kind: Kind,
}

pub enum Kind {
    /// Only assignments (and redirections).
    Empty,
    Builtin,
    Func(Rc<Cmd>),
    External,
}

/// A handle changed by a redirection, to undo it: (handle, where its old value was parked).
type Saved = Vec<(u32, Option<u32>)>;

pub fn describe(e: Errno) -> &'static str {
    e.name()
}

impl shlang::Env for Shell {
    fn var(&self, name: &str) -> Option<String> {
        match name {
            "?" => Some(format!("{}", self.status)),
            "!" => Some(format!("{}", self.last_bg)),
            "$" => Some(format!("{}", libsys::getpid())),
            "#" => Some(format!("{}", self.args.len())),
            "0" => Some(self.name.clone()),
            n if n.as_bytes()[0].is_ascii_digit() => n.parse::<usize>().ok().and_then(|i| self.args.get(i - 1).cloned()),
            _ => self.vars.get(name).map(|v| v.value.clone()),
        }
    }
    fn set_var(&mut self, name: &str, value: &str) {
        self.set(name, value);
    }
    fn positional(&self) -> Vec<String> {
        self.args.clone()
    }
    fn command_output(&mut self, src: &str) -> String {
        self.capture(src)
    }
    fn home(&self, user: &str) -> Option<String> {
        if user.is_empty() {
            return self.get("HOME").map(String::from);
        }
        let text = io::read_file("/etc/passwd").ok()?;
        accounts::parse_passwd(&String::from_utf8_lossy(&text)).into_iter().find(|u| u.name == user).map(|u| u.home)
    }
    fn read_dir(&self, path: &str) -> Option<Vec<String>> {
        Some(io::list_dir(path).ok()?.into_iter().map(|(n, _)| n).collect())
    }
}

impl Shell {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(|v| v.value.as_str())
    }

    pub fn set(&mut self, name: &str, value: &str) {
        match self.vars.get_mut(name) {
            Some(v) => v.value = value.into(),
            None => {
                self.vars.insert(name.into(), Var { value: value.into(), exported: false });
            }
        }
    }

    pub fn export(&mut self, name: &str, value: Option<&str>) {
        let v = self.vars.entry(name.into()).or_insert(Var { value: String::new(), exported: true });
        v.exported = true;
        if let Some(value) = value {
            v.value = value.into();
        }
    }

    /// The environment for a child: exported variables plus `extra` (`NAME=value cmd`).
    fn child_env(&self, extra: &[(String, String)]) -> Vec<String> {
        let mut env: Vec<String> =
            self.vars.iter().filter(|(k, v)| v.exported && !extra.iter().any(|(e, _)| e == *k)).map(|(k, v)| format!("{k}={}", v.value)).collect();
        env.extend(extra.iter().map(|(k, v)| format!("{k}={v}")));
        env
    }

    /// Full path of the program `name`: as given if it contains a `/`, else the first
    /// executable file of that name in `$PATH`.
    pub fn find_program(&self, name: &str) -> Option<String> {
        if name.contains('/') {
            return Some(name.into());
        }
        let path = self.get("PATH").unwrap_or(crate::DEFAULT_PATH);
        path.split(':').filter(|d| !d.is_empty()).map(|d| format!("{}/{name}", d.trim_end_matches('/'))).find(|p| is_executable(p))
    }

    // ---- running text ---------------------------------------------------------------------

    /// Run a script: `text` is parsed and run one complete command at a time, so an earlier
    /// command can change what a later line means (`cd`, `alias`, `exit`).
    pub fn run_text(&mut self, text: &str) {
        let mut chunk = String::new();
        for line in text.split_inclusive('\n') {
            chunk.push_str(line);
            match shlang::parse(&chunk) {
                Ok(list) => {
                    chunk.clear();
                    self.run_list(&list);
                    if self.flow != Flow::None {
                        return;
                    }
                }
                Err(ParseError::Incomplete) => {}
                Err(ParseError::Syntax(m)) => {
                    eprintln!("sh: syntax error: {m}");
                    self.status = 2;
                    return;
                }
            }
        }
        if !chunk.trim().is_empty() {
            eprintln!("sh: syntax error: unexpected end of file");
            self.status = 2;
        }
    }

    pub fn run_list(&mut self, list: &List) {
        for Item { and_or, background } in list {
            if INTERRUPTED.load(Ordering::Relaxed) && self.job_control {
                self.flow = Flow::Interrupt;
            }
            if self.flow != Flow::None {
                return;
            }
            if *background {
                self.run_background(and_or);
            } else {
                self.status = self.run_and_or(and_or);
            }
        }
    }

    fn run_and_or(&mut self, a: &AndOr) -> i32 {
        let mut st = self.run_pipeline(&a.first, false);
        for (and, p) in &a.rest {
            if self.flow != Flow::None {
                break;
            }
            self.status = st;
            if *and == (st == 0) {
                st = self.run_pipeline(p, false);
            }
        }
        st
    }

    fn run_background(&mut self, a: &AndOr) {
        if a.rest.is_empty() {
            self.run_pipeline(&a.first, true);
            self.status = 0;
            return;
        }
        // `a && b &`: a copy of the shell runs the chain.
        match self.fork_job(0, false) {
            Ok(0) => {
                let st = self.run_and_or(a);
                libsys::exit(st)
            }
            Ok(pid) => self.add_job(vec![pid]),
            Err(e) => eprintln!("sh: fork: {}", describe(e)),
        }
        self.status = 0;
    }

    fn add_job(&mut self, pids: Vec<u64>) {
        let id = self.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
        self.last_bg = *pids.last().unwrap();
        if self.job_control {
            println!("[{id}] {}", self.last_bg);
        } else {
            // Scripts print the pid alone, as before job numbers existed.
            println!("[{}]", self.last_bg);
        }
        self.jobs.push(Job { id, pids });
    }

    /// Collect background jobs that have finished; an interactive shell reports them.
    pub fn reap_jobs(&mut self) {
        let mut done = Vec::new();
        for job in &mut self.jobs {
            job.pids.retain(|&pid| !matches!(io::try_wait(pid), Ok(Some(_)) | Err(_)));
            if job.pids.is_empty() {
                done.push(job.id);
            }
        }
        for id in &done {
            if self.job_control {
                eprintln!("[{id}] done");
            }
        }
        self.jobs.retain(|j| !done.contains(&j.id));
    }

    // ---- processes ------------------------------------------------------------------------

    /// `fork` for a part of the shell that runs as its own job member. In the child (returns
    /// 0) the shell stops being interactive: commands it starts stay in its process group.
    /// `group` is the job's process group (0: the child starts one).
    fn fork_job(&mut self, group: u64, foreground: bool) -> Result<u64, Errno> {
        let job_control = self.job_control;
        match io::fork()? {
            0 => {
                if job_control {
                    let _ = io::setpgid(0, group);
                    if foreground {
                        if let Ok(g) = io::getpgid(0) {
                            let _ = io::tcsetpgrp(self.tty, g);
                        }
                    }
                    // Ctrl-C ends the job, unlike the interactive shell it was copied from.
                    let _ = io::sigaction(libsys::abi::sig::INT, io::Disposition::Default);
                }
                self.job_control = false;
                self.jobs.clear();
                Ok(0)
            }
            pid => {
                if job_control {
                    let _ = io::setpgid(pid, if group == 0 { pid } else { group });
                }
                Ok(pid)
            }
        }
    }

    /// Wait for the members of a foreground job; returns the last one's status. Afterwards
    /// the terminal is ours again, in the modes we want.
    fn wait_fg(&mut self, pids: &[u64]) -> i32 {
        let mut last = 0;
        let mut interrupted = false;
        for &pid in pids {
            loop {
                match io::wait(pid) {
                    Ok((_, st)) => {
                        last = st;
                        interrupted |= st == 128 + libsys::abi::sig::INT as i32;
                        break;
                    }
                    Err(Errno::Intr) => continue,
                    Err(_) => break,
                }
            }
        }
        if self.job_control {
            let _ = io::tcsetpgrp(self.tty, self.pgid);
            if let Some(t) = &self.sane {
                let _ = io::tcsetattr(self.tty, t);
            }
            // A job killed by Ctrl-C also ends the loop or list it was part of.
            if interrupted {
                INTERRUPTED.store(true, Ordering::Relaxed);
            }
        }
        last
    }

    /// `$(src)`: run `src` in a copy of the shell and return its output.
    fn capture(&mut self, src: &str) -> String {
        let Ok((r, w)) = io::pipe() else { return String::new() };
        // Not a job of its own: the copy stays in our process group.
        match io::fork() {
            Ok(0) => {
                let _ = io::dup2(w, 1);
                let _ = io::close(r);
                let _ = io::close(w);
                if self.job_control {
                    let _ = io::sigaction(libsys::abi::sig::INT, io::Disposition::Default);
                }
                self.job_control = false;
                self.jobs.clear();
                self.run_text(src);
                libsys::exit(self.status)
            }
            Ok(pid) => {
                let _ = io::close(w);
                let out = io::read_to_end(r).unwrap_or_default();
                let _ = io::close(r);
                self.status = self.wait_fg(&[pid]);
                String::from_utf8_lossy(&out).into_owned()
            }
            Err(e) => {
                eprintln!("sh: fork: {}", describe(e));
                let _ = io::close(r);
                let _ = io::close(w);
                String::new()
            }
        }
    }

    // ---- redirections ---------------------------------------------------------------------

    fn open_target(&mut self, r: &Redir) -> Result<Option<u32>, ()> {
        let target = match shlang::expand_word(&r.target, self) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("sh: {e}");
                return Err(());
            }
        };
        let flags = match r.kind {
            RedirKind::In => open::READ,
            RedirKind::Out => open::WRITE | open::CREATE | open::TRUNC,
            RedirKind::Append => open::WRITE | open::CREATE | open::APPEND,
            RedirKind::Dup => {
                if target == "-" {
                    return Ok(None);
                }
                return match target.parse::<u32>() {
                    Ok(n) => Ok(Some(n)),
                    Err(_) => {
                        eprintln!("sh: {target}: bad handle number");
                        Err(())
                    }
                };
            }
        };
        match io::open(&target, flags) {
            Ok(h) => Ok(Some(h)),
            Err(e) => {
                eprintln!("sh: {target}: {}", describe(e));
                Err(())
            }
        }
    }

    /// Apply redirections to the shell's own handles (for builtins and compound commands);
    /// `restore` undoes them.
    pub fn redirect(&mut self, redirs: &[Redir]) -> Result<Saved, ()> {
        let mut saved: Saved = Vec::new();
        for r in redirs {
            let src = match self.open_target(r) {
                Ok(s) => s,
                Err(()) => {
                    self.restore(saved);
                    return Err(());
                }
            };
            saved.push((r.fd, io::dup_above(r.fd, 10).ok()));
            match src {
                Some(h) => {
                    if io::dup2(h, r.fd).is_err() {
                        eprintln!("sh: {h}: bad handle");
                        self.restore(saved);
                        return Err(());
                    }
                    if r.kind != RedirKind::Dup {
                        let _ = io::close(h);
                    }
                }
                None => {
                    let _ = io::close(r.fd);
                }
            }
        }
        Ok(saved)
    }

    pub fn restore(&mut self, saved: Saved) {
        for (fd, old) in saved.into_iter().rev() {
            match old {
                Some(s) => {
                    let _ = io::dup2(s, fd);
                    let _ = io::close(s);
                }
                None => {
                    let _ = io::close(fd);
                }
            }
        }
    }

    /// Run `f` with the redirections in effect.
    fn with_redirs(&mut self, redirs: &[Redir], f: impl FnOnce(&mut Shell) -> i32) -> i32 {
        if redirs.is_empty() {
            return f(self);
        }
        match self.redirect(redirs) {
            Ok(saved) => {
                let st = f(self);
                self.restore(saved);
                st
            }
            Err(()) => 1,
        }
    }

    // ---- commands -------------------------------------------------------------------------

    /// Expand a simple command and decide what kind of thing it names.
    fn resolve(&mut self, assigns: &[(String, Word)], words: &[Word]) -> Result<Simple, i32> {
        let fail = |_: &Shell, e: String| {
            eprintln!("sh: {e}");
            1
        };
        let mut values = Vec::new();
        for (name, w) in assigns {
            values.push((name.clone(), shlang::expand_word(w, self).map_err(|e| fail(self, e))?));
        }
        let mut argv = shlang::expand_words(words, self).map_err(|e| fail(self, e))?;
        // Aliases: an unquoted first word is replaced by the alias text (itself a simple command).
        let mut seen: Vec<String> = Vec::new();
        while let Some(text) = words.first().and_then(Word::as_plain).and_then(|_| argv.first()).and_then(|a| self.aliases.get(a)).cloned() {
            if seen.contains(&argv[0]) {
                break;
            }
            seen.push(argv[0].clone());
            match shlang::parse(&text).as_deref() {
                Ok([Item { and_or: AndOr { first: Pipeline { cmds, negate: false }, rest }, background: false }]) if rest.is_empty() && cmds.len() == 1 => {
                    let Cmd::Simple { assigns: a, words: w, redirs } = &cmds[0] else { break };
                    if !redirs.is_empty() {
                        break;
                    }
                    for (name, w) in a {
                        values.push((name.clone(), shlang::expand_word(w, self).map_err(|e| fail(self, e))?));
                    }
                    let head = shlang::expand_words(w, self).map_err(|e| fail(self, e))?;
                    argv.splice(0..1, head);
                }
                _ => {
                    eprintln!("sh: alias {}: only simple commands can be aliases", argv[0]);
                    return Err(1);
                }
            }
        }
        let kind = match argv.first() {
            None => Kind::Empty,
            Some(a) => match self.funcs.get(a) {
                Some(f) => Kind::Func(f.clone()),
                None if crate::builtins::is_builtin(a) => Kind::Builtin,
                None => Kind::External,
            },
        };
        Ok(Simple { argv, assigns: values, kind })
    }

    /// Start an external program with `stdin`/`stdout` as its handles 0 and 1 (before its own
    /// redirections). Returns its pid, or the exit status that reports the failure.
    fn spawn(&mut self, s: &Simple, redirs: &[Redir], stdin: u32, stdout: u32, group: Option<u64>, foreground: bool) -> Result<u64, i32> {
        let name = &s.argv[0];
        let Some(path) = self.find_program(name) else {
            eprintln!("sh: {name}: command not found");
            return Err(127);
        };
        // (shell handle, child handle)
        let mut handles: Vec<(u32, u32)> = vec![(stdin, 0), (stdout, 1), (2, 2)];
        let mut opened = Vec::new();
        let mut ok = true;
        for r in redirs {
            let Ok(src) = self.open_target(r) else {
                ok = false;
                break;
            };
            let src = match (src, r.kind) {
                // `2>&1`: whatever the child's handle 1 is at this point.
                (Some(n), RedirKind::Dup) => Some(handles.iter().find(|h| h.1 == n).map_or(n, |h| h.0)),
                (Some(h), _) => {
                    opened.push(h);
                    Some(h)
                }
                (None, _) => None,
            };
            handles.retain(|h| h.1 != r.fd);
            if let Some(h) = src {
                handles.push((h, r.fd));
            }
        }
        // A shell started without some standard handle (no stdin, say) passes on only the
        // ones it has.
        handles.retain(|&(h, _)| io::fstat(h).is_ok());
        let result = if ok { self.spawn_program(&path, &s.argv, &s.assigns, &handles, group, foreground) } else { Err(1) };
        for h in opened {
            let _ = io::close(h);
        }
        result
    }

    fn spawn_program(&mut self, path: &str, argv: &[String], assigns: &[(String, String)], handles: &[(u32, u32)], group: Option<u64>, foreground: bool) -> Result<u64, i32> {
        use libsys::abi::spawn2;
        let env = self.child_env(assigns);
        let env_refs: Vec<&str> = env.iter().map(String::as_str).collect();
        let mut flags = 0;
        if self.job_control {
            flags |= spawn2::PGROUP;
            if foreground {
                flags |= spawn2::FOREGROUND;
            }
        }
        let group = group.unwrap_or(0) as u32;
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        match io::spawn_ex(path, &args, &env_refs, handles, flags, group) {
            Ok(pid) => Ok(pid),
            Err(Errno::NoExec) => {
                // Not a program image: a script. `#!interpreter [arg]` names what runs it,
                // otherwise this shell does.
                let head = io::read_file(path).unwrap_or_default();
                let first = String::from_utf8_lossy(&head[..head.len().min(256)]).lines().next().unwrap_or("").into();
                let mut script: Vec<String> = match interpreter(first) {
                    Some(words) => words,
                    None => vec!["/bin/sh".into()],
                };
                let interp = script[0].clone();
                script.push(path.into());
                script.extend(argv[1..].iter().cloned());
                let args: Vec<&str> = script.iter().map(String::as_str).collect();
                io::spawn_ex(&interp, &args, &env_refs, handles, flags, group).map_err(|e| {
                    eprintln!("sh: {}: {interp}: {}", argv[0], describe(e));
                    126
                })
            }
            Err(Errno::NoEnt) => {
                eprintln!("sh: {}: command not found", argv[0]);
                Err(127)
            }
            Err(e) => {
                eprintln!("sh: {}: {}", argv[0], describe(e));
                Err(126)
            }
        }
    }

    /// Run a resolved builtin or function in this process.
    fn run_inline(&mut self, s: &Simple, redirs: &[Redir]) -> i32 {
        // `NAME=value command`: the assignments last for the command only.
        let old: Vec<(String, Option<String>)> = s.assigns.iter().map(|(k, _)| (k.clone(), self.get(k).map(String::from))).collect();
        let temporary = !matches!(s.kind, Kind::Empty);
        for (k, v) in &s.assigns {
            self.set(k, v);
        }
        let st = match &s.kind {
            Kind::Empty => self.with_redirs(redirs, |_| 0),
            Kind::Builtin => {
                // `exec` with only redirections keeps them: `exec > log`.
                if s.argv[0] == "exec" && s.argv.len() == 1 {
                    return match self.redirect(redirs) {
                        Ok(_) => 0,
                        Err(()) => 1,
                    };
                }
                self.with_redirs(redirs, |sh| crate::builtins::run(sh, &s.argv))
            }
            Kind::Func(body) => {
                let body = body.clone();
                self.with_redirs(redirs, |sh| sh.call(&body, &s.argv))
            }
            Kind::External => unreachable!(),
        };
        if temporary {
            for (k, v) in old {
                match v {
                    Some(v) => self.set(&k, &v),
                    None => {
                        self.vars.remove(&k);
                    }
                }
            }
        }
        st
    }

    fn call(&mut self, body: &Cmd, argv: &[String]) -> i32 {
        if self.func_depth >= 64 {
            eprintln!("sh: {}: function calls nested too deeply", argv[0]);
            return 1;
        }
        let saved = core::mem::replace(&mut self.args, argv[1..].to_vec());
        let loops = core::mem::take(&mut self.loops);
        self.func_depth += 1;
        let mut st = self.run_cmd(body);
        self.func_depth -= 1;
        self.loops = loops;
        self.args = saved;
        if self.flow == Flow::Return {
            self.flow = Flow::None;
            st = self.status;
        }
        st
    }

    fn run_simple(&mut self, assigns: &[(String, Word)], words: &[Word], redirs: &[Redir]) -> i32 {
        let s = match self.resolve(assigns, words) {
            Ok(s) => s,
            Err(st) => return st,
        };
        match s.kind {
            Kind::External => match self.spawn(&s, redirs, 0, 1, None, true) {
                Ok(pid) => self.wait_fg(&[pid]),
                Err(st) => st,
            },
            _ => self.run_inline(&s, redirs),
        }
    }

    pub fn run_cmd(&mut self, cmd: &Cmd) -> i32 {
        match cmd {
            Cmd::Simple { assigns, words, redirs } => self.run_simple(assigns, words, redirs),
            Cmd::Group { body, redirs } => self.with_redirs(redirs, |sh| {
                sh.run_list(body);
                sh.status
            }),
            Cmd::Subshell { body, redirs } => match self.fork_job(0, true) {
                Ok(0) => {
                    let st = self.with_redirs(redirs, |sh| {
                        sh.run_list(body);
                        sh.status
                    });
                    libsys::exit(st)
                }
                Ok(pid) => self.wait_fg(&[pid]),
                Err(e) => {
                    eprintln!("sh: fork: {}", describe(e));
                    1
                }
            },
            Cmd::If { clauses, otherwise, redirs } => self.with_redirs(redirs, |sh| {
                for (cond, body) in clauses {
                    sh.run_list(cond);
                    if sh.flow != Flow::None {
                        return sh.status;
                    }
                    if sh.status == 0 {
                        sh.run_list(body);
                        return sh.status;
                    }
                }
                match otherwise {
                    Some(body) => {
                        sh.run_list(body);
                        sh.status
                    }
                    None => 0,
                }
            }),
            Cmd::While { until, cond, body, redirs } => self.with_redirs(redirs, |sh| {
                let mut st = 0;
                sh.loops += 1;
                loop {
                    sh.run_list(cond);
                    if sh.flow != Flow::None || (sh.status == 0) == *until {
                        break;
                    }
                    sh.run_list(body);
                    st = sh.status;
                    if !sh.loop_continues() {
                        break;
                    }
                }
                sh.loops -= 1;
                st
            }),
            Cmd::For { var, items, body, redirs } => self.with_redirs(redirs, |sh| {
                let values = match items {
                    Some(words) => match shlang::expand_words(words, sh) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("sh: {e}");
                            return 1;
                        }
                    },
                    None => sh.args.clone(),
                };
                let mut st = 0;
                sh.loops += 1;
                for v in values {
                    sh.set(var, &v);
                    sh.run_list(body);
                    st = sh.status;
                    if !sh.loop_continues() {
                        break;
                    }
                }
                sh.loops -= 1;
                st
            }),
            Cmd::Case { word, arms, redirs } => self.with_redirs(redirs, |sh| {
                let fail = |_: &Shell, e: String| {
                    eprintln!("sh: {e}");
                    1
                };
                let value = match shlang::expand_word(word, sh) {
                    Ok(v) => v,
                    Err(e) => return fail(sh, e),
                };
                for (pats, body) in arms {
                    for p in pats {
                        let pat = match shlang::expand_pattern(p, sh) {
                            Ok(p) => p,
                            Err(e) => return fail(sh, e),
                        };
                        if shlang::glob::matches(&pat, &value) {
                            sh.run_list(body);
                            return sh.status;
                        }
                    }
                }
                0
            }),
            Cmd::Func { name, body } => {
                self.funcs.insert(name.clone(), body.clone());
                0
            }
        }
    }

    /// After a loop body: digest `break`/`continue`; false ends the loop.
    fn loop_continues(&mut self) -> bool {
        match self.flow {
            Flow::None => true,
            Flow::Continue(n) if n <= 1 => {
                self.flow = Flow::None;
                true
            }
            Flow::Continue(n) => {
                self.flow = Flow::Continue(n - 1);
                false
            }
            Flow::Break(n) => {
                self.flow = if n <= 1 { Flow::None } else { Flow::Break(n - 1) };
                false
            }
            _ => false,
        }
    }

    fn run_pipeline(&mut self, p: &Pipeline, background: bool) -> i32 {
        let st = if p.cmds.len() == 1 && !background { self.run_cmd(&p.cmds[0]) } else { self.run_job(p, background) };
        if p.negate { (st == 0) as i32 } else { st }
    }

    /// A pipeline with several stages, or one that runs in the background: every stage is a
    /// process. External programs are spawned; anything else runs in a copy of the shell.
    fn run_job(&mut self, p: &Pipeline, background: bool) -> i32 {
        let n = p.cmds.len();
        let mut pipes: Vec<(u32, u32)> = Vec::new();
        for _ in 1..n {
            match io::pipe() {
                Ok(pair) => pipes.push(pair),
                Err(e) => {
                    eprintln!("sh: pipe: {}", describe(e));
                    for (r, w) in pipes {
                        let _ = io::close(r);
                        let _ = io::close(w);
                    }
                    return 1;
                }
            }
        }
        let mut pids: Vec<u64> = Vec::new();
        let mut failed = None;
        for (i, cmd) in p.cmds.iter().enumerate() {
            let stdin = if i > 0 { pipes[i - 1].0 } else { 0 };
            let stdout = if i + 1 < n { pipes[i].1 } else { 1 };
            let group = pids.first().copied();
            // Expand in the parent, so a stage that is an external program needs no fork.
            let resolved = match cmd {
                Cmd::Simple { assigns, words, redirs } => match self.resolve(assigns, words) {
                    Ok(s) => Some((s, redirs)),
                    Err(st) => {
                        failed = Some(st);
                        break;
                    }
                },
                _ => None,
            };
            let started = match &resolved {
                Some((s, redirs)) if matches!(s.kind, Kind::External) => self.spawn(s, redirs, stdin, stdout, group, !background),
                _ => match self.fork_job(group.unwrap_or(0), !background) {
                    Ok(0) => {
                        let _ = io::dup2(stdin, 0);
                        let _ = io::dup2(stdout, 1);
                        for &(r, w) in &pipes {
                            let _ = io::close(r);
                            let _ = io::close(w);
                        }
                        let st = match &resolved {
                            Some((s, redirs)) => self.run_inline(s, redirs),
                            None => self.run_cmd(cmd),
                        };
                        libsys::exit(st)
                    }
                    Ok(pid) => Ok(pid),
                    Err(e) => {
                        eprintln!("sh: fork: {}", describe(e));
                        Err(1)
                    }
                },
            };
            match started {
                Ok(pid) => pids.push(pid),
                Err(st) => {
                    failed = Some(st);
                    break;
                }
            }
        }
        for (r, w) in pipes {
            let _ = io::close(r);
            let _ = io::close(w);
        }
        if background {
            if !pids.is_empty() {
                self.add_job(pids);
            }
            return failed.unwrap_or(0);
        }
        let st = self.wait_fg(&pids);
        failed.unwrap_or(st)
    }
}

/// The words of a `#!` line, if `first` is one.
fn interpreter(first: String) -> Option<Vec<String>> {
    let rest = first.strip_prefix("#!")?;
    let words: Vec<String> = rest.split_whitespace().map(String::from).collect();
    (!words.is_empty()).then_some(words)
}

pub fn is_executable(path: &str) -> bool {
    io::stat(path).is_ok_and(|st| st.kind == FileKind::File as u32 && st.mode & 0o111 != 0)
}
