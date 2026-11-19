//! `login [-f USER]`: ask for a user name and password on the terminal and start that user's
//! shell (a login shell: `/etc/profile`, `~/.profile`). Run as root by `init` on the console.
//! `-f USER` logs USER in without asking (automatic login, configured by `/etc/autologin`).
use std::os::rustos::process::{CommandExt, setgid, setuid};
use utils::{User, find_user, shadow_hash};

fn start_session(u: &User) -> ! {
    // Group first: after setuid we may no longer change it.
    if let Err(e) = setgid(u.gid).and_then(|_| setuid(u.uid)) {
        utils::fail("login", &format!("cannot switch to {}: {}", u.name, utils::msg(&e)));
    }
    let home = if std::path::Path::new(&u.home).is_dir() { u.home.clone() } else { "/".to_string() };
    if std::env::set_current_dir(&home).is_err() {
        let _ = std::env::set_current_dir("/");
    }
    if let Ok(motd) = std::fs::read("/etc/motd") {
        utils::out(&motd);
    }
    let shell = if u.shell.is_empty() { "/bin/sh" } else { &u.shell };
    let base = shell.rsplit('/').next().unwrap_or("sh");
    let term = std::env::var("TERM").unwrap_or_else(|_| "vt100".into());
    let e = std::process::Command::new(shell)
        .arg0(format!("-{base}"))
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

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::os::rustos::process::geteuid() != 0 {
        utils::fail("login", "must be started by root (use su to change user)");
    }
    if let [flag, name] = &args[..] {
        if flag == "-f" {
            match find_user(name) {
                Some(u) if utils::users().iter().any(|x| x.name == u.name) => start_session(&u),
                _ => utils::fail("login", &format!("no user '{name}'")),
            }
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
            (Some(u), accounts::Check::Ok | accounts::Check::NoPassword) => start_session(&u),
            _ => {
                failures += 1;
                std::thread::sleep(std::time::Duration::from_secs(2));
                eprintln!("Login incorrect\n");
                if failures >= 5 {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    failures = 0;
                }
            }
        }
    }
}
