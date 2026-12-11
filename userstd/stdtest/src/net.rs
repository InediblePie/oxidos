//! Sockets, name lookup, ping and the service manager (ADR 0019, ADR 0020). Everything goes
//! over loopback, so it runs on a machine without a network.
use crate::ok;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::rustos::io::{AsRawHandle, PollFd, poll, poll_events as ev};
use std::os::rustos::net::PingSocket;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn kind<T: std::fmt::Debug>(r: std::io::Result<T>) -> ErrorKind {
    r.expect_err("should have failed").kind()
}

fn tcp() {
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let at = listener.local_addr().unwrap();
    assert!(at.port() >= 49152, "{at}");
    assert_eq!(kind(TcpListener::bind(at)), ErrorKind::AddrInUse);
    let server = thread::spawn(move || {
        let (mut conn, peer) = listener.accept().unwrap();
        assert_eq!(conn.peer_addr().unwrap(), peer);
        assert_eq!(conn.local_addr().unwrap().port(), at.port());
        // Echo everything until the client shuts down its half, then say goodbye.
        let mut buf = [0u8; 3000];
        loop {
            match conn.read(&mut buf).unwrap() {
                0 => break,
                n => conn.write_all(&buf[..n]).unwrap(),
            }
        }
        conn.write_all(b"bye").unwrap();
        listener
    });
    let mut conn = TcpStream::connect(at).unwrap();
    conn.set_nodelay(true).unwrap();
    assert!(conn.nodelay().unwrap());
    assert_eq!(conn.peer_addr().unwrap(), at);
    conn.write_all(b"hello").unwrap();
    let mut hello = [0u8; 5];
    assert_eq!(conn.peek(&mut hello).map(|n| n > 0).unwrap(), true);
    conn.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, b"hello");

    // Far more than the buffers hold, both ways at once.
    let data: Vec<u8> = (0..1_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let mut writer = conn.try_clone().unwrap();
    let sent = data.clone();
    let start = Instant::now();
    let sender = thread::spawn(move || {
        writer.write_all(&sent).unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        assert_eq!(kind(writer.write(b"more")), ErrorKind::BrokenPipe);
    });
    let mut back = Vec::new();
    conn.read_to_end(&mut back).unwrap();
    sender.join().unwrap();
    assert_eq!(back.len(), data.len() + 3);
    assert!(back[..data.len()] == data[..] && &back[data.len()..] == b"bye", "TCP data arrived changed");
    println!("stdtest: 1 MB echoed over loopback TCP in {:?}", start.elapsed());
    let listener = server.join().unwrap();
    ok("tcp: connect, accept, echo, peek, half-close");

    // Nothing to accept; a read that runs out of time; a peer that closes.
    listener.set_nonblocking(true).unwrap();
    assert_eq!(kind(listener.accept()), ErrorKind::WouldBlock);
    let mut fds = [PollFd { handle: listener.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
    assert_eq!(poll(&mut fds, 0).unwrap(), 0);
    let mut client = TcpStream::connect_timeout(&at, Duration::from_secs(5)).unwrap();
    assert_eq!(poll(&mut fds, 5000).unwrap(), 1, "listener must become readable");
    listener.set_nonblocking(false).unwrap();
    let (conn, _) = listener.accept().unwrap();
    client.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    assert_eq!(client.read_timeout().unwrap(), Some(Duration::from_millis(100)));
    let t = Instant::now();
    assert_eq!(kind(client.read(&mut [0; 8])), ErrorKind::WouldBlock);
    assert!(t.elapsed() >= Duration::from_millis(90));
    let mut fds = [PollFd { handle: client.as_raw_handle() as i32, events: ev::IN | ev::OUT, revents: 0 }];
    assert_eq!(poll(&mut fds, 1000).unwrap(), 1);
    assert_eq!(fds[0].revents, ev::OUT);
    drop(conn);
    client.set_read_timeout(None).unwrap();
    assert_eq!(client.read(&mut [0; 8]).unwrap(), 0, "closed peer reads as end of file");
    ok("tcp: non-blocking accept, poll, read timeout, end of file");

    // Unread data at close resets the connection.
    let mut client = TcpStream::connect(at).unwrap();
    let (conn, _) = listener.accept().unwrap();
    client.write_all(b"never read").unwrap();
    thread::sleep(Duration::from_millis(50));
    drop(conn);
    assert_eq!(kind(client.read(&mut [0; 8])), ErrorKind::ConnectionReset);
    drop(listener);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(kind(TcpStream::connect(at)), ErrorKind::ConnectionRefused);
    assert_eq!(kind(TcpStream::connect_timeout(&at, Duration::from_secs(5))), ErrorKind::ConnectionRefused);
    // Many short connections do not run out of sockets.
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let at = listener.local_addr().unwrap();
    for i in 0..300u32 {
        let mut c = TcpStream::connect(at).unwrap_or_else(|e| panic!("connection {i}: {e}"));
        let (mut s, _) = listener.accept().unwrap();
        c.write_all(&i.to_le_bytes()).unwrap();
        let mut got = [0; 4];
        s.read_exact(&mut got).unwrap();
        assert_eq!(u32::from_le_bytes(got), i);
    }
    ok("tcp: reset, refused, 300 connections in a row");
}

fn udp() {
    let a = UdpSocket::bind((LOCAL, 0)).unwrap();
    let b = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
    let a_at = a.local_addr().unwrap();
    let b_at = (LOCAL, b.local_addr().unwrap().port());
    assert_eq!(kind(UdpSocket::bind(a_at)), ErrorKind::AddrInUse);
    assert_eq!(a.send_to(b"ping", b_at).unwrap(), 4);
    let mut buf = [0u8; 2000];
    let (n, from) = b.recv_from(&mut buf).unwrap();
    assert_eq!((&buf[..n], from), (&b"ping"[..], a_at));
    b.send_to(b"pong", from).unwrap();
    assert_eq!(a.peek_from(&mut buf).unwrap().0, 4);
    assert_eq!(a.recv(&mut buf).unwrap(), 4);
    // Datagrams keep their boundaries; what does not fit is dropped with the rest.
    a.send_to(b"first", b_at).unwrap();
    a.send_to(b"second", b_at).unwrap();
    assert_eq!(b.recv(&mut buf[..3]).unwrap(), 3);
    let n = b.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"second");
    assert!(a.send_to(&[0; 3000], b_at).is_err(), "no fragmentation");
    a.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    assert_eq!(kind(a.recv(&mut buf)), ErrorKind::WouldBlock);
    // A connected socket only hears its peer.
    let c = UdpSocket::bind((LOCAL, 0)).unwrap();
    c.connect(a_at).unwrap();
    b.send_to(b"stranger", c.local_addr().unwrap()).unwrap();
    a.send_to(b"friend", c.local_addr().unwrap()).unwrap();
    let n = c.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"friend");
    assert_eq!(c.peer_addr().unwrap(), a_at);
    assert_eq!(kind(b.send_to(b"x", ("255.255.255.255", 9))), ErrorKind::PermissionDenied);
    ok("udp: datagrams, boundaries, connect, timeout");
}

