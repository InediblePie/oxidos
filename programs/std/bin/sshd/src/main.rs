//! `sshd [-p PORT]`: remote logins over SSH (ADR 0022, docs/REMOTE.md). Run as the `ssh`
//! service, which is not enabled unless someone asks.
//!
//! Like `telnetd`, the listener starts `sshd --session` for each connection with the socket as
//! its standard input. A session runs the protocol (`programs/std/lib/ssh`), checks the password
//! against `/etc/shadow` and then starts `login -f USER` on a pseudo-terminal (a shell), or
//! `login -f USER -c COMMAND` (a command: on pipes when no terminal was asked for). Sessions are
//! their own process groups, so stopping or restarting the service leaves the open ones.
//!
//! The host key is an Ed25519 key whose 32 secret bytes are in `/etc/ssh/ssh_host_ed25519_key`
//! (root only), made on first start. The public half is printed to the log, and `sshd -k` shows
//! it in the `ssh-ed25519 AAAA...` form that `known_hosts` uses.
use ssh::{Auth, Event, Server, keys};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::rustos::io::{AsRawHandle, PollFd, dup, openpty, poll, poll_events as ev};
use std::os::rustos::process::{CommandExt, setsid, sig, signal};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: sshd [-p PORT] [-k]";
const MAX_SESSIONS: usize = 8;
const KEY_DIR: &str = "/etc/ssh";
const KEY_FILE: &str = "/etc/ssh/ssh_host_ed25519_key";
/// Nobody who has not logged in within this time keeps the connection.
const LOGIN_TIME: Duration = Duration::from_secs(60);
/// Pause after a wrong password: the guessing rate is the only protection there is.
const FAILURE_DELAY: Duration = Duration::from_secs(2);

/// Checks passwords like `login -r`: the same shadow hashes, accounts without a password are
/// locked, and an unknown name costs as much time as a known one.
struct Shadow;

impl Auth for Shadow {
    fn password(&mut self, user: &str, password: &str) -> bool {
        let account = utils::users().into_iter().find(|u| u.name == user);
        let stored = account.as_ref().and_then(|u| utils::shadow_hash(&u.name)).filter(|h| accounts::needs_password(h));
        let stored = stored.unwrap_or_else(|| accounts::LOCKED.to_string());
        let ok = accounts::check_password(password, &stored) == accounts::Check::Ok && account.is_some();
        if !ok {
            std::thread::sleep(FAILURE_DELAY);
        }
        ok
    }

    fn public_key(&mut self, user: &str, key: &[u8; 32]) -> bool {
        authorized(user).contains(key)
    }
}

/// The keys in `~USER/.ssh/authorized_keys`, if that file may be trusted: owned by the user (or
/// root) and not writable by anyone else, in a `.ssh` directory of the same kind. Otherwise
/// whoever can write there could let themselves in as the user.
fn authorized(user: &str) -> Vec<[u8; 32]> {
    use std::os::rustos::fs::MetadataExt;
    let Some(account) = utils::users().into_iter().find(|u| u.name == user) else { return Vec::new() };
    let dir = format!("{}/.ssh", account.home.trim_end_matches('/'));
    let file = format!("{dir}/authorized_keys");
    let trusted = |path: &str| std::fs::metadata(path).is_ok_and(|m| (m.uid() == account.uid || m.uid() == 0) && m.mode() & 0o022 == 0);
    if !trusted(&dir) || !trusted(&file) {
        if std::path::Path::new(&file).exists() {
            eprintln!("sshd: {file} ignored: it and {dir} must belong to {user} and not be writable by others");
        }
        return Vec::new();
    }
    std::fs::read_to_string(&file).map(|t| keys::parse_authorized_keys(&t)).unwrap_or_default()
}

/// The host key's secret bytes, made if there is none.
fn host_seed() -> std::io::Result<[u8; 32]> {
    if let Ok(b) = std::fs::read(KEY_FILE) {
        if let Ok(seed) = <[u8; 32]>::try_from(&b[..]) {
            return Ok(seed);
        }
        return Err(std::io::Error::new(ErrorKind::InvalidData, format!("{KEY_FILE} is damaged (delete it to make a new key)")));
    }
    let seed: [u8; 32] = utils::random_bytes(32).try_into().expect("32 bytes");
    std::fs::create_dir_all(KEY_DIR)?;
    std::os::rustos::fs::chmod(KEY_DIR, 0o755)?;
    let tmp = format!("{KEY_FILE}.new");
    {
        let mut f = File::create(&tmp)?;
        std::os::rustos::fs::chmod(&tmp, 0o600)?;
        f.write_all(&seed)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, KEY_FILE)?;
    Ok(seed)
}

