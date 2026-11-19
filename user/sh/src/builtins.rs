//! Commands the shell runs itself, because they change its own state (`cd`, `export`, `exit`)
//! or are cheap and used constantly in scripts (`echo`, `test`).

use crate::exec::{Flow, Shell, describe, is_executable};
use alloc::{format, string::String, vec::Vec};
use libsys::abi::{Errno, FileKind};
use libsys::io::{self, open};
use libsys::{eprintln, println};

/// (name, one-line help)
pub const BUILTINS: &[(&str, &str)] = &[
    (".", "FILE [ARGS]     run the commands in FILE in this shell (also: source)"),
    (":", "                do nothing, successfully"),
    ("[", "EXPR ]          evaluate a condition (see test)"),
    ("alias", "[NAME[=TEXT]]   define or list aliases"),
    ("break", "[N]             leave the innermost N loops"),
    ("cd", "[DIR | -]       change directory (no argument: home; -: the previous one)"),
    ("continue", "[N]             start the next round of the loop"),
    ("echo", "[-n] [-e] ARGS  print the arguments"),
    ("eval", "ARGS            run the arguments as a command line"),
    ("exec", "CMD [ARGS]      replace the shell with CMD"),
    ("exit", "[STATUS]        leave the shell (also: logout)"),
    ("export", "[NAME[=VALUE]]  pass variables on to commands; no argument lists them"),
    ("false", "                fail"),
    ("help", "                this list"),
    ("history", "[-c]            show (or clear) the command history"),
    ("jobs", "                list background jobs"),
    ("logout", "                leave the shell"),
    ("pwd", "                print the working directory"),
    ("read", "[-p TEXT] NAMES read a line into variables"),
    ("return", "[STATUS]        leave a function or sourced file"),
    ("set", "[-- ARGS]       list variables, or set the positional parameters"),
    ("shift", "[N]             drop the first N positional parameters"),
    ("source", "FILE [ARGS]     run the commands in FILE in this shell"),
    ("test", "EXPR            evaluate a condition: -e -f -d -r -w -x -s -L FILE, -n -z STR, = != -eq -ne -lt -le -gt -ge, ! -a -o"),
    ("true", "                succeed"),
    ("type", "NAME...         say what a command name refers to"),
    ("unalias", "NAME...         remove aliases"),
    ("unset", "NAME...         remove variables or functions"),
    ("wait", "[PID]           wait for background jobs"),
];

pub fn is_builtin(name: &str) -> bool {
    BUILTINS.iter().any(|b| b.0 == name)
}

fn count(arg: Option<&String>, what: &str) -> Option<u32> {
    match arg {
        None => Some(1),
        Some(a) => match a.parse() {
            Ok(n) if n >= 1 => Some(n),
            _ => {
                eprintln!("sh: {what}: {a}: a positive number is needed");
                None
            }
        },
    }
}

