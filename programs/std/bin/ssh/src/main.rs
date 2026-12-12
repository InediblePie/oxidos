//! `ssh [-p PORT] [-i KEYFILE] [-l USER] [-o OPTION=VALUE] [-t|-tt|-T] [-q] [user@]host [command...]`
//! (ADR 0022, docs/REMOTE.md). Without a command: a shell on a terminal; with one: that command,
//! whose standard input, output and error are ours and whose exit status becomes ours.
//!
//! Login is by key (`~/.ssh/id_ed25519`, or `-i`) and then by password. The server's host key
//! is checked against `~/.ssh/known_hosts` (`-o StrictHostKeyChecking=yes|accept-new|no|ask`,
//! `-o UserKnownHostsFile=FILE`); a key that has changed is refused. `~.` at the start of a line
//! ends a terminal session. Options this does not know are ignored.
use ssh::client::{Client, Credentials, Event};
use ssh::keys::{self, HostCheck};
use ssh::server::Pty;
use std::fs::File;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::rustos::fs::MetadataExt;
use std::os::rustos::io::{AsRawHandle, PollFd, dup, poll, poll_events as ev};
use std::os::rustos::tty;

const USAGE: &str = "usage: ssh [-p port] [-i keyfile] [-l user] [-o option] [-t|-T] [-q] [user@]host [command ...]";

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Ask,
    AcceptNew,
    Yes,
    No,
}

struct Config {
    host: String,
    port: u16,
    user: String,
    identities: Vec<String>,
    use_keys: bool,
    /// 0: a terminal for a shell only, 1: `-t`, 2: `-tt`, 3: `-T`.
    tty: u8,
    quiet: bool,
    policy: Policy,
    known_hosts: String,
    batch: bool,
    command: Option<String>,
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/root".into())
}

fn current_user() -> String {
    let uid = std::os::rustos::process::getuid();
    utils::users().into_iter().find(|u| u.uid == uid).map_or_else(|| "root".into(), |u| u.name)
}

fn parse_args() -> Config {
    let mut cfg = Config { host: String::new(), port: 22, user: String::new(), identities: Vec::new(), use_keys: true, tty: 0, quiet: false, policy: Policy::Ask, known_hosts: format!("{}/.ssh/known_hosts", home()), batch: false, command: None };
    let mut explicit_user = None;
    let mut args = std::env::args().skip(1).collect::<Vec<_>>().into_iter();
    let option = |cfg: &mut Config, explicit_user: &mut Option<String>, spec: &str| {
        let (k, v) = spec.split_once(['=', ' ']).unwrap_or((spec, ""));
        let v = v.trim();
        match k.to_ascii_lowercase().as_str() {
            "stricthostkeychecking" => {
                cfg.policy = match v.to_ascii_lowercase().as_str() {
                    "yes" | "true" => Policy::Yes,
                    "no" | "off" | "false" => Policy::No,
                    "accept-new" => Policy::AcceptNew,
                    _ => Policy::Ask,
                }
            }
            "userknownhostsfile" => cfg.known_hosts = v.to_string(),
            "batchmode" => cfg.batch = v.eq_ignore_ascii_case("yes"),
            "port" => cfg.port = v.parse().unwrap_or_else(|_| utils::usage_error("ssh", "bad port")),
            "user" => *explicit_user = Some(v.to_string()),
            "identityfile" => cfg.identities.push(v.to_string()),
            "pubkeyauthentication" => cfg.use_keys = !v.eq_ignore_ascii_case("no"),
            _ => {}
        }
    };
    let mut rest: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        if a == "--" {
            rest.extend(args.by_ref());
            break;
        }
        if !a.starts_with('-') || a == "-" {
            rest.push(a);
            rest.extend(args.by_ref()); // the host, then the command: its options are not ours
            break;
        }
        let mut chars = a[1..].char_indices();
        while let Some((i, c)) = chars.next() {
            let value = |args: &mut std::vec::IntoIter<String>| -> String {
                let tail = &a[1 + i + c.len_utf8()..];
                if tail.is_empty() { args.next().unwrap_or_else(|| utils::usage_error("ssh", &format!("-{c} needs a value"))) } else { tail.to_string() }
            };
            match c {
                'p' => {
                    let v = value(&mut args);
                    cfg.port = v.parse().unwrap_or_else(|_| utils::usage_error("ssh", &format!("bad port '{v}'")));
                    break;
                }
                'i' => {
                    cfg.identities.push(value(&mut args));
                    break;
                }
                'l' => {
                    explicit_user = Some(value(&mut args));
                    break;
                }
                'o' => {
                    let v = value(&mut args);
                    option(&mut cfg, &mut explicit_user, &v);
                    break;
                }
                't' => cfg.tty = if cfg.tty == 1 || cfg.tty == 2 { 2 } else { 1 },
                'T' => cfg.tty = 3,
                'q' => cfg.quiet = true,
                'v' | 'x' | 'a' | 'n' | 'N' | 'C' | '4' | '6' => {}
                _ => utils::usage_error("ssh", &format!("unknown option -{c}\n{USAGE}")),
            }
        }
    }
    let mut it = rest.into_iter();
    let target = it.next().unwrap_or_else(|| utils::usage_error("ssh", USAGE));
    let (user, host) = match target.rsplit_once('@') {
        Some((u, h)) => (Some(u.to_string()), h.to_string()),
        None => (None, target),
    };
    cfg.host = host.trim_matches(['[', ']']).to_string();
    cfg.user = user.or(explicit_user).unwrap_or_else(current_user);
    let command: Vec<String> = it.collect();
    if !command.is_empty() {
        cfg.command = Some(command.join(" "));
    }
    cfg
}