fn new_server(seed: &[u8; 32]) -> Server<Shadow> {
    Server::new(
        seed,
        Shadow,
        {
            // Straight from the kernel generator.
            let mut f = File::open("/dev/urandom").expect("/dev/urandom");
            Box::new(move |b: &mut [u8]| f.read_exact(b).expect("random bytes"))
        },
    )
}

fn public_line(seed: &[u8; 32]) -> String {
    let public = keys::parse_blob(&new_server(seed).host_key_blob()).expect("host key blob");
    keys::public_line(&public, "")
}

fn ready(handle: &File, events: u16) -> PollFd {
    PollFd { handle: handle.as_raw_handle() as i32, events, revents: 0 }
}

/// What runs for the client.
struct Program {
    child: Child,
    /// Where its output comes from, and where the client's keystrokes go.
    out: File,
    input: Option<File>,
    /// Stderr of a command without a terminal.
    err: Option<File>,
}

fn start(user: &str, exec: Option<&str>, pty: Option<&ssh::server::Pty>) -> std::io::Result<Program> {
    let mut cmd = Command::new("/bin/login");
    cmd.arg("-f").arg(user);
    if let Some(c) = exec {
        cmd.arg("-c").arg(c);
    }
    if let Some(p) = pty {
        let (master, slave) = openpty()?;
        let _ = std::os::rustos::tty::set_window_size(&master, p.cols as u16, p.rows as u16);
        let child = cmd
            .env("TERM", if p.term.is_empty() { "vt100" } else { &p.term })
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .process_group(0)
            .foreground()
            .spawn()?;
        let input = master.try_clone()?;
        return Ok(Program { child, out: master, input: Some(input), err: None });
    }
    // No terminal: plain pipes, so that output arrives byte for byte.
    let mut child = cmd.env("TERM", "dumb").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn()?;
    let fd = |h: &dyn AsRawHandle| dup(h.as_raw_handle() as u32);
    let input = fd(child.stdin.as_ref().expect("piped"))?;
    let out = fd(child.stdout.as_ref().expect("piped"))?;
    let err = fd(child.stderr.as_ref().expect("piped"))?;
    child.stdin = None;
    child.stdout = None;
    child.stderr = None;
    Ok(Program { child, out, input: Some(input), err: Some(err) })
}

fn flush(net: &mut File, server: &mut Server<Shadow>) -> std::io::Result<()> {
    if server.has_output() {
        net.write_all(&server.take_output())?;
    }
    Ok(())
}

