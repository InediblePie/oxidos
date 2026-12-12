//! `scp [-r] [-P PORT] [-i KEYFILE] [-o OPTION] [-q] SOURCE... TARGET`: copy files over SSH
//! with the classic scp protocol (`scp -O` on OpenSSH 9 and later). One side is `[user@]host:path`,
//! the other a local path; copies between two remote hosts are not supported.
//!
//! The same program is the far end: `scp -t TARGET` receives and `scp -f SOURCE...` sends, over
//! its standard input and output; that is how `sshd` and a remote `scp -O` use it.
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const USAGE: &str = "usage: scp [-r] [-P port] [-i keyfile] [-o option] [-q] source ... target";

/// `host:path` (a colon before any slash): returns the host part (with `user@`) and the path.
fn remote(arg: &str) -> Option<(&str, &str)> {
    let colon = arg.find(':')?;
    if arg[..colon].contains('/') {
        return None;
    }
    Some((&arg[..colon], &arg[colon + 1..]))
}

/// A word for the remote shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn serve(sink: bool, recursive: bool, dir: bool, paths: &[String]) -> i32 {
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let r = if sink {
        let [target] = paths else { utils::usage_error("scp", USAGE) };
        scpproto::sink(&PathBuf::from(target), recursive, dir, &mut input, &mut output)
    } else {
        let list: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        scpproto::source(&list, recursive, &mut input, &mut output)
    };
    let _ = output.flush();
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("scp: {}", e.to_string().trim_start_matches("scp: "));
            1
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let (mut recursive, mut to, mut from, mut dir) = (false, false, false, false);
    let mut ssh_args: Vec<String> = Vec::new();
    let mut paths = Vec::new();
    while let Some(a) = args.next() {
        if a == "--" {
            paths.extend(args.by_ref());
            break;
        }
        if !a.starts_with('-') || a == "-" {
            paths.push(a);
            continue;
        }
        let mut chars = a[1..].char_indices();
        while let Some((i, c)) = chars.next() {
            let tail = a[1 + i + c.len_utf8()..].to_string();
            match c {
                'r' => recursive = true,
                'q' => {}
                't' => to = true,
                'f' => from = true,
                'd' => dir = true,
                'p' | 'v' | 'O' | 'B' | 'C' | 'T' => {}
                'P' | 'i' | 'o' | 'F' | 'S' | 'c' | 'l' => {
                    let v = if tail.is_empty() { args.next().unwrap_or_else(|| utils::usage_error("scp", &format!("-{c} needs a value"))) } else { tail };
                    match c {
                        'P' => ssh_args.extend(["-p".into(), v]),
                        'i' | 'o' => ssh_args.extend([format!("-{c}"), v]),
                        _ => {}
                    }
                    break;
                }
                _ => utils::usage_error("scp", &format!("unknown option -{c}\n{USAGE}")),
            }
        }
    }
    if to || from {
        std::process::exit(serve(to, recursive, dir, &paths));
    }
    if paths.len() < 2 {
        utils::usage_error("scp", USAGE);
    }
    let target = paths.pop().unwrap();
    let remote_sources: Vec<_> = paths.iter().map(|p| remote(p)).collect();
    let code = match (remote(&target), remote_sources.iter().all(Option::is_some)) {
        // Upload: ssh host scp -t, and we are the source.
        (Some((host, path)), false) if remote_sources.iter().all(Option::is_none) => {
            let cmd = format!("scp -t {}{}{}", if recursive { "-r " } else { "" }, if paths.len() > 1 { "-d " } else { "" }, quote(if path.is_empty() { "." } else { path }));
            let mut child = spawn_ssh(&ssh_args, host, &cmd);
            let (mut to_ssh, mut from_ssh) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
            let list: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            let r = scpproto::source(&list, recursive, &mut from_ssh, &mut to_ssh);
            drop(to_ssh);
            let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(255);
            match r {
                Ok(()) if status == 0 => 0,
                Ok(()) => status,
                Err(e) => {
                    eprintln!("scp: {}", e.to_string().trim_start_matches("scp: "));
                    1
                }
            }
        }
        // Download: ssh host scp -f, and we are the sink.
        (None, true) => {
            let mut code = 0;
            let multiple = paths.len() > 1;
            let mut hosts: Vec<&str> = remote_sources.iter().flatten().map(|(h, _)| *h).collect();
            hosts.dedup();
            if hosts.len() != 1 {
                utils::fail("scp", "all sources must be on the same host");
            }
            let list: Vec<String> = remote_sources.iter().flatten().map(|(_, p)| quote(if p.is_empty() { "." } else { p })).collect();
            let cmd = format!("scp -f {}{}", if recursive { "-r " } else { "" }, list.join(" "));
            let mut child = spawn_ssh(&ssh_args, hosts[0], &cmd);
            let (mut to_ssh, mut from_ssh) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
            let r = scpproto::sink(&PathBuf::from(&target), recursive, multiple, &mut from_ssh, &mut to_ssh);
            drop(to_ssh);
            let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(255);
            if let Err(e) = r {
                eprintln!("scp: {}", e.to_string().trim_start_matches("scp: "));
                code = 1;
            } else if status != 0 {
                code = status;
            }
            code
        }
        _ => utils::fail("scp", "exactly one side must be remote (host:path)"),
    };
    std::process::exit(code);
}

fn spawn_ssh(ssh_args: &[String], host: &str, command: &str) -> std::process::Child {
    Command::new("ssh")
        .args(ssh_args)
        .arg("-T")
        .arg(host)
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| utils::fail("scp", &format!("cannot run ssh: {}", utils::msg(&e))))
}
