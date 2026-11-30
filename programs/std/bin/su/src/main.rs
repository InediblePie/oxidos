//! The privileged account commands, one set-user-id-root program under three names:
//!
//! ```text
//! su [-] [-l] [USER] [-c COMMAND]   become USER (default root): asks USER's password
//! sudo [-u USER] COMMAND [ARGS...]  run one command as USER (default root): asks *your*
//!                                   password; only for root and members of `wheel`
//! sudo -s | -i                      a shell (-i: a login shell) as root
//! passwd [USER]                     change your password (root: anyone's)
//! ```
//!
//! It runs with effective user root (mode 4755) and decides everything from the *real* user
//! id, the caller. It is a separate program from `box` because the set-user-id bit belongs on
//! as little code as possible. `sudo` remembers a correct password for five minutes per user
//! (`/var/lib/sudo/UID`, root-only).
use std::os::rustos::fs::MetadataExt;
use std::os::rustos::process::{CommandExt, getuid, setgid, setuid};
use std::process::Command;
use utils::{Accounts, User, fail, find_user, is_admin, lock_accounts, read_password, shadow_hash, users};

const SUDO_DIR: &str = "/var/lib/sudo";
const SUDO_TIMEOUT_SECS: u64 = 300;
const SAFE_PATH: &str = "/bin:/usr/bin";

fn me() -> User {
    let uid = getuid();
    users().into_iter().find(|u| u.uid == uid).unwrap_or_else(|| fail("su", &format!("uid {uid} has no account in /etc/passwd")))
}

/// Ask for `who`'s password (up to three times). `Ok` also when the account has none.
fn authenticate(prog: &str, who: &User, prompt: &str) -> bool {
    let stored = shadow_hash(&who.name).unwrap_or_else(|| accounts::LOCKED.into());
    if !accounts::needs_password(&stored) {
        return true;
    }
    for _ in 0..3 {
        let Some(pw) = read_password(prompt) else { return false };
        if accounts::check_password(&pw, &stored) == accounts::Check::Ok {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        eprintln!("{prog}: wrong password");
    }
    false
}

/// Become `u` (real and effective ids) and run `cmd`, or `u`'s shell. Never returns.
fn run_as(prog: &str, u: &User, cmd: Option<Vec<String>>, login: bool, keep_env: bool) -> ! {
    if let Err(e) = setgid(u.gid).and_then(|_| setuid(u.uid)) {
        fail(prog, &format!("cannot become {}: {}", u.name, utils::msg(&e)));
    }
    let shell = if u.shell.is_empty() { "/bin/sh".to_string() } else { u.shell.clone() };
    let mut c = match &cmd {
        Some(argv) => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        None => {
            let mut c = Command::new(&shell);
            if login {
                c.arg0(format!("-{}", shell.rsplit('/').next().unwrap_or("sh")));
            }
            c
        }
    };
    if login || !keep_env {
        let term = std::env::var("TERM").unwrap_or_else(|_| "vt100".into());
        c.env_clear().env("TERM", term);
    }
    c.env("HOME", &u.home).env("USER", &u.name).env("LOGNAME", &u.name).env("SHELL", &shell).env("PATH", SAFE_PATH);
    if login {
        let _ = std::env::set_current_dir(&u.home);
    }
    let e = c.exec();
    let what = cmd.map_or(shell, |c| c[0].clone());
    eprintln!("{prog}: {what}: {}", utils::msg(&e));
    std::process::exit(if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 })
}

fn su(args: Vec<String>) {
    let mut login = false;
    let mut target = None;
    let mut cmd = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-" | "-l" | "--login" => login = true,
            "-c" => cmd = Some(it.next().unwrap_or_else(|| utils::usage_error("su", "-c needs a command"))),
            "-h" | "--help" => utils::usage_error("su", "usage: su [-] [USER] [-c COMMAND]"),
            _ if target.is_none() && !a.starts_with('-') => target = Some(a),
            o => utils::usage_error("su", &format!("unknown option {o}")),
        }
    }
    let name = target.unwrap_or_else(|| "root".into());
    let Some(u) = users().into_iter().find(|u| u.name == name) else { fail("su", &format!("no user '{name}'")) };
    if getuid() != 0 && !authenticate("su", &u, "Password: ") {
        fail("su", "authentication failed");
    }
    run_as("su", &u, cmd.map(|c| vec!["/bin/sh".into(), "-c".into(), c]), login, true)
}

/// Was `uid`'s password given to sudo in the last few minutes?
fn sudo_fresh(uid: u32) -> bool {
    let p = format!("{SUDO_DIR}/{uid}");
    let Ok(m) = std::fs::symlink_metadata(&p) else { return false };
    let now = std::time::SystemTime::now();
    m.is_file() && m.uid() == 0 && m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|d| d.as_secs() < SUDO_TIMEOUT_SECS)
}

