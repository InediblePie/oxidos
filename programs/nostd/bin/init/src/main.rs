#![no_std]
#![no_main]

//! PID 1: start the service manager, keep a login session running on the console and reap
//! orphaned processes.
//!
//! The service manager (`/bin/serviced`, ADR 0020) is started again if it dies, a few times.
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

/// The generator's seed file (ADR 0022): feed last boot's seed to the kernel's generator, then
/// replace it with a new one at once, so no seed is ever used twice even if the machine is
/// switched off without a clean shutdown. The kernel is already seeded from the CPU and timing;
/// this adds to that and is the only source on CPUs without `rdseed`/`rdrand`.
fn random_seed() {
    const SEED: &str = "/var/lib/random-seed";
    const NEW: &str = "/var/lib/random-seed.new";
    if io::mkdir("/var/lib").is_ok() {
        let _ = io::chmod("/var/lib", 0o700);
    }
    let Ok(rng) = io::open("/dev/random", io::open::READ | io::open::WRITE) else { return };
    if let Ok(old) = io::read_file(SEED) {
        let _ = io::write_all(rng, &old);
    }
    let mut fresh = [0u8; 64];
    if io::read(rng, &mut fresh).is_ok() {
        if let Ok(f) = io::open(NEW, io::open::WRITE | io::open::CREATE | io::open::TRUNC) {
            let _ = io::chmod(NEW, 0o600);
            let ok = io::write_all(f, &fresh).is_ok();
            let _ = io::close(f);
            if ok {
                let _ = io::rename(NEW, SEED);
            }
        }
    }
    let _ = io::close(rng);
}

/// The service manager, kept running.
struct Manager {
    pid: Option<u64>,
    starts: u32,
}

/// A manager that keeps dying is left dead after this many starts.
const MANAGER_STARTS: u32 = 5;

impl Manager {
    fn start(&mut self) {
        if self.starts >= MANAGER_STARTS {
            return;
        }
        self.starts += 1;
        // No standard input; its few messages go to the console.
        self.pid = io::spawn("/bin/serviced", &["serviced"], &ENV, &[(1, 1), (2, 2)]).ok();
    }

    /// `pid` was reaped: was that the manager?
    fn reaped(&mut self, pid: u64) {
        if self.pid == Some(pid) {
            self.start();
            // Not while shutting down, when nothing can be started any more.
            if self.pid.is_some() {
                println!("init: the service manager died; started it again");
            }
        }
    }
}

/// Run one session; returns false if it could not be started at all.
fn session(manager: &mut Manager) -> bool {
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
            Ok((p, _)) => manager.reaped(p), // or an orphan
            Err(_) => return true,
        }
    }
}

fn main(_args: Args) -> i32 {
    random_seed();
    let mut manager = Manager { pid: None, starts: 0 };
    manager.start();
    loop {
        if !session(&mut manager) {
            io::sleep_ms(1000);
        }
    }
}

libsys::entry!(main);