pub fn run(sh: &mut Shell, argv: &[String]) -> i32 {
    let args = &argv[1..];
    match argv[0].as_str() {
        ":" | "true" => 0,
        "false" => 1,
        "exit" | "logout" => {
            if let Some(c) = args.first() {
                sh.status = c.parse::<i32>().map_or(2, |n| n & 0xff);
            }
            sh.flow = Flow::Exit;
            sh.status
        }
        "return" => {
            if let Some(c) = args.first() {
                sh.status = c.parse::<i32>().map_or(2, |n| n & 0xff);
            }
            sh.flow = Flow::Return;
            sh.status
        }
        "break" | "continue" => {
            let Some(n) = count(args.first(), &argv[0]) else { return 1 };
            if sh.loops == 0 {
                eprintln!("sh: {}: only meaningful in a loop", argv[0]);
                return 1;
            }
            sh.flow = if argv[0] == "break" { Flow::Break(n) } else { Flow::Continue(n) };
            0
        }
        "cd" => cd(sh, args),
        "pwd" => {
            println!("{}", io::getcwd());
            0
        }
        "echo" => echo(args),
        "export" => {
            if args.is_empty() {
                for (k, v) in sh.vars.iter().filter(|(_, v)| v.exported) {
                    println!("export {k}={}", quote(&v.value));
                }
            }
            for a in args {
                match a.split_once('=') {
                    Some((k, v)) if shlang::is_name(k) => sh.export(k, Some(v)),
                    None if shlang::is_name(a) => sh.export(a, None),
                    _ => {
                        eprintln!("sh: export: {a}: not a valid name");
                        return 1;
                    }
                }
            }
            0
        }
        "unset" => {
            for a in args {
                sh.vars.remove(a);
                sh.funcs.remove(a);
            }
            0
        }
        "set" => {
            match args.first().map(String::as_str) {
                None => {
                    for (k, v) in &sh.vars {
                        println!("{k}={}", quote(&v.value));
                    }
                }
                Some("--") => sh.args = args[1..].to_vec(),
                Some(_) => sh.args = args.to_vec(),
            }
            0
        }
        "shift" => {
            let Some(n) = count(args.first(), "shift") else { return 1 };
            if n as usize > sh.args.len() {
                return 1;
            }
            sh.args.drain(..n as usize);
            0
        }
        "alias" => {
            if args.is_empty() {
                for (k, v) in &sh.aliases {
                    println!("alias {k}={}", quote(v));
                }
            }
            let mut st = 0;
            for a in args {
                match a.split_once('=') {
                    Some((k, v)) if !k.is_empty() => {
                        sh.aliases.insert(k.into(), v.into());
                    }
                    _ => match sh.aliases.get(a) {
                        Some(v) => println!("alias {a}={}", quote(v)),
                        None => {
                            eprintln!("sh: alias: {a}: not found");
                            st = 1;
                        }
                    },
                }
            }
            st
        }
        "unalias" => {
            for a in args {
                sh.aliases.remove(a);
            }
            0
        }
        "." | "source" => {
            let Some(file) = args.first() else {
                eprintln!("sh: {}: a file name is needed", argv[0]);
                return 2;
            };
            source(sh, file, &args[1..], true)
        }
        "eval" => {
            sh.run_text(&args.join(" "));
            sh.status
        }
        "exec" => {
            if args.is_empty() {
                return 0;
            }
            let Some(path) = sh.find_program(&args[0]) else {
                eprintln!("sh: exec: {}: command not found", args[0]);
                return 127;
            };
            let env: Vec<String> = sh.vars.iter().filter(|(_, v)| v.exported).map(|(k, v)| format!("{k}={}", v.value)).collect();
            let env: Vec<&str> = env.iter().map(String::as_str).collect();
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            let e = io::exec(&path, &a, &env);
            eprintln!("sh: exec: {}: {}", args[0], describe(e));
            126
        }
        "wait" => {
            match args.first().and_then(|a| a.parse::<u64>().ok()) {
                Some(pid) => match io::wait(pid) {
                    Ok((_, st)) => return st,
                    Err(_) => return 127,
                },
                None => loop {
                    match io::wait(0) {
                        Ok(_) => {}
                        Err(Errno::Intr) if !crate::exec::INTERRUPTED.load(core::sync::atomic::Ordering::Relaxed) => {}
                        Err(_) => break,
                    }
                },
            }
            sh.jobs.clear();
            0
        }
        "jobs" => {
            sh.reap_jobs();
            for j in &sh.jobs {
                let pids: Vec<String> = j.pids.iter().map(|p| format!("{p}")).collect();
                println!("[{}] running  pid {}", j.id, pids.join(" "));
            }
            0
        }
        "history" => {
            if args.first().is_some_and(|a| a == "-c") {
                sh.editor.history.clear();
                return 0;
            }
            for (i, l) in sh.editor.history.entries().iter().enumerate() {
                println!("{:5}  {l}", i + 1);
            }
            0
        }
        "type" => {
            let mut st = 0;
            for a in args {
                if let Some(v) = sh.aliases.get(a) {
                    println!("{a} is an alias for {v}");
                } else if sh.funcs.contains_key(a) {
                    println!("{a} is a function");
                } else if is_builtin(a) {
                    println!("{a} is a shell builtin");
                } else if let Some(p) = sh.find_program(a).filter(|p| is_executable(p)) {
                    println!("{a} is {p}");
                } else {
                    eprintln!("sh: type: {a}: not found");
                    st = 1;
                }
            }
            st
        }
        "read" => read(sh, args),
        "test" => test(args),
        "[" => match args.split_last() {
            Some((last, rest)) if last == "]" => test(rest),
            _ => {
                eprintln!("sh: [: missing ']'");
                2
            }
        },
        "help" => {
            println!("rust_os shell. Builtin commands:");
            for (name, text) in BUILTINS {
                println!("  {name:<9}{text}");
            }
            println!();
            println!("Syntax: cmd args | cmd; a && b || c; cmd &; < > >> 2> 2>&1 &>");
            println!("        $VAR ${{VAR:-default}} $(command) $((1 + 2)) ~ * ? [a-z] 'quoted' \"quoted $VAR\"");
            println!("        if/elif/else/fi, while/until, for x in ...; do ...; done, case, name() {{ ...; }}");
            println!("Keys:   arrows, Home/End, Tab completes, Ctrl-R searches the history, Ctrl-C cancels,");
            println!("        Ctrl-A/E/K/U/W/Y/L as in other shells, Ctrl-D leaves.");
            println!("Programs are found through $PATH; `ls /bin` lists them. The guide: less /usr/share/doc/rustos/USERGUIDE.md");
            0
        }
        other => {
            eprintln!("sh: {other}: not a builtin");
            2
        }
    }
}

