//! `env [-i] [NAME=VALUE...] [COMMAND [ARGS...]]`: run a command with a changed environment,
//! or print the environment.
use std::os::rustos::process::CommandExt;

pub fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let clear = args.peek().is_some_and(|a| a == "-i");
    if clear {
        args.next();
    }
    let mut cmd_args = Vec::new();
    let mut vars = Vec::new();
    for a in args {
        if cmd_args.is_empty() && a.contains('=') && !a.starts_with('=') {
            vars.push(a);
        } else {
            cmd_args.push(a);
        }
    }
    if cmd_args.is_empty() {
        let mut s = String::new();
        if !clear {
            for (k, v) in std::env::vars() {
                if !vars.iter().any(|x| x.split_once('=').is_some_and(|(n, _)| n == k)) {
                    s.push_str(&format!("{k}={v}\n"));
                }
            }
        }
        for v in &vars {
            s.push_str(v);
            s.push('\n');
        }
        utils::out(s.as_bytes());
        return;
    }
    let mut c = std::process::Command::new(&cmd_args[0]);
    c.args(&cmd_args[1..]);
    if clear {
        c.env_clear();
    }
    for v in &vars {
        let (k, val) = v.split_once('=').unwrap();
        c.env(k, val);
    }
    let e = c.exec();
    eprintln!("env: {}: {}", cmd_args[0], utils::msg(&e));
    std::process::exit(if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 });
}
