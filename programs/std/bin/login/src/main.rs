//! `login [-f USER [-c COMMAND] | -r]`: ask for a user name and password on the terminal and start that
//! user's shell (a login shell: `/etc/profile`, `~/.profile`). Run as root by `init` on the
//! console. `-f USER` logs USER in without asking (automatic login, configured by
//! `/etc/autologin`). `-r` is a login over the network (`telnetd`): a password is always asked
//! for, accounts without one are refused, and there are three tries within a minute.
use std::io::Read;
use std::os::rustos::io::{PollFd, dup, poll, poll_events as ev};
use std::os::rustos::process::{CommandExt, setgid, setuid};
use std::os::rustos::tty;
use std::time::{Duration, Instant};
use utils::{User, find_user, shadow_hash};

const REMOTE_TRIES: u32 = 3;
const REMOTE_TIME: Duration = Duration::from_secs(60);

fn start_session(u: &User, command: Option<&str>) -> ! {
    // Group first: after setuid we may no longer change it.
    if let Err(e) = setgid(u.gid).and_then(|_| setuid(u.uid)) {
        utils::fail("login", &format!("cannot switch to {}: {}", u.name, utils::msg(&e)));
    }
    let home = if std::path::Path::new(&u.home).is_dir() { u.home.clone() } else { "/".to_string() };
    if std::env::set_current_dir(&home).is_err() {
        let _ = std::env::set_current_dir("/");
    }
    if command.is_none()
        && let Ok(motd) = std::fs::read("/etc/motd")
    {
        utils::out(&motd);
    }
    let shell = if u.shell.is_empty() { "/bin/sh" } else { &u.shell };
    let base = shell.rsplit('/').next().unwrap_or("sh");
    let term = std::env::var("TERM").unwrap_or_else(|_| "vt100".into());
    let mut cmd = std::process::Command::new(shell);
    // A command (`sshd`'s exec request) runs in a plain shell, a session in a login shell.
    match command {
        Some(c) => cmd.arg0(base).arg("-c").arg(c),
        None => cmd.arg0(format!("-{base}")),
    };
    let e = cmd
        .env_clear()
        .env("HOME", &home)
        .env("USER", &u.name)
        .env("LOGNAME", &u.name)
        .env("SHELL", shell)
        .env("PATH", "/bin:/usr/bin")
        .env("TERM", term)
        .exec();
    utils::fail("login", &format!("{shell}: {}", utils::msg(&e)))
}

/// A line typed on standard input, or `None` at its end or at `deadline`. Read a byte at a
/// time, so that nothing typed ahead is left in a buffer that the shell never sees.
fn line_by(deadline: Instant) -> Option<String> {
    let mut input = dup(0).ok()?;
    let mut line = Vec::new();
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut fds = [PollFd { handle: 0, events: ev::IN, revents: 0 }];
        if poll(&mut fds, left.as_millis() as i64).ok()? == 0 {
            return None;
        }
        let mut byte = [0u8];
        if input.read(&mut byte).ok()? == 0 {
            return None;
        }
        if byte[0] == b'\n' {
            return Some(String::from_utf8_lossy(&line).into_owned());
        }
        if line.len() < 256 {
            line.push(byte[0]);
        }
    }
}

/// Ask over the network: `echo` off for the password.
fn ask_by(prompt: &str, echo: bool, deadline: Instant) -> String {
    let stdin = std::io::stdin();
    let saved = tty::modes(&stdin).ok().filter(|_| !echo);
    if let Some(mut quiet) = saved {
        quiet.set_echo(false);
        let _ = tty::set_modes(&stdin, &quiet);
    }
    utils::out(prompt.as_bytes());
    let line = line_by(deadline);
    if let Some(m) = saved {
        let _ = tty::set_modes(&stdin, &m);
        utils::out(b"\n");
    }
    line.unwrap_or_else(|| {
        utils::out(b"\nlogin: giving up\n");
        std::process::exit(1)
    })
}

fn remote() -> ! {
    let host = utils::hostname();
    utils::out(format!("\nrust_os on {host}\n\n").as_bytes());
    let deadline = Instant::now() + REMOTE_TIME;
    let mut failures = 0;
    while failures < REMOTE_TRIES {
        let name = ask_by(&format!("{host} login: "), true, deadline).trim().to_string();
        if name.is_empty() {
            continue;
        }
        let password = ask_by("Password: ", false, deadline);
        let user = utils::users().into_iter().find(|u| u.name == name);
        // An account without a password counts as locked here.
        let stored = user.as_ref().and_then(|u| shadow_hash(&u.name)).filter(|h| accounts::needs_password(h));
        let stored = stored.unwrap_or_else(|| accounts::LOCKED.to_string());
        match user {
            Some(u) if accounts::check_password(&password, &stored) == accounts::Check::Ok => start_session(&u, None),
            _ => {
                failures += 1;
                std::thread::sleep(Duration::from_secs(2));
                utils::out(b"Login incorrect\n\n");
            }
        }
    }
    std::process::exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::os::rustos::process::geteuid() != 0 {
        utils::fail("login", "must be started by root (use su to change user)");
    }
    if args == ["-r"] {
        remote();
    }
    // `-f USER` (and `-c COMMAND`, from `sshd`: run it instead of a shell).
    let forced = match &args[..] {
        [f, name] if f == "-f" => Some((name, None)),
        [f, name, c, cmd] if f == "-f" && c == "-c" => Some((name, Some(cmd.as_str()))),
        _ => None,
    };
    if let Some((name, command)) = forced {
        match find_user(name) {
            Some(u) if utils::users().iter().any(|x| x.name == u.name) => start_session(&u, command),
            _ => utils::fail("login", &format!("no user '{name}'")),
        }
    }
    let host = utils::hostname();
    utils::out(format!("\nrust_os on {host}\n\n").as_bytes());
    let mut failures = 0;
    loop {
        let Some(name) = utils::ask(&format!("{host} login: ")) else { std::process::exit(1) };
        if name.is_empty() {
            continue;
        }
        let user = utils::users().into_iter().find(|u| u.name == name);
        // An unknown user still gets the password question, so names cannot be probed.
        let stored = user.as_ref().and_then(|u| shadow_hash(&u.name)).unwrap_or_else(|| accounts::LOCKED.to_string());
        let check = if accounts::needs_password(&stored) {
            let Some(pw) = utils::read_password("Password: ") else { std::process::exit(1) };
            accounts::check_password(&pw, &stored)
        } else {
            accounts::Check::NoPassword
        };
        match (user, check) {
            (Some(u), accounts::Check::Ok | accounts::Check::NoPassword) => start_session(&u, None),
            _ => {
                failures += 1;
                std::thread::sleep(Duration::from_secs(2));
                eprintln!("Login incorrect\n");
                if failures >= 5 {
                    std::thread::sleep(Duration::from_secs(10));
                    failures = 0;
                }
            }
        }
    }
}
