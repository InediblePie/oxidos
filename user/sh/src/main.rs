//! `/bin/sh`: the rust_os command interpreter.
//!
//! ```text
//! sh                    interactive when standard input is a terminal, else reads commands from it
//! sh -l                 a login shell: reads /etc/profile and ~/.profile first
//! sh -c 'commands' [NAME ARGS...]
//! sh SCRIPT [ARGS...]
//! ```
//!
//! The language lives in `crates/shlang`, the line editor in `crates/lineedit` (both tested on
//! the host); this crate runs commands (`exec.rs`, `builtins.rs`), completes words
//! (`complete.rs`) and talks to the terminal (below). `docs/SHELL.md` is the user's guide.
#![no_std]
#![no_main]

extern crate alloc;

mod builtins;
mod complete;
mod exec;

use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use core::sync::atomic::Ordering;
use exec::{Flow, INTERRUPTED, Shell, Var};
use libsys::abi::{Termios, termios};
use libsys::io::{self, LineReader};
use libsys::{Args, eprintln};
use lineedit::{Editor, Key, KeyParser, Outcome};
use shlang::ParseError;

/// Where commands are looked up when `$PATH` is not set.
pub const DEFAULT_PATH: &str = "/bin:/usr/bin";
const DEFAULT_PS1: &str = "\\e[1;32m\\u@\\h\\e[0m:\\e[1;34m\\w\\e[0m\\$ ";
const HISTORY_MAX: usize = 1000;

/// The current user's passwd entry.
fn passwd_entry(uid: u32) -> Option<accounts::User> {
    let text = io::read_file("/etc/passwd").ok()?;
    accounts::parse_passwd(&String::from_utf8_lossy(&text)).into_iter().find(|u| u.uid == uid)
}

fn hostname() -> String {
    io::read_file("/etc/hostname").ok().map(|b| String::from_utf8_lossy(&b).trim().into()).filter(|h: &String| !h.is_empty()).unwrap_or_else(|| "rustos".into())
}

/// `dir` with the home directory written as `~`.
fn tilde(sh: &Shell, dir: &str) -> String {
    match sh.get("HOME").filter(|h| h.len() > 1) {
        Some(h) if dir == h => "~".into(),
        Some(h) if dir.starts_with(h) && dir.as_bytes()[h.len()] == b'/' => format!("~{}", &dir[h.len()..]),
        _ => dir.into(),
    }
}

