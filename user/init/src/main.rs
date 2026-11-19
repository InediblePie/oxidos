#![no_std]
#![no_main]

//! PID 1: keep a login session running on the console and reap orphaned processes.
//!
//! Each session is `/bin/login` (it asks for a user name and password and starts that user's
//! shell). If `/etc/autologin` names a user, the session is `login -f USER` instead: no
//! questions (the installer stick and development images log root in this way). When the
//! session ends (`exit`, Ctrl-D) a new one starts. Without `/bin/login` the console gets a
//! root shell, as before user accounts existed.

extern crate alloc;
use alloc::string::String;
use libsys::io;
use libsys::{Args, println};

const ENV: [&str; 2] = ["TERM=vt100", "PATH=/bin:/usr/bin"];

fn read_trimmed(path: &str) -> Option<String> {
    let b = io::read_file(path).ok()?;
    let s = String::from_utf8_lossy(&b).trim().into();
    Some(s).filter(|s: &String| !s.is_empty())
}

/// Run one session; returns false if it could not be started at all.
fn session() -> bool {
    let stdio = [(0, 0), (1, 1), (2, 2)];
    let autologin = read_trimmed("/etc/autologin");
    let started = match &autologin {
        Some(user) => io::spawn("/bin/login", &["login", "-f", user], &ENV, &stdio),
        None => io::spawn("/bin/login", &["login"], &ENV, &stdio),
    };
    let pid = match started {
        Ok(pid) => pid,
        // The system is shutting down: nothing new may start, and nothing needs to.
        Err(libsys::abi::Errno::Again) => {
            io::sleep_ms(1000);
            return true;
        }
        Err(e) => {
            println!("init: cannot start /bin/login ({}); starting a root shell", e.name());
            match io::spawn("/bin/sh", &["-sh"], &ENV, &stdio) {
                Ok(pid) => pid,
                Err(e) => {
                    println!("init: cannot start a shell: {}", e.name());
                    return false;
                }
            }
        }
    };
    loop {
        match io::wait(0) {
            Ok((p, _)) if p == pid => return true,
            Ok(_) => {} // reaped an orphan
            Err(_) => return true,
        }
    }
}

fn main(_args: Args) -> i32 {
    loop {
        if !session() {
            io::sleep_ms(1000);
        }
    }
}

libsys::entry!(main);