// ---- the terminal ----

/// The terminal on standard input or, when that is a pipe, on standard error (like `Term`): the
/// place to ask for a password even when the data comes through a pipe (`scp`).
fn terminal() -> Option<File> {
    for h in [0u32, 2] {
        let Ok(f) = dup(h) else { continue };
        if f.metadata().is_ok_and(|m| m.kind() == 5) && tty::modes(&f).is_ok() {
            return Some(f);
        }
    }
    None
}

fn ask(prompt: &str, echo: bool) -> Option<String> {
    let mut t = terminal()?;
    let saved = tty::modes(&t).ok();
    if let (Some(m), false) = (saved, echo) {
        let mut quiet = m;
        quiet.set_echo(false);
        let _ = tty::set_modes(&t, &quiet);
    }
    let _ = t.write_all(prompt.as_bytes());
    let mut line = Vec::new();
    let mut b = [0u8];
    let ok = loop {
        match t.read(&mut b) {
            Ok(1) if b[0] == b'\n' => break true,
            Ok(1) => line.push(b[0]),
            _ => break !line.is_empty(),
        }
        if line.len() > 1024 {
            break true;
        }
    };
    if let Some(m) = saved {
        let _ = tty::set_modes(&t, &m);
    }
    if !echo {
        let _ = t.write_all(b"\n");
    }
    ok.then(|| String::from_utf8_lossy(&line).trim_end_matches('\r').to_string())
}

/// Raw mode on standard input while a terminal session runs.
struct Raw {
    file: File,
    saved: tty::Modes,
}

impl Raw {
    fn enter() -> Option<Raw> {
        let file = dup(0).ok()?;
        let saved = tty::modes(&file).ok()?;
        tty::set_modes(&file, &saved.raw()).ok()?;
        Some(Raw { file, saved })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = tty::set_modes(&self.file, &self.saved);
    }
}

// ---- trust and credentials ----

struct Creds {
    cfg_host: String,
    spec: String,
    known: String,
    policy: Policy,
    batch: bool,
    quiet: bool,
    identities: Vec<String>,
    explicit: bool,
    use_keys: bool,
    user: String,
}