fn names_and_ping() {
    for name in ["localhost", "127.0.0.1"] {
        let a = (name, 80).to_socket_addrs().unwrap().next().unwrap();
        assert_eq!(a.to_string(), "127.0.0.1:80", "{name}");
    }
    let socket = PingSocket::new().unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut buf = [0u8; 100];
    for seq in 1..=20u16 {
        socket.send_to(b"are you there", seq, LOCAL).unwrap();
        let (n, from, got) = socket.recv_from(&mut buf).unwrap();
        assert_eq!((&buf[..n], from, got), (&b"are you there"[..], LOCAL, seq));
    }
    ok("net: hosts lookup and ping on loopback");
}

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(args[0]).args(&args[1..]).stdin(Stdio::null()).output().unwrap_or_else(|e| panic!("{args:?}: {e}"));
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

fn service(action: &str, name: &str) -> (i32, String) {
    run(&["/bin/service", action, name])
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// The pid in a service's status, if it is running.
fn running_pid(name: &str) -> Option<u32> {
    let (code, text) = service("status", name);
    let pid = text.split("running (pid ").nth(1)?.split(')').next()?.parse().ok()?;
    assert_eq!(code, 0, "{text}");
    Some(pid)
}

fn services() {
    const ENABLED: &str = "/etc/service.d/enabled";
    let unit = |name: &str| format!("/etc/service.d/{name}.service");
    let saved = std::fs::read_to_string(ENABLED).unwrap();
    std::fs::write(unit("t-sleep"), "description = test\nexec = /bin/sleep 1000\nrestart = always\n").unwrap();
    std::fs::write(unit("t-once"), "exec = /bin/echo \"from the  service\"\n").unwrap();
    std::fs::write(ENABLED, "t-sleep\n").unwrap();
    let mut manager = Command::new("/bin/serviced").stdin(Stdio::null()).spawn().unwrap();
    wait_for("serviced", || std::fs::read_to_string("/run/service/status/t-sleep").is_ok());

    let pid = running_pid("t-sleep").expect("enabled services start with the manager");
    assert!(service("start", "t-sleep").1.contains("already running"));
    let (code, text) = service("restart", "t-sleep");
    assert_eq!((code, text.trim()), (0, "restarted t-sleep"));
    let again = running_pid("t-sleep").unwrap();
    assert_ne!(pid, again);
    // It dies behind the manager's back: restart = always brings it back.
    std::os::rustos::process::kill(again).unwrap();
    wait_for("the restart", || running_pid("t-sleep").is_some_and(|p| p != again));
    // The manager itself dies: the next one stops what it left behind, then starts afresh.
    let orphan = running_pid("t-sleep").unwrap();
    manager.kill().unwrap();
    manager.wait().unwrap();
    let mut manager = Command::new("/bin/serviced").stdin(Stdio::null()).spawn().unwrap();
    wait_for("the next manager", || running_pid("t-sleep").is_some_and(|p| p != orphan));
    assert!(std::os::rustos::process::signal(orphan as i64, 0).is_err(), "the old service is gone");
    assert_eq!(service("stop", "t-sleep").1.trim(), "stopped t-sleep");
    let (code, text) = service("status", "t-sleep");
    assert!(code == 3 && text.contains("state:   stopped"), "{code} {text}");

    assert_eq!(service("start", "t-once").0, 0);
    wait_for("the one-shot service", || service("status", "t-once").1.contains("exited with status 0"));
    assert!(service("status", "t-once").1.contains("from the  service"), "its output is in the log");

    assert_eq!(service("enable", "t-once").0, 0);
    assert_eq!(std::fs::read_to_string(ENABLED).unwrap(), "t-sleep\nt-once\n");
    assert_eq!(service("disable", "t-sleep").0, 0);
    assert_eq!(std::fs::read_to_string(ENABLED).unwrap(), "t-once\n");
    let (code, list) = run(&["/bin/service", "list"]);
    assert!(code == 0 && list.contains("t-sleep") && list.contains("dhcp"), "{list}");
    for bad in ["nope", "../shadow"] {
        let (code, text) = service("start", bad);
        assert!(code != 0 && text.contains("service"), "{bad}: {text}");
    }
    // Only root may change anything.
    assert_eq!(run(&["/bin/stdtest", "service-user"]), (0, "service-user: ok\n".to_string()));

    manager.kill().unwrap();
    manager.wait().unwrap();
    std::fs::write(ENABLED, saved).unwrap();
    for name in ["t-sleep", "t-once"] {
        std::fs::remove_file(unit(name)).unwrap();
        let _ = std::fs::remove_file(format!("/var/log/{name}.log"));
    }
    ok("services: start, stop, restart, enable, disable, restart after a crash");
}

/// What an ordinary user may not do.
pub fn user_checks() {
    use std::os::rustos::process::{setgid, setuid};
    setgid(100).unwrap();
    setuid(1000).unwrap();
    for action in ["stop", "start", "enable"] {
        let (code, text) = service(action, "t-sleep");
        assert!(code != 0 && text.contains("only root"), "{action}: {text}");
    }
    assert_eq!(service("status", "t-once").0, 3, "anyone may look");
    assert_eq!(kind(TcpListener::bind((LOCAL, 80))), ErrorKind::PermissionDenied);
    assert_eq!(kind(std::os::rustos::net::configure(None, None)), ErrorKind::PermissionDenied);
    assert!(std::fs::write("/run/service/req/1", "stop t-sleep\n").is_err());
    PingSocket::new().expect("anyone may ping");
    println!("service-user: ok");
}

pub fn test() {
    tcp();
    udp();
    names_and_ping();
    services();
}