/// `s` in a form the shell reads back as the same text.
fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | ',' | '+' | '@' | '%')) {
        return s.into();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn cd(sh: &mut Shell, args: &[String]) -> i32 {
    let mut show = false;
    let target: String = match args.first().map(String::as_str) {
        None => match sh.get("HOME") {
            Some(h) if !h.is_empty() => h.into(),
            _ => "/".into(),
        },
        Some("-") => match sh.get("OLDPWD") {
            Some(o) => {
                show = true;
                o.into()
            }
            None => {
                eprintln!("sh: cd: no previous directory");
                return 1;
            }
        },
        Some(t) => t.into(),
    };
    let old = io::getcwd();
    match io::chdir(&target) {
        Ok(()) => {
            let now = io::getcwd();
            if show {
                println!("{now}");
            }
            sh.set("OLDPWD", &old);
            sh.set("PWD", &now);
            0
        }
        Err(e) => {
            eprintln!("cd: {target}: {}", describe(e));
            1
        }
    }
}

fn echo(args: &[String]) -> i32 {
    let (mut newline, mut escapes) = (true, false);
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-n" => newline = false,
            "-e" => escapes = true,
            "-ne" | "-en" => (newline, escapes) = (false, true),
            _ => break,
        }
        i += 1;
    }
    let mut out = args[i..].join(" ");
    if escapes {
        out = unescape(&out);
    }
    if newline {
        out.push('\n');
    }
    // One write, so the output of concurrent commands does not interleave mid-line.
    match io::write_all(1, out.as_bytes()) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// The backslash escapes of `echo -e`.