impl Credentials for Creds {
    fn host_key(&mut self, key: &[u8; 32]) -> bool {
        let fp = keys::fingerprint(&keys::public_blob(key));
        let text = std::fs::read_to_string(&self.known).unwrap_or_default();
        match keys::known_hosts_check(&text, &self.spec, key) {
            HostCheck::Known => return true,
            HostCheck::Changed => {
                eprintln!("@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@");
                eprintln!("@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @");
                eprintln!("@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@");
                eprintln!("Someone could be eavesdropping on you right now (man-in-the-middle attack),");
                eprintln!("or the host key was just changed (a reinstalled machine). The fingerprint of");
                eprintln!("the key now offered by {} is\n{fp}", self.cfg_host);
                eprintln!("If that is expected, remove the old line from {}.", self.known);
                eprintln!("Host key verification failed.");
                return false;
            }
            HostCheck::Unknown => {}
        }
        match self.policy {
            Policy::Yes => {
                eprintln!("No known host key for {} ({fp}) and StrictHostKeyChecking is on.\nHost key verification failed.", self.spec);
                return false;
            }
            Policy::Ask if !self.batch => {
                let q = format!("The authenticity of host '{}' can't be established.\nED25519 key fingerprint is {fp}.\nAre you sure you want to continue connecting (yes/no)? ", self.spec);
                match ask(&q, true) {
                    Some(a) if a.trim() == "yes" => {}
                    Some(_) => {
                        eprintln!("Host key verification failed.");
                        return false;
                    }
                    None => {
                        eprintln!("Host key verification failed (no terminal to ask on; use -o StrictHostKeyChecking=accept-new).");
                        return false;
                    }
                }
            }
            Policy::Ask => {
                eprintln!("Host key verification failed (batch mode).");
                return false;
            }
            Policy::AcceptNew | Policy::No => {}
        }
        // Remember it.
        let path = std::path::Path::new(&self.known);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::os::rustos::fs::chmod(dir, 0o700);
        }
        let line = keys::known_hosts_line(&self.spec, key);
        let saved = std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| f.write_all(line.as_bytes()));
        if saved.is_ok() && !self.quiet {
            eprintln!("Warning: Permanently added '{}' (ED25519) to the list of known hosts.", self.spec);
        }
        true
    }

    fn identities(&mut self) -> Vec<ed25519_dalek::SigningKey> {
        if !self.use_keys {
            return Vec::new();
        }
        let files = if self.identities.is_empty() { vec![format!("{}/.ssh/id_ed25519", home())] } else { self.identities.clone() };
        let mut out = Vec::new();
        for f in files {
            match std::fs::read_to_string(&f) {
                Ok(text) => match keys::parse_private(&text) {
                    Ok((seed, _)) => out.push(ed25519_dalek::SigningKey::from_bytes(&seed)),
                    Err(e) => eprintln!("ssh: {f}: {e}"),
                },
                Err(e) if self.explicit => eprintln!("Warning: Identity file {f} not accessible: {}.", utils::msg(&e)),
                Err(_) => {}
            }
        }
        out
    }

    fn password(&mut self, user: &str, attempt: u32) -> Option<String> {
        if self.batch {
            return None;
        }
        let _ = attempt;
        let prompt = format!("{user}@{}'s password: ", self.cfg_host);
        // SSH_ASKPASS (a program that prints the password) is for when there is no terminal to
        // ask on, or always with SSH_ASKPASS_REQUIRE=force|prefer.
        if let Ok(program) = std::env::var("SSH_ASKPASS")
            && !program.is_empty()
        {
            let use_it = match std::env::var("SSH_ASKPASS_REQUIRE").as_deref() {
                Ok("force" | "prefer") => true,
                Ok("never") => false,
                _ => terminal().is_none(),
            };
            if use_it {
                let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
                let out = std::process::Command::new("/bin/sh").arg("-c").arg(format!("{} {}", q(&program), q(&prompt))).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::inherit()).output();
                return match out {
                    Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).trim_end_matches(['\n', '\r']).to_string()),
                    _ => None,
                };
            }
        }
        ask(&prompt, false)
    }
}

// ---- the session ----

fn is_terminal(h: u32) -> bool {
    dup(h).is_ok_and(|f| f.metadata().is_ok_and(|m| m.kind() == 5) && tty::modes(&f).is_ok())
}