/// Expand the prompt escapes: `\u` user, `\h` host, `\w` directory, `\W` its last component,
/// `\$` (`#` for root, else `$`), `\e` Escape, `\n` newline, `\\`.
fn prompt(sh: &Shell, ps: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut cs = ps.chars();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('u') => out.push_str(sh.get("USER").unwrap_or("?")),
            Some('h') => out.push_str(&hostname()),
            Some('w') => {
                // A deep directory must not push the command off the line: keep its tail.
                let dir = tilde(sh, &io::getcwd());
                let max = (cols / 2).max(10);
                let n = dir.chars().count();
                if n > max {
                    out.push_str("...");
                    out.extend(dir.chars().skip(n - max + 3));
                } else {
                    out.push_str(&dir);
                }
            }
            Some('W') => {
                let dir = io::getcwd();
                out.push_str(match dir.rsplit('/').next() {
                    Some(l) if !l.is_empty() => l,
                    _ => "/",
                });
            }
            Some('$') => out.push(if io::geteuid() == 0 { '#' } else { '$' }),
            Some('e') => out.push('\x1b'),
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn history_file(sh: &Shell) -> Option<String> {
    match sh.get("HISTFILE") {
        Some(f) => (!f.is_empty()).then(|| f.into()),
        None => sh.get("HOME").map(|h| format!("{}/.sh_history", h.trim_end_matches('/'))),
    }
}

/// Print completion candidates in columns.
fn show_candidates(names: &[String], cols: usize) {
    let shown: Vec<&str> = names.iter().map(|n| n.trim_end().rsplit_terminator('/').next().unwrap_or(n)).collect();
    let shown: Vec<String> = shown.iter().zip(names).map(|(s, full)| if full.ends_with('/') { format!("{s}/") } else { (*s).into() }).collect();
    let width = shown.iter().map(|s| s.chars().count()).max().unwrap_or(0) + 2;
    let per_row = (cols / width).max(1);
    let mut out = String::from("\n");
    for (i, s) in shown.iter().enumerate() {
        out.push_str(s);
        if (i + 1) % per_row == 0 || i + 1 == shown.len() {
            out.push('\n');
        } else {
            out.extend(core::iter::repeat_n(' ', width - s.chars().count()));
        }
    }
    let _ = io::write_all(2, out.as_bytes());
}

/// Read one line with the editor. `None`: end of input (Ctrl-D); `Some(None)`: Ctrl-C.
fn edit_line(sh: &mut Shell, prompt_text: &str) -> Option<Option<String>> {
    let tty = sh.tty;
    let cooked = sh.sane.unwrap_or(Termios::cooked());
    // Raw input, but Ctrl-T (the kernel's status report) keeps working: signals stay on with
    // no interrupt character, so Ctrl-C reaches the editor as a key.
    let mut raw = cooked.raw();
    raw.lflag |= termios::ISIG;
    raw.cc[termios::VINTR] = 0;
    // CR still arrives as NL: keys typed ahead for the next program must look as if they had
    // been typed in its (cooked) mode.
    raw.iflag |= termios::ICRNL;
    let _ = io::tcsetattr(tty, &raw);
    let cols = io::winsize(tty).map_or(80, |w| w.0);
    let mut out = Vec::new();
    sh.editor.begin(prompt_text, cols, &mut out);
    let mut parser = KeyParser::new();
    let mut tabs = 0;
    let result = 'line: loop {
        if !out.is_empty() {
            let _ = io::write_all(2, &out);
            out.clear();
        }
        // An Escape that is not followed by anything within a moment was the Escape key.
        if parser.pending() && !io::poll_in(tty, 50) {
            parser.flush();
            continue;
        }
        // One byte at a time: whatever follows the Enter key (type-ahead, answers for the
        // command about to run) must stay in the terminal for the next reader.
        let mut buf = [0u8; 1];
        let n = match io::read(tty, &mut buf) {
            Ok(0) => break None,
            Ok(n) => n,
            Err(libsys::abi::Errno::Intr) => continue,
            Err(_) => break None,
        };
        for &b in &buf[..n] {
            let Some(key) = parser.feed(b) else { continue };
            tabs = if key == Key::Tab { tabs + 1 } else { 0 };
            match sh.editor.handle(key, &mut out) {
                Outcome::Continue => {}
                Outcome::Submit(line) => break 'line Some(Some(line)),
                Outcome::Eof => break 'line None,
                Outcome::Interrupt => break 'line Some(None),
                Outcome::Clear => {
                    out.extend_from_slice(b"\x1b[H\x1b[2J");
                    sh.editor.refresh(&mut out);
                }
                Outcome::Complete => {
                    let line = sh.editor.line();
                    let cursor = sh.editor.cursor();
                    let c = complete::complete(sh, &line, cursor);
                    let typed: String = line.chars().skip(c.start).take(cursor - c.start).collect();
                    let common = complete::common_prefix(&c.candidates);
                    if c.candidates.len() == 1 || common.chars().count() > typed.chars().count() {
                        sh.editor.replace(c.start, cursor, &common, &mut out);
                    } else if c.candidates.len() > 1 && tabs >= 2 {
                        // A second Tab lists the possibilities.
                        let _ = io::write_all(2, &out);
                        out.clear();
                        show_candidates(&c.candidates, cols);
                        sh.editor.refresh(&mut out);
                    }
                }
            }
        }
    };
    if !out.is_empty() {
        let _ = io::write_all(2, &out);
    }
    let _ = io::tcsetattr(tty, &cooked);
    result
}

/// The interactive loop on a terminal.
fn interactive(sh: &mut Shell) -> i32 {
    // Our own process group owns the terminal; Ctrl-C must not kill the shell.
    let _ = io::setpgid(0, 0);
    let _ = io::sigaction(libsys::abi::sig::INT, io::Disposition::Handler(exec::on_sigint));
    sh.pgid = io::getpgid(0).unwrap_or(0);
    let _ = io::tcsetpgrp(sh.tty, sh.pgid);
    // Whatever state the last program left the terminal in, we start from the usual one.
    let sane = Termios::cooked();
    let _ = io::tcsetattr(sh.tty, &sane);
    sh.sane = Some(sane);

    let histfile = history_file(sh);
    if let Some(text) = histfile.as_deref().and_then(|f| io::read_file(f).ok()) {
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text.lines().collect();
        for l in &lines[lines.len().saturating_sub(HISTORY_MAX)..] {
            sh.editor.history.add(l);
        }
    }
    builtins::source(sh, "/etc/shrc", &[], false);
    if let Some(home) = sh.get("HOME").map(String::from) {
        builtins::source(sh, &format!("{}/.shrc", home.trim_end_matches('/')), &[], false);
    }
    sh.flow = Flow::None;
    loop {
        sh.flow = Flow::None;
        INTERRUPTED.store(false, Ordering::Relaxed);
        sh.reap_jobs();
        let cols = io::winsize(sh.tty).map_or(80, |w| w.0);
        let ps1 = sh.get("PS1").map_or_else(|| DEFAULT_PS1.into(), String::from);
        let mut text = String::new();
        let mut first = true;
        // A command may span lines (an open quote, `if` without `fi`): keep asking.
        let list = loop {
            let p = if first { prompt(sh, &ps1, cols) } else { sh.get("PS2").unwrap_or("> ").into() };
            if first {
                // The terminal's title says who and where we are (serial terminals show it;
                // the console ignores it). Test harnesses count it as "a prompt appeared".
                let title = format!("\x1b]0;{}@{}: {}\x07", sh.get("USER").unwrap_or("?"), hostname(), tilde(sh, &io::getcwd()));
                let _ = io::write_all(2, title.as_bytes());
            }
            match edit_line(sh, &p) {
                None if first => {
                    let _ = io::write_all(2, b"exit\n");
                    return sh.status;
                }
                None => {
                    eprintln!("sh: syntax error: unexpected end of input");
                    break None;
                }
                Some(None) => break None,
                Some(Some(line)) => {
                    if first {
                        if line.trim().is_empty() {
                            break None;
                        }
                        // Appended at once, so a crash or power cut keeps the history.
                        if let Some(f) = &histfile {
                            if let Ok(h) = io::open(f, io::open::WRITE | io::open::CREATE | io::open::APPEND) {
                                let _ = io::write_all(h, format!("{}\n", line.trim_end()).as_bytes());
                                let _ = io::close(h);
                            }
                        }
                    }
                    text.push_str(&line);
                    text.push('\n');
                    first = false;
                    match shlang::parse(&text) {
                        Ok(list) => break Some(list),
                        Err(ParseError::Incomplete) => {}
                        Err(ParseError::Syntax(m)) => {
                            eprintln!("sh: syntax error: {m}");
                            sh.status = 2;
                            break None;
                        }
                    }
                }
            }
        };
        if let Some(list) = list {
            sh.run_list(&list);
        }
        if sh.flow == Flow::Exit {
            return sh.status;
        }
    }
}