pub fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut cs = s.chars().peekable();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('e') => out.push('\x1b'),
            Some('a') => out.push('\x07'),
            Some('\\') => out.push('\\'),
            Some('0') => {
                let mut v = 0u32;
                for _ in 0..3 {
                    match cs.peek().and_then(|d| d.to_digit(8)) {
                        Some(d) => {
                            v = v * 8 + d;
                            cs.next();
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(v).unwrap_or('?'));
            }
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Run the commands of `file` in this shell. With `args` they are the positional parameters
/// meanwhile. `report`: complain if the file cannot be read.
pub fn source(sh: &mut Shell, file: &str, args: &[String], report: bool) -> i32 {
    let text = match io::read_file(file) {
        Ok(t) => t,
        Err(e) => {
            if report {
                eprintln!("sh: {file}: {}", describe(e));
            }
            return 1;
        }
    };
    let saved = (!args.is_empty()).then(|| core::mem::replace(&mut sh.args, args.to_vec()));
    sh.run_text(&String::from_utf8_lossy(&text));
    if let Some(a) = saved {
        sh.args = a;
    }
    if sh.flow == Flow::Return {
        sh.flow = Flow::None;
    }
    sh.status
}

/// `read [-p prompt] name...`: one line from standard input, split into the variables (the
/// last one gets the rest). Fails at end of input.
fn read(sh: &mut Shell, args: &[String]) -> i32 {
    let mut names: &[String] = args;
    if names.first().is_some_and(|a| a == "-p") {
        if let Some(p) = names.get(1) {
            let _ = io::write_all(2, p.as_bytes());
        }
        names = names.get(2..).unwrap_or(&[]);
    }
    if names.first().is_some_and(|a| a == "-r") {
        names = &names[1..];
    }
    // Byte by byte: nothing beyond the line may be consumed (the next command reads it).
    let mut line = Vec::new();
    let mut eof = true;
    let mut b = [0u8; 1];
    loop {
        match io::read(0, &mut b) {
            Ok(0) => break,
            Ok(_) if b[0] == b'\n' => {
                eof = false;
                break;
            }
            Ok(_) => {
                eof = false;
                line.push(b[0]);
            }
            Err(_) => return 1,
        }
    }
    let line = String::from_utf8_lossy(&line).into_owned();
    let mut rest = line.trim();
    let default = [String::from("REPLY")];
    let names = if names.is_empty() { &default[..] } else { names };
    for (i, name) in names.iter().enumerate() {
        if !shlang::is_name(name) {
            eprintln!("sh: read: {name}: not a valid name");
            return 2;
        }
        if i + 1 == names.len() {
            sh.set(name, rest);
        } else {
            let (word, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            sh.set(name, word);
            rest = tail.trim_start();
        }
    }
    eof as i32
}

// ---- test ---------------------------------------------------------------------------------

struct Test<'a> {
    args: &'a [String],
    i: usize,
    error: Option<String>,
}

impl Test<'_> {
    fn peek(&self) -> Option<&str> {
        self.args.get(self.i).map(String::as_str)
    }

    fn or(&mut self) -> bool {
        let mut v = self.and();
        while self.peek() == Some("-o") {
            self.i += 1;
            let r = self.and();
            v = v || r;
        }
        v
    }

    fn and(&mut self) -> bool {
        let mut v = self.not();
        while self.peek() == Some("-a") {
            self.i += 1;
            let r = self.not();
            v = v && r;
        }
        v
    }

    fn not(&mut self) -> bool {
        if self.peek() == Some("!") && self.i + 1 < self.args.len() {
            self.i += 1;
            return !self.not();
        }
        self.primary()
    }

    fn num(&mut self, s: &str) -> i64 {
        s.trim().parse().unwrap_or_else(|_| {
            self.error = Some(format!("{s}: a number is needed"));
            0
        })
    }

    fn primary(&mut self) -> bool {
        let Some(a) = self.args.get(self.i).cloned() else { return false };
        let left = self.args.len() - self.i;
        if a == "(" {
            self.i += 1;
            let v = self.or();
            if self.peek() == Some(")") {
                self.i += 1;
            } else {
                self.error = Some("missing ')'".into());
            }
            return v;
        }
        // Binary operators first: `test -n = -n` compares two strings.
        if left >= 3 {
            let (op, b) = (self.args[self.i + 1].clone(), self.args[self.i + 2].clone());
            let r = match op.as_str() {
                "=" | "==" => Some(a == b),
                "!=" => Some(a != b),
                "-eq" => Some(self.num(&a) == self.num(&b)),
                "-ne" => Some(self.num(&a) != self.num(&b)),
                "-lt" => Some(self.num(&a) < self.num(&b)),
                "-le" => Some(self.num(&a) <= self.num(&b)),
                "-gt" => Some(self.num(&a) > self.num(&b)),
                "-ge" => Some(self.num(&a) >= self.num(&b)),
                _ => None,
            };
            if let Some(r) = r {
                self.i += 3;
                return r;
            }
        }
        if left >= 2 && a.len() == 2 && a.starts_with('-') {
            let b = self.args[self.i + 1].clone();
            let stat = || io::stat(&b);
            let r = match a.as_str() {
                "-n" => Some(!b.is_empty()),
                "-z" => Some(b.is_empty()),
                "-e" => Some(stat().is_ok()),
                "-f" => Some(stat().is_ok_and(|s| s.kind == FileKind::File as u32)),
                "-d" => Some(stat().is_ok_and(|s| s.kind == FileKind::Dir as u32)),
                "-s" => Some(stat().is_ok_and(|s| s.size > 0)),
                "-L" | "-h" => Some(io::lstat(&b).is_ok_and(|s| s.kind == FileKind::Symlink as u32)),
                "-r" => Some(access(&b, open::READ)),
                "-w" => Some(access(&b, open::WRITE)),
                "-x" => Some(stat().is_ok_and(|s| s.mode & 0o111 != 0)),
                _ => None,
            };
            if let Some(r) = r {
                self.i += 2;
                return r;
            }
        }
        self.i += 1;
        !a.is_empty()
    }
}

/// May the file be opened this way? (Directories cannot be opened for writing: ask the mode.)
fn access(path: &str, flags: u32) -> bool {
    match io::stat(path) {
        Ok(st) if st.kind == FileKind::Dir as u32 => {
            let bit = if flags == open::WRITE { 0o222 } else { 0o444 };
            st.mode & bit != 0 || io::geteuid() == 0
        }
        Ok(_) => io::open(path, flags).map(|h| io::close(h)).is_ok(),
        Err(_) => false,
    }
}

fn test(args: &[String]) -> i32 {
    if args.is_empty() {
        return 1;
    }
    let mut t = Test { args, i: 0, error: None };
    let v = t.or();
    if t.error.is_none() && t.i < args.len() {
        t.error = Some(format!("unexpected '{}'", args[t.i]));
    }
    match t.error {
        Some(e) => {
            eprintln!("sh: test: {e}");
            2
        }
        None => !v as i32,
    }
}