fn run(cfg: Config) -> i32 {
    let stdin_tty = is_terminal(0);
    let want_pty = match cfg.tty {
        3 => false,
        2 => true,
        1 => stdin_tty || cfg.command.is_none(),
        _ => cfg.command.is_none() && stdin_tty,
    };
    if cfg.tty == 1 && !stdin_tty && !cfg.quiet {
        eprintln!("Pseudo-terminal will not be allocated because stdin is not a terminal.");
    }
    let out_file = dup(1);
    let size = out_file.as_ref().ok().and_then(|f| tty::window_size(f).ok()).filter(|&(c, r)| c > 0 && r > 0).unwrap_or((80, 24));
    let pty = want_pty.then(|| Pty { term: std::env::var("TERM").unwrap_or_else(|_| "vt100".into()), cols: size.0 as u32, rows: size.1 as u32 });

    let mut sock = match TcpStream::connect((cfg.host.as_str(), cfg.port)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ssh: connect to host {} port {}: {}", cfg.host, cfg.port, utils::msg(&e));
            return 255;
        }
    };
    let creds = Creds {
        cfg_host: cfg.host.clone(),
        spec: keys::host_spec(&cfg.host, cfg.port),
        known: cfg.known_hosts.clone(),
        policy: cfg.policy,
        batch: cfg.batch,
        quiet: cfg.quiet,
        identities: cfg.identities.clone(),
        explicit: !cfg.identities.is_empty(),
        use_keys: cfg.use_keys,
        user: cfg.user.clone(),
    };
    let _ = &creds.user;
    let mut urandom = File::open("/dev/urandom").expect("/dev/urandom");
    let mut client = Client::new(&cfg.user, pty.clone(), cfg.command.clone(), creds, Box::new(move |b: &mut [u8]| urandom.read_exact(b).expect("random bytes")));

    let mut out = dup(1).expect("stdout");
    let mut err = dup(2).expect("stderr");
    let mut input = dup(0).expect("stdin");
    let mut raw: Option<Raw> = None;
    let mut started = false;
    let mut stdin_open = true;
    let (mut status, mut signal): (Option<u32>, Option<String>) = (None, None);
    let (mut at_line_start, mut tilde) = (true, false);
    let mut last_size = size;
    let mut buf = vec![0u8; 16 * 1024];
    let mut aborted = false;

    'main: loop {
        if client.has_output() && sock.write_all(&client.take_output()).is_err() {
            break;
        }
        while let Some(e) = client.next_event() {
            match e {
                Event::Banner(t) => {
                    if !cfg.quiet {
                        let _ = err.write_all(t.as_bytes());
                    }
                }
                Event::Authenticated => {}
                Event::Started => {
                    started = true;
                    if want_pty && stdin_tty {
                        raw = Raw::enter();
                    }
                }
                Event::Data(d) => {
                    let _ = out.write_all(&d);
                }
                Event::Stderr(d) => {
                    let _ = err.write_all(&d);
                }
                Event::ExitStatus(s) => status = Some(s),
                Event::ExitSignal(s) => signal = Some(s),
                Event::Eof => {}
                Event::Closed => {}
            }
        }
        if client.is_closed() && !client.has_output() {
            break;
        }
        // Wait for the server, and for the keyboard once the session runs.
        let reading_input = started && stdin_open && client.pending_len() < 64 * 1024;
        let mut fds = vec![PollFd { handle: sock.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
        if reading_input {
            fds.push(PollFd { handle: input.as_raw_handle() as i32, events: ev::IN, revents: 0 });
        }
        if poll(&mut fds, 200).is_err() {
            continue;
        }
        if fds[0].revents != 0 {
            match sock.read(&mut buf) {
                Ok(0) | Err(_) => {
                    if !client.is_closed() && client.failure().is_none() && status.is_none() {
                        eprintln!("ssh: Connection to {} closed by remote host.", cfg.host);
                    }
                    break;
                }
                Ok(n) => {
                    if client.receive(&buf[..n]).is_err() {
                        // The reason is in `failure`; what is still queued (our goodbye) goes out.
                        let _ = sock.write_all(&client.take_output());
                        break;
                    }
                }
            }
        }
        if reading_input && fds.len() > 1 && fds[1].revents != 0 {
            match input.read(&mut buf) {
                Ok(0) | Err(_) => {
                    stdin_open = false;
                    client.send_eof();
                }
                Ok(n) => {
                    if want_pty {
                        let mut send = Vec::with_capacity(n);
                        for &b in &buf[..n] {
                            if tilde {
                                tilde = false;
                                match b {
                                    b'.' => {
                                        aborted = true;
                                        break 'main;
                                    }
                                    b'~' => send.push(b'~'),
                                    _ => send.extend([b'~', b]),
                                }
                                at_line_start = b == b'\r' || b == b'\n';
                                continue;
                            }
                            if at_line_start && b == b'~' {
                                tilde = true;
                                continue;
                            }
                            send.push(b);
                            at_line_start = b == b'\r' || b == b'\n';
                        }
                        client.send_data(&send);
                    } else {
                        client.send_data(&buf[..n]);
                    }
                }
            }
        }
        // The terminal may have been resized.
        if started && want_pty {
            if let Some(now) = out_file.as_ref().ok().and_then(|f| tty::window_size(f).ok()).filter(|&(c, r)| c > 0 && r > 0) {
                if now != last_size {
                    last_size = now;
                    client.window_change(now.0 as u32, now.1 as u32);
                }
            }
        }
    }
    let _ = sock.write_all(&client.take_output());
    drop(raw);
    if aborted {
        eprintln!("\r\nConnection to {} closed.", cfg.host);
        return 255;
    }
    if let Some(why) = client.failure() {
        if why.starts_with("Permission denied") {
            eprintln!("{}@{}: {why}", cfg.user, cfg.host);
        } else {
            eprintln!("ssh: {why}");
        }
        return 255;
    }
    if want_pty && !cfg.quiet {
        eprintln!("Connection to {} closed.", cfg.host);
    }
    match (status, signal) {
        (Some(s), _) => s.min(255) as i32,
        (None, Some(sig)) => {
            eprintln!("ssh: the remote command was killed by signal {sig}");
            255
        }
        _ => 255,
    }
}

fn main() {
    std::process::exit(run(parse_args()));
}