/// Commands from a pipe or file on standard input: no prompt, no editing.
fn from_stdin(sh: &mut Shell) -> i32 {
    let mut r = LineReader::new(0);
    let mut chunk = String::new();
    while let Ok(Some(line)) = r.read_line() {
        chunk.push_str(&line);
        chunk.push('\n');
        match shlang::parse(&chunk) {
            Ok(list) => {
                chunk.clear();
                sh.run_list(&list);
                if sh.flow != Flow::None {
                    break;
                }
            }
            Err(ParseError::Incomplete) => {}
            Err(ParseError::Syntax(m)) => {
                eprintln!("sh: syntax error: {m}");
                return 2;
            }
        }
    }
    sh.status
}

fn main(args: Args) -> i32 {
    let argv: Vec<&str> = args.iter().collect();
    let mut sh = Shell {
        vars: BTreeMap::new(),
        funcs: BTreeMap::new(),
        aliases: BTreeMap::new(),
        args: Vec::new(),
        name: "sh".into(),
        status: 0,
        last_bg: 0,
        flow: Flow::None,
        loops: 0,
        func_depth: 0,
        jobs: Vec::new(),
        job_control: false,
        tty: 0,
        pgid: 0,
        sane: None,
        editor: Editor::new(HISTORY_MAX),
    };
    // The environment we were started with is exported to the commands we start.
    for e in libsys::env() {
        if let Some((k, v)) = e.split_once('=') {
            if shlang::is_name(k) {
                sh.vars.insert(k.into(), Var { value: v.into(), exported: true });
            }
        }
    }
    // A login shell is started as `-sh` (or with `-l`).
    let mut rest = &argv[argv.len().min(1)..];
    let mut login = argv.first().is_some_and(|a| a.starts_with('-'));
    if rest.first() == Some(&"-l") {
        login = true;
        rest = &rest[1..];
    }
    // Things every shell knows even when nobody set them.
    let user = passwd_entry(io::getuid());
    if sh.get("PATH").is_none() {
        sh.export("PATH", Some(DEFAULT_PATH));
    }
    if sh.get("USER").is_none() {
        let name = user.as_ref().map_or_else(|| format!("{}", io::getuid()), |u| u.name.clone());
        sh.export("USER", Some(&name));
    }
    if sh.get("HOME").is_none() {
        sh.export("HOME", Some(user.as_ref().map_or("/", |u| u.home.as_str())));
    }
    sh.export("SHELL", Some("/bin/sh"));
    sh.set("PWD", &io::getcwd());
    if login {
        builtins::source(&mut sh, "/etc/profile", &[], false);
        if let Some(home) = sh.get("HOME").map(String::from) {
            builtins::source(&mut sh, &format!("{}/.profile", home.trim_end_matches('/')), &[], false);
        }
        sh.flow = Flow::None;
    }
    match rest {
        // sh -c 'commands' [name args...]
        ["-c", cmd, more @ ..] => {
            if let Some((name, args)) = more.split_first() {
                sh.name = (*name).into();
                sh.args = args.iter().map(|a| String::from(*a)).collect();
            }
            sh.run_text(cmd);
            sh.status
        }
        ["-c"] => {
            eprintln!("sh: -c needs a command");
            2
        }
        // sh script [args...]
        [script, more @ ..] => {
            let text = match io::read_file(script) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("sh: {script}: {}", e.name());
                    return 127;
                }
            };
            sh.name = (*script).into();
            sh.args = more.iter().map(|a| String::from(*a)).collect();
            sh.run_text(&String::from_utf8_lossy(&text));
            sh.status
        }
        [] if io::isatty(0) => {
            // Keep our own handle on the terminal: handle 0 may be redirected by a command.
            sh.tty = io::dup_above(0, 10).unwrap_or(0);
            sh.job_control = true;
            interactive(&mut sh)
        }
        [] => from_stdin(&mut sh),
    }
}

libsys::entry!(main);
