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

/// One connection of the server `curl` is tried against.
fn http_answer(mut conn: TcpStream) {
    // The head, then as much body as it announces.
    let mut request = Vec::new();
    let mut buf = [0u8; 4096];
    let (head, body) = loop {
        let n = conn.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return;
        }
        request.extend_from_slice(&buf[..n]);
        let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&request[..end]).into_owned();
        let length: usize = header(&head, "Content-Length").map_or(0, |v| v.parse().unwrap());
        if request.len() >= end + 4 + length {
            break (head, String::from_utf8_lossy(&request[end + 4..]).into_owned());
        }
    };
    let mut words = head.split(' ');
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let mut send = |text: &str| {
        let _ = conn.write_all(text.as_bytes());
    };
    let ok = |body: &str| format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let to = |status: u16, location: &str| format!("HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 5\r\n\r\nmoved");
    match path {
        "/plain" => send(&ok("hello\n")),
        "/echo" => {
            let of = |name| header(&head, name).unwrap_or("-");
            send(&ok(&format!("{method} type={} test={} agent={} body={body}", of("Content-Type"), of("X-Test"), of("User-Agent"))));
        }
        "/chunked" => {
            send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            for piece in ["6\r\nchunk \r\n", "3", "\r\nby \r\n6\r\n", "chunk\n\r\n0\r\n\r\n"] {
                send(piece);
                thread::sleep(Duration::from_millis(30));
            }
        }
        "/big" => {
            send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
            let chunk = format!("2000\r\n{}\r\n", "x".repeat(0x2000));
            for _ in 0..128 {
                send(&chunk);
            }
            send("0\r\n\r\n");
        }
        "/continue" => send(&format!("HTTP/1.1 100 Continue\r\n\r\n{}", ok("after 100"))),
        "/redirect" => send(&to(302, "echo")),
        "/keep" => send(&to(307, "/echo")),
        "/loop" => send(&to(302, "/loop")),
        "/short" => send("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort"),
        "/cut" => send("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\ncut"),
        "/close" => send("HTTP/1.0 200 OK\r\n\r\nuntil the end"),
        "/silent" => thread::sleep(Duration::from_secs(5)),
        "/none" => {}
        _ => send("HTTP/1.1 404 Not Found\r\nContent-Length: 10\r\n\r\nnot here.\n"),
    }
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| l.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v))
}