fn sudo_remember(uid: u32) {
    let _ = std::fs::create_dir_all(SUDO_DIR);
    let _ = std::os::rustos::fs::chmod(SUDO_DIR, 0o700);
    let _ = std::fs::write(format!("{SUDO_DIR}/{uid}"), b"");
}

fn sudo(args: Vec<String>) {
    let mut target = "root".to_string();
    let mut shell = false;
    let mut login = false;
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-u" => {
                i += 1;
                target = args.get(i).cloned().unwrap_or_else(|| utils::usage_error("sudo", "-u needs a user"));
            }
            "-s" => shell = true,
            "-i" => (shell, login) = (true, true),
            "-k" => {
                let _ = std::fs::remove_file(format!("{SUDO_DIR}/{}", getuid()));
                return;
            }
            "--" => {
                i += 1;
                break;
            }
            o => utils::usage_error("sudo", &format!("unknown option {o} (usage: sudo [-u USER] COMMAND | -s | -i | -k)")),
        }
        i += 1;
    }
    let cmd: Vec<String> = args[i..].to_vec();
    if cmd.is_empty() && !shell {
        utils::usage_error("sudo", "usage: sudo [-u USER] COMMAND [ARGS...] | sudo -s | sudo -i");
    }
    let caller = me();
    if !is_admin(&caller) {
        fail("sudo", &format!("{} may not use sudo (only members of the 'wheel' group; root can add you with: usermod -aG wheel {})", caller.name, caller.name));
    }
    if caller.uid != 0 && !sudo_fresh(caller.uid) {
        if !authenticate("sudo", &caller, &format!("[sudo] password for {}: ", caller.name)) {
            fail("sudo", "authentication failed");
        }
        sudo_remember(caller.uid);
    }
    let Some(u) = find_user(&target).filter(|u| users().iter().any(|x| x.uid == u.uid)) else { fail("sudo", &format!("no user '{target}'")) };
    run_as("sudo", &u, (!cmd.is_empty()).then_some(cmd), login, !login)
}

fn passwd(args: Vec<String>) {
    let caller = me();
    let name = match args.first() {
        Some(n) if n.starts_with('-') => utils::usage_error("passwd", "usage: passwd [USER]"),
        Some(n) => n.clone(),
        None => caller.name.clone(),
    };
    if caller.uid != 0 && name != caller.name {
        fail("passwd", "only root can change another user's password");
    }
    let Some(u) = users().into_iter().find(|u| u.name == name) else { fail("passwd", &format!("no user '{name}'")) };
    if caller.uid != 0 {
        let stored = shadow_hash(&u.name).unwrap_or_default();
        if accounts::needs_password(&stored) {
            let Some(old) = read_password("Current password: ") else { std::process::exit(1) };
            if accounts::check_password(&old, &stored) != accounts::Check::Ok {
                std::thread::sleep(std::time::Duration::from_secs(2));
                fail("passwd", "wrong password; nothing was changed");
            }
        }
    }
    eprintln!("Changing the password of {name}.");
    let Some(p1) = read_password("New password: ") else { std::process::exit(1) };
    let Some(p2) = read_password("Retype the new password: ") else { std::process::exit(1) };
    if p1 != p2 {
        fail("passwd", "the passwords differ; nothing was changed");
    }
    if p1.is_empty() && caller.uid != 0 {
        fail("passwd", "the password may not be empty");
    }
    if p1.is_empty() {
        eprintln!("passwd: warning: {name} now has no password (anyone at the console can log in)");
    }
    let hash = if p1.is_empty() { String::new() } else { utils::new_hash(&p1) };
    let _lock = lock_accounts().unwrap_or_else(|e| fail("passwd", &utils::msg(&e)));
    let mut a = Accounts::load();
    accounts::set_hash(&mut a.shadow, &name, &hash);
    a.save().unwrap_or_else(|e| fail("passwd", &format!("cannot write /etc/shadow: {}", utils::msg(&e))));
    eprintln!("passwd: password changed");
}

fn main() {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    let name = argv0.rsplit('/').next().unwrap_or("su").trim_start_matches('-').to_string();
    let rest: Vec<String> = args.collect();
    if std::os::rustos::process::geteuid() != 0 {
        fail(&name, "this program must be owned by root and set-user-id (mode 4755)");
    }
    match name.as_str() {
        "sudo" => sudo(rest),
        "passwd" => passwd(rest),
        _ => su(rest),
    }
}