fn session() -> std::io::Result<()> {
    let _ = setsid();
    let seed = host_seed()?;
    let mut net = dup(0)?;
    let mut server = new_server(&seed);
    let started = Instant::now();
    let mut program: Option<Program> = None;
    let mut exited = false;
    let mut buf = [0u8; 8192];
    flush(&mut net, &mut server)?;
    loop {
        if server.is_closed() && !server.has_output() {
            break;
        }
        // While output is queued for the client's window, stop reading the program.
        let want_program = program.is_some() && server.pending_len() < 64 * 1024;
        let mut fds = vec![ready(&net, ev::IN)];
        if want_program && let Some(p) = &program {
            fds.push(ready(&p.out, ev::IN));
            if let Some(e) = &p.err {
                fds.push(ready(e, ev::IN));
            }
        }
        match poll(&mut fds, 200) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        if fds[0].revents != 0 {
            let n = net.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Err(e) = server.receive(&buf[..n]) {
                flush(&mut net, &mut server)?;
                eprintln!("sshd: session {}: {e}", std::process::id());
                break;
            }
            while let Some(event) = server.next_event() {
                match event {
                    // Not stdout: that is the connection.
                    Event::Authenticated(user) => eprintln!("sshd: {user} logged in (pid {})", std::process::id()),
                    Event::Session { exec, pty } if program.is_none() => {
                        let user = server.user().unwrap_or_default().to_string();
                        match start(&user, exec.as_deref(), pty.as_ref()) {
                            Ok(p) => program = Some(p),
                            Err(e) => {
                                server.send_data(format!("sshd: cannot start the session: {}\r\n", utils::msg(&e)).as_bytes());
                                server.finish_session(127);
                            }
                        }
                    }
                    Event::Data(d) => {
                        if let Some(f) = program.as_mut().and_then(|p| p.input.as_mut()) {
                            f.write_all(&d)?;
                        }
                    }
                    Event::WindowChange { cols, rows } => {
                        if let Some(p) = &program {
                            let _ = std::os::rustos::tty::set_window_size(&p.out, cols as u16, rows as u16);
                        }
                    }
                    Event::Eof => {
                        // Closing the pipe is the end of input for a command; a terminal has no
                        // such thing (the user types Ctrl-D).
                        if let Some(p) = program.as_mut()
                            && p.err.is_some()
                        {
                            p.input = None;
                        }
                    }
                    Event::Closed => {
                        if program.is_none() {
                            return Ok(());
                        }
                        exited = true;
                    }
                    _ => {}
                }
            }
        }
        if let Some(p) = program.as_mut() {
            let mut i = 1;
            for stream in [Some(true), p.err.as_ref().map(|_| false)].into_iter().flatten() {
                if i >= fds.len() {
                    break;
                }
                let revents = fds[i].revents;
                i += 1;
                if revents & ev::IN != 0 {
                    let f = if stream { &mut p.out } else { p.err.as_mut().expect("err") };
                    match f.read(&mut buf) {
                        Ok(0) | Err(_) => {}
                        // The error stream of a command without a terminal stays separate.
                        Ok(n) if !stream => server.send_stderr(&buf[..n]),
                        Ok(n) => server.send_data(&buf[..n]),
                    }
                }
            }
            if !exited && let Some(status) = p.child.try_wait()? {
                // Whatever the program wrote last is still in the pipe or terminal.
                for (i, f) in [Some(&mut p.out), p.err.as_mut()].into_iter().flatten().enumerate() {
                    let _ = std::os::rustos::io::set_nonblocking(&*f, true);
                    while let Ok(n @ 1..) = f.read(&mut buf) {
                        if i == 0 {
                            server.send_data(&buf[..n]);
                        } else {
                            server.send_stderr(&buf[..n]);
                        }
                    }
                }
                server.finish_session(status.code().unwrap_or(255) as u32);
                exited = true;
            }
        }
        server.pump();
        flush(&mut net, &mut server)?;
        if server.user().is_none() && started.elapsed() > LOGIN_TIME {
            server.disconnect(11, "login timed out");
            flush(&mut net, &mut server)?;
            break;
        }
    }
    flush(&mut net, &mut server)?;
    if let Some(mut p) = program {
        // As when a terminal is unplugged.
        let group = -(p.child.id() as i64);
        let _ = signal(group, sig::HUP);
        drop(p.out);
        drop(p.input);
        let patience = Instant::now() + Duration::from_secs(2);
        while p.child.try_wait()?.is_none() {
            if Instant::now() >= patience {
                let _ = signal(group, sig::KILL);
                p.child.wait()?;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}

fn serve(port: u16) -> ! {
    utils::require_root("sshd");
    let seed = host_seed().unwrap_or_else(|e| utils::fail("sshd", &utils::msg(&e)));
    let listener = TcpListener::bind(("0.0.0.0", port)).unwrap_or_else(|e| utils::fail("sshd", &format!("port {port}: {}", utils::msg(&e))));
    listener.set_nonblocking(true).unwrap_or_else(|e| utils::fail("sshd", &utils::msg(&e)));
    let me = std::env::current_exe().unwrap_or_else(|_| "/bin/sshd".into());
    println!("sshd: listening on port {port}, host key {}", public_line(&seed));
    let mut sessions: Vec<Child> = Vec::new();
    loop {
        let mut fds = [PollFd { handle: listener.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
        let _ = poll(&mut fds, 500);
        sessions.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        let (mut conn, peer) = match listener.accept() {
            Ok(c) => c,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => continue,
            Err(e) => {
                eprintln!("sshd: accept: {}", utils::msg(&e));
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if sessions.len() >= MAX_SESSIONS {
            let _ = conn.write_all(b"SSH-2.0-rustos\r\nsshd: too many sessions\r\n");
            println!("sshd: refused {peer}: {MAX_SESSIONS} sessions already");
            continue;
        }
        let started = conn.set_nonblocking(false).and_then(|()| {
            let socket = dup(conn.as_raw_handle() as u32)?;
            Command::new(&me).arg("--session").stdin(Stdio::from(socket.try_clone()?)).stdout(Stdio::from(socket)).spawn()
        });
        match started {
            Ok(child) => {
                println!("sshd: connection from {peer}, pid {}", child.id());
                sessions.push(child);
            }
            Err(e) => eprintln!("sshd: cannot start a session for {peer}: {}", utils::msg(&e)),
        }
    }
}

fn main() {
    let opts = utils::Opts::parse("sshd", &["p"]);
    if opts.has(&["--session"]) {
        if let Err(e) = session() {
            eprintln!("sshd: session {}: {}", std::process::id(), utils::msg(&e));
        }
        return;
    }
    if opts.has(&["k"]) {
        utils::require_root("sshd");
        let seed = host_seed().unwrap_or_else(|e| utils::fail("sshd", &utils::msg(&e)));
        println!("{}", public_line(&seed));
        return;
    }
    if !opts.rest.is_empty() || opts.flags.iter().any(|f| f != "--session") {
        utils::usage_error("sshd", USAGE);
    }
    let port = opts.num("sshd", &["p"]).unwrap_or(22);
    serve(u16::try_from(port).unwrap_or_else(|_| utils::usage_error("sshd", USAGE)))
}