fn curl() {
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let base = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    thread::spawn(move || {
        for conn in listener.incoming() {
            let conn = conn.unwrap();
            thread::spawn(move || http_answer(conn));
        }
    });
    // (exit status, standard output, standard error)
    let curl = |args: &[&str], path: &str| {
        let url = format!("{base}{path}");
        let out = Command::new("/bin/curl").args(args).arg(url).stdin(Stdio::null()).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let gets = |args: &[&str], path: &str, want: &str| {
        let (code, out, err) = curl(args, path);
        assert_eq!((code, out.as_str()), (0, want), "curl {args:?} {path}: {err}");
    };
    gets(&[], "/plain", "hello\n");
    gets(&[], "/chunked", "chunk by chunk\n");
    gets(&[], "/close", "until the end");
    gets(&[], "/continue", "after 100");
    gets(&[], "/missing", "not here.\n");
    gets(&["-i"], "/plain", "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nhello\n");
    gets(&["-I"], "/plain", "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n");
    gets(&[], "/echo", "GET type=- test=- agent=curl/rust_os body=");
    gets(&["-d", "a=1", "-d", "b=2", "-H", "X-Test: yes"], "/echo", "POST type=application/x-www-form-urlencoded test=yes agent=curl/rust_os body=a=1&b=2");
    gets(&["-X", "PUT", "-H", "Content-Type: text/x", "--data-raw", "@raw", "-H", "User-Agent:"], "/echo", "PUT type=text/x test=- agent=- body=@raw");
    std::fs::write("/tmp/curl-data", "line one\nline two\n").unwrap();
    gets(&["-d", "@/tmp/curl-data"], "/echo", "POST type=application/x-www-form-urlencoded test=- agent=curl/rust_os body=line oneline two");
    gets(&["--data-binary", "@/tmp/curl-data", "-A", "me"], "/echo", "POST type=application/x-www-form-urlencoded test=- agent=me body=line one\nline two\n");
    // Redirects: not followed unless asked; a POST becomes a GET after 302 and stays after 307.
    gets(&[], "/redirect", "moved");
    gets(&["-L"], "/redirect", "GET type=- test=- agent=curl/rust_os body=");
    gets(&["-L", "-d", "k=v"], "/redirect", "GET type=- test=- agent=curl/rust_os body=");
    gets(&["-L", "-d", "k=v"], "/keep", "POST type=application/x-www-form-urlencoded test=- agent=curl/rust_os body=k=v");
    let (code, out, _) = curl(&["-iL"], "/redirect");
    assert!(code == 0 && out.starts_with("HTTP/1.1 302 Moved\r\n") && out.contains("\r\n\r\nHTTP/1.1 200 OK\r\n"), "{out}");
    let (code, out, err) = curl(&["-v"], "/plain");
    assert_eq!((code, out.as_str()), (0, "hello\n"));
    for line in ["* Connected to localhost (127.0.0.1)", "> GET /plain HTTP/1.1\n> Host: localhost:", "< HTTP/1.1 200 OK\n< Content-Length: 6\n<\n"] {
        assert!(err.contains(line), "curl -v lacks {line:?}: {err}");
    }
    // To a file, which a failure to connect leaves alone.
    gets(&["-o", "/tmp/curl-out"], "/big", "");
    assert_eq!(std::fs::read("/tmp/curl-out").unwrap(), "x".repeat(1 << 20).into_bytes());
    let (code, _, err) = curl(&["-o", "/tmp/curl-out"], "/none");
    assert!(code == 52 && err.contains("curl: (52) empty reply"), "{code} {err}");
    assert_eq!(std::fs::metadata("/tmp/curl-out").unwrap().len(), 1 << 20);
    for (args, path, status) in [(&["-L"][..], "/loop", 47), (&[], "/short", 18), (&[], "/cut", 18), (&["-m", "0.5"], "/silent", 28), (&["-Z"], "/plain", 2)] {
        let (code, _, err) = curl(args, path);
        assert_eq!(code, status, "curl {args:?} {path}: {err}");
    }
    // https is supported since ADR 0022 (a refused connection, not an unknown protocol); other schemes are not.
    for (url, status) in [("ftp://localhost/", 1), ("https://localhost:1/", 7), ("http://localhost:1/", 7), ("http://a b/", 3)] {
        let (code, text) = run(&["/bin/curl", url]);
        assert_eq!(code, status, "curl {url}: {text}");
    }
    assert_eq!(run(&["/bin/curl", "-s", "http://localhost:1/"]), (7, String::new()));
    let (code, text) = run(&["/bin/curl", "-sS", "http://localhost:1/"]);
    assert!(code == 7 && text.starts_with("curl: (7) "), "{code} {text}");
    for f in ["/tmp/curl-data", "/tmp/curl-out"] {
        std::fs::remove_file(f).unwrap();
    }
    ok("curl: bodies, POST, headers, redirects, files and errors");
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

    std::fs::write(ENABLED, &saved).unwrap();
    telnet();

    manager.kill().unwrap();
    manager.wait().unwrap();
    std::fs::write(ENABLED, saved).unwrap();
    for name in ["t-sleep", "t-once"] {
        std::fs::remove_file(unit(name)).unwrap();
        let _ = std::fs::remove_file(format!("/var/log/{name}.log"));
    }
    ok("services: start, stop, restart, enable, disable, restart after a crash");
}

/// A Telnet client of the simplest kind.
struct Remote {
    conn: TcpStream,
    /// Text received and not yet matched.
    seen: Vec<u8>,
    /// Bytes of an `IAC` sequence split between two reads.
    command: Vec<u8>,
}

/// Rows and columns the test client reports.
const WINDOW: (u8, u8) = (40, 100);

impl Remote {
    fn connect() -> Remote {
        let conn = TcpStream::connect((LOCAL, 23)).expect("connect to telnetd");
        conn.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Remote { conn, seen: Vec::new(), command: Vec::new() }
    }

    fn feed(&mut self, data: &[u8]) {
        const IAC: u8 = 255;
        for &b in data {
            if self.command.is_empty() {
                match b {
                    IAC => self.command.push(b),
                    0 => {}
                    _ => self.seen.push(b),
                }
                continue;
            }
            self.command.push(b);
            match self.command[..] {
                [_, 253, 31] => {
                    // DO NAWS: agree and say how big the window is.
                    let (rows, cols) = WINDOW;
                    self.conn.write_all(&[IAC, 251, 31, IAC, 250, 31, 0, cols, 0, rows, IAC, 240]).unwrap();
                }
                [_, 253, option] => self.conn.write_all(&[IAC, 251, option]).unwrap(),
                [_, 251, option] => self.conn.write_all(&[IAC, 253, option]).unwrap(),
                [_, 241] => {}
                [_, _] => continue,
                _ => panic!("unexpected command {:?}", self.command),
            }
            self.command.clear();
        }
    }

    /// Read until `needle` appears; returns what came before it.
    fn until(&mut self, needle: &str) -> String {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(i) = self.seen.windows(needle.len()).position(|w| w == needle.as_bytes()) {
                let before = String::from_utf8_lossy(&self.seen[..i]).into_owned();
                self.seen.drain(..i + needle.len());
                return before;
            }
            assert!(Instant::now() < end, "no {needle:?} in {:?}", String::from_utf8_lossy(&self.seen));
            let mut buf = [0u8; 512];
            match self.conn.read(&mut buf) {
                Ok(0) => panic!("connection closed waiting for {needle:?}: {:?}", String::from_utf8_lossy(&self.seen)),
                Ok(n) => self.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e} waiting for {needle:?}"),
            }
        }
    }

    /// Wait for the server to end the connection.
    fn closed(&mut self) {
        let end = Instant::now() + Duration::from_secs(30);
        let mut buf = [0u8; 512];
        loop {
            match self.conn.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => self.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => assert!(Instant::now() < end, "the connection stays open"),
                Err(e) if e.kind() == ErrorKind::ConnectionReset => return,
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn line(&mut self, text: &str) {
        self.conn.write_all(text.as_bytes()).unwrap();
        self.conn.write_all(b"\r\0").unwrap();
    }

    fn try_login(&mut self, user: &str, password: &str) {
        self.until("login: ");
        self.line(user);
        self.until("Password: ");
        self.line(password);
    }

    fn login(user: &str, password: &str) -> Remote {
        let mut r = Remote::connect();
        r.try_login(user, password);
        r.until(PROMPT);
        r
    }
}

/// What the shell writes before each prompt (the terminal title).
const PROMPT: &str = "\x1b]0;";

fn with_input(args: &[&str], input: &str) {
    let mut child = Command::new(args[0]).args(&args[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "{args:?}");
}

/// Is any process of user `uid` still alive? Zombies do not count: the self-tests run without
/// an `init` to collect orphans.
fn has_processes(uid: u32) -> bool {
    let uid = uid.to_string();
    std::fs::read_to_string("/sys/procs").unwrap().lines().skip(1).any(|l| {
        let mut f = l.split_whitespace().skip(2);
        f.next() == Some(uid.as_str()) && f.next() != Some("zombie")
    })
}

/// The shipped `telnet` service (the manager is running).
fn telnet() {
    const UID: u32 = 4711;
    assert!(!std::fs::read_to_string("/etc/service.d/enabled").unwrap().contains("telnet"), "telnet must not be on by default");
    for (name, uid) in [("tnet", UID), ("tnop", UID + 1)] {
        let (code, text) = run(&["/bin/useradd", "-u", &uid.to_string(), name]);
        assert_eq!(code, 0, "{text}");
    }
    with_input(&["/bin/passwd", "tnet"], "open sesame\nopen sesame\n");
    with_input(&["/bin/passwd", "tnop"], "\n\n");
    let (code, text) = service("start", "telnet");
    assert_eq!((code, text.trim()), (0, "started telnet"));
    wait_for("telnetd", || TcpStream::connect((LOCAL, 23)).is_ok());

    // An account without a password, a wrong password, and root (no password here): refused,
    // and after the third time the connection ends.
    let mut r = Remote::connect();
    for (user, password) in [("tnop", ""), ("tnet", "open sesam"), ("root", "")] {
        r.try_login(user, password);
        r.until("Login incorrect");
    }
    r.closed();
    ok("telnet: refuses empty and wrong passwords");

    let mut a = Remote::login("tnet", "open sesame");
    a.line("echo size=$(stty size) uid=$(id -u)");
    a.until(&format!("size={} {} uid={UID}", WINDOW.0, WINDOW.1));
    let mut b = Remote::login("tnet", "open sesame");
    b.line("echo b=$((6*7))");
    b.until("b=42");
    // Ctrl-C reaches the job in front of the shell.
    a.until(PROMPT);
    a.line("sleep 100");
    thread::sleep(Duration::from_millis(500));
    a.conn.write_all(&[3]).unwrap();
    a.until(PROMPT);
    a.line("echo back=$?");
    a.until("back=130");
    // Restarting the service leaves open sessions alone.
    assert_eq!(service("restart", "telnet").0, 0);
    a.until(PROMPT);
    a.line("echo still=$((1+1))");
    a.until("still=2");
    a.until(PROMPT);
    a.line("exit");
    a.closed();
    // A client that goes away takes its shell and job with it.
    b.until(PROMPT);
    b.line("sleep 1000");
    thread::sleep(Duration::from_millis(300));
    assert!(has_processes(UID));
    drop(b);
    wait_for("the abandoned session to end", || !has_processes(UID));
    ok("telnet: login, window size, two sessions, Ctrl-C, hang-up");

    assert_eq!(service("stop", "telnet").0, 0);
    wait_for("the port to close", || TcpStream::connect((LOCAL, 23)).is_err());
    for name in ["tnet", "tnop"] {
        assert_eq!(run(&["/bin/userdel", "-r", name]).0, 0);
    }
    let _ = std::fs::remove_file("/var/log/telnet.log");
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
    curl();
    services();
}
