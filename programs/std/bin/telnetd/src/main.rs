//! `telnetd [-p PORT]`: remote logins over Telnet (ADR 0021). Run as the `telnet` service,
//! which is not enabled unless someone asks: Telnet sends everything, passwords included, as
//! plain text, and there is no firewall.
//!
//! The listener starts `telnetd --session` for each connection, with the socket as its
//! standard input. A session opens a pseudo-terminal, runs `login -r` on it and copies between
//! the two; the protocol is in `crates/telnet`. Sessions are their own process groups, so
//! stopping or restarting the service leaves the ones that are open.
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::rustos::io::{AsRawHandle, PollFd, dup, openpty, poll, poll_events as ev};
use std::os::rustos::process::{CommandExt, setsid, sig, signal};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: telnetd [-p PORT]";
const MAX_SESSIONS: usize = 8;
/// A silent connection is probed this often, so that one whose other end is gone gets closed.
const KEEPALIVE: Duration = Duration::from_secs(60);

fn ready(handle: &File, events: u16) -> PollFd {
    PollFd { handle: handle.as_raw_handle() as i32, events, revents: 0 }
}

/// Copy between the connection and the terminal until the program on it ends or the client goes.
fn relay(net: &mut File, master: &mut File, child: &mut Child, telnet: &mut telnet::Server) -> std::io::Result<()> {
    let mut buf = [0u8; 4096];
    let (mut input, mut wire) = (Vec::new(), Vec::new());
    let mut quiet_since = Instant::now();
    loop {
        let mut fds = [ready(net, ev::IN), ready(master, ev::IN)];
        match poll(&mut fds, 200) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        if fds[0].revents != 0 {
            let n = net.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            input.clear();
            wire.clear();
            if let Some((cols, rows)) = telnet.receive(&buf[..n], &mut input, &mut wire) {
                let _ = std::os::rustos::tty::set_window_size(master, cols, rows);
            }
            master.write_all(&input)?;
            net.write_all(&wire)?;
        }
        if fds[1].revents & ev::IN != 0 {
            let n = master.read(&mut buf)?;
            if n == 0 {
                return Ok(()); // nothing has the terminal open any more
            }
            wire.clear();
            telnet.send(&buf[..n], &mut wire);
            net.write_all(&wire)?;
            quiet_since = Instant::now();
        } else if fds[1].revents & ev::HUP != 0 || child.try_wait()?.is_some() {
            // The login has ended (background jobs may still hold the terminal) and its output
            // has been passed on.
            return Ok(());
        }
        if quiet_since.elapsed() >= KEEPALIVE {
            wire.clear();
            telnet.keepalive(&mut wire);
            net.write_all(&wire)?;
            quiet_since = Instant::now();
        }
    }
}

fn session() -> std::io::Result<()> {
    // A session of its own: stopping the service does not reach it.
    let _ = setsid();
    let mut net = dup(0)?;
    let (mut master, slave) = openpty()?;
    let mut telnet = telnet::Server::new();
    net.write_all(&telnet.greeting())?;
    let mut child = Command::new("/bin/login")
        .arg("-r")
        .env("TERM", "vt100")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .process_group(0)
        .foreground()
        .spawn()?;
    let relayed = relay(&mut net, &mut master, &mut child, &mut telnet);
    // As when a terminal is unplugged: the shell and the job in front of it are told.
    let group = -(child.id() as i64);
    let _ = signal(group, sig::HUP);
    drop(master);
    let patience = Instant::now() + Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        if Instant::now() >= patience {
            let _ = signal(group, sig::KILL);
            child.wait()?;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    relayed
}

fn serve(port: u16) -> ! {
    utils::require_root("telnetd");
    let listener = TcpListener::bind(("0.0.0.0", port)).unwrap_or_else(|e| utils::fail("telnetd", &format!("port {port}: {}", utils::msg(&e))));
    listener.set_nonblocking(true).unwrap_or_else(|e| utils::fail("telnetd", &utils::msg(&e)));
    let me = std::env::current_exe().unwrap_or_else(|_| "/bin/telnetd".into());
    println!("telnetd: listening on port {port}");
    let mut sessions: Vec<Child> = Vec::new();
    loop {
        let mut fds = [PollFd { handle: listener.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
        let _ = poll(&mut fds, 500);
        sessions.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        let (mut conn, peer) = match listener.accept() {
            Ok(c) => c,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => continue,
            Err(e) => {
                eprintln!("telnetd: accept: {}", utils::msg(&e));
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if sessions.len() >= MAX_SESSIONS {
            let _ = conn.write_all(b"telnetd: too many sessions\r\n");
            println!("telnetd: refused {peer}: {MAX_SESSIONS} sessions already");
            continue;
        }
        let started = conn.set_nonblocking(false).and_then(|()| {
            let socket = dup(conn.as_raw_handle())?;
            Command::new(&me).arg("--session").stdin(Stdio::from(socket.try_clone()?)).stdout(Stdio::from(socket)).spawn()
        });
        match started {
            Ok(child) => {
                println!("telnetd: session for {peer}, pid {}", child.id());
                sessions.push(child);
            }
            Err(e) => eprintln!("telnetd: cannot start a session for {peer}: {}", utils::msg(&e)),
        }
    }
}

fn main() {
    let opts = utils::Opts::parse("telnetd", &["p"]);
    if opts.has(&["--session"]) {
        if let Err(e) = session() {
            // A client that just goes away ends up here too.
            eprintln!("telnetd: session {}: {}", std::process::id(), utils::msg(&e));
        }
        return;
    }
    if !opts.rest.is_empty() || opts.flags.iter().any(|f| f != "--session") {
        utils::usage_error("telnetd", USAGE);
    }
    let port = opts.num("telnetd", &["p"]).unwrap_or(23);
    serve(u16::try_from(port).unwrap_or_else(|_| utils::usage_error("telnetd", USAGE)))
}
