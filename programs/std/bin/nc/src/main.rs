//! `nc [-u] [-w SECONDS] HOST PORT` or `nc -l [-u] [-w SECONDS] PORT`: join standard input and
//! output to a TCP connection (or, with `-u`, to UDP datagrams).
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

const USAGE: &str = "usage: nc [-u] [-w SECONDS] HOST PORT\n       nc -l [-u] [-w SECONDS] PORT";
const DATAGRAM: usize = 1472;

fn die(what: &str, e: std::io::Error) -> ! {
    utils::fail("nc", &format!("{what}: {}", utils::msg(&e)))
}

/// Copy standard input to `send` until it ends.
fn pump(chunk: usize, mut send: impl FnMut(&[u8]) -> std::io::Result<()>) {
    let mut buf = vec![0u8; chunk];
    let mut input = std::io::stdin().lock();
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Err(e) = send(&buf[..n]) {
                    eprintln!("nc: send: {}", utils::msg(&e));
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn stream(mut conn: TcpStream, idle: Option<Duration>) {
    conn.set_read_timeout(idle).unwrap_or_else(|e| die("timeout", e));
    let mut to_peer = conn.try_clone().unwrap_or_else(|e| die("socket", e));
    // Left behind when the connection ends first: leaving the program ends it.
    std::thread::spawn(move || {
        pump(4096, |data| to_peer.write_all(data));
        let _ = to_peer.shutdown(Shutdown::Write);
    });
    let mut buf = [0u8; 4096];
    loop {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => utils::out(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => die("receive", e),
        }
    }
}

/// `socket` is connected.
fn datagrams(socket: UdpSocket, idle: Option<Duration>) {
    socket.set_read_timeout(idle).unwrap_or_else(|e| die("timeout", e));
    let sender = socket.try_clone().unwrap_or_else(|e| die("socket", e));
    std::thread::spawn(move || pump(DATAGRAM, |data| sender.send(data).map(|_| ())));
    let mut buf = [0u8; DATAGRAM];
    loop {
        match socket.recv(&mut buf) {
            Ok(n) => utils::out(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => die("receive", e),
        }
    }
}

fn main() {
    let opts = utils::Opts::parse("nc", &["w", "p"]);
    let listen = opts.has(&["l"]);
    let udp = opts.has(&["u"]);
    let wait = opts.num("nc", &["w"]).map(|s| Duration::from_secs(s.max(1) as u64));
    let port = |s: &str| -> u16 { s.parse().unwrap_or_else(|_| utils::usage_error("nc", &format!("'{s}' is not a port"))) };

    if listen {
        let at = match (&opts.rest[..], opts.value(&["p"])) {
            ([p], None) => port(p),
            ([], Some(p)) => port(p),
            _ => utils::usage_error("nc", USAGE),
        };
        let at = ("0.0.0.0", at);
        if udp {
            let socket = UdpSocket::bind(at).unwrap_or_else(|e| die("bind", e));
            let mut buf = [0u8; DATAGRAM];
            let (n, peer) = socket.recv_from(&mut buf).unwrap_or_else(|e| die("receive", e));
            // Whoever spoke first is the other end from now on.
            socket.connect(peer).unwrap_or_else(|e| die("connect", e));
            utils::out(&buf[..n]);
            datagrams(socket, wait);
        } else {
            let listener = TcpListener::bind(at).unwrap_or_else(|e| die("bind", e));
            let (conn, _) = listener.accept().unwrap_or_else(|e| die("accept", e));
            drop(listener);
            stream(conn, wait);
        }
        return;
    }

    let [host, p] = &opts.rest[..] else { utils::usage_error("nc", USAGE) };
    let to = (host.as_str(), port(p));
    if udp {
        let socket = UdpSocket::bind(("0.0.0.0", 0)).unwrap_or_else(|e| die("socket", e));
        socket.connect(to).unwrap_or_else(|e| die(host, e));
        datagrams(socket, wait);
    } else {
        let conn = match wait {
            Some(t) => to.to_socket_addrs().and_then(|mut a| TcpStream::connect_timeout(&a.next().ok_or(ErrorKind::NotFound)?, t)),
            None => TcpStream::connect(to),
        };
        stream(conn.unwrap_or_else(|e| die(host, e)), wait);
    }
}
