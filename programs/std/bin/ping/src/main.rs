//! `ping [-c COUNT] [-i SECONDS] [-s BYTES] [-W SECONDS] [-t TTL] HOST`: send ICMP echo
//! requests and time the replies. Runs until Ctrl-C without `-c`.
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::os::rustos::net::PingSocket;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: ping [-c COUNT] [-i SECONDS] [-s BYTES] [-W SECONDS] [-t TTL] HOST";
/// The largest payload that fits one Ethernet frame.
const MAX_SIZE: i64 = 1464;

fn seconds(opts: &utils::Opts, name: &str, default: f64) -> Duration {
    let v = opts.value(&[name]).map_or(Some(default), |v| v.parse().ok());
    match v {
        Some(s) if (0.01..=3600.0).contains(&s) => Duration::from_secs_f64(s),
        _ => utils::usage_error("ping", &format!("-{name} needs a number of seconds")),
    }
}

fn resolve(host: &str) -> Ipv4Addr {
    let found = (host, 0).to_socket_addrs().and_then(|mut a| {
        a.find_map(|a| match a.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .ok_or_else(|| ErrorKind::NotFound.into())
    });
    found.unwrap_or_else(|e| utils::fail("ping", &format!("{host}: {}", utils::msg(&e))))
}

fn main() {
    let opts = utils::Opts::parse("ping", &["c", "i", "s", "W", "t"]);
    let [host] = &opts.rest[..] else { utils::usage_error("ping", USAGE) };
    let count = opts.num("ping", &["c"]).map_or(u64::MAX, |n| n.max(1) as u64);
    let size = opts.num("ping", &["s"]).unwrap_or(56).clamp(0, MAX_SIZE) as usize;
    let interval = seconds(&opts, "i", 1.0);
    let wait = seconds(&opts, "W", 2.0);
    let target = resolve(host);

    let socket = PingSocket::new().unwrap_or_else(|e| utils::fail("ping", &utils::msg(&e)));
    let _ = socket.set_write_timeout(Some(Duration::from_secs(1)));
    if let Some(ttl) = opts.num("ping", &["t"]) {
        socket.set_ttl(ttl.clamp(1, 255) as u32).unwrap_or_else(|e| utils::fail("ping", &utils::msg(&e)));
    }
    utils::catch_signals(&[std::os::rustos::signal::sig::INT]);
    utils::outln(&format!("PING {host} ({target}): {size} data bytes"));

    let data: Vec<u8> = (0..size).map(|i| i as u8).collect();
    let mut buf = vec![0u8; MAX_SIZE as usize + 8];
    let mut in_flight: HashMap<u16, Instant> = HashMap::new();
    let (mut sent, mut received) = (0u64, 0u64);
    let mut times: Vec<f64> = Vec::new();
    let mut next = Instant::now();
    let mut last_sent = next;
    while !utils::signalled() {
        if sent < count && Instant::now() >= next {
            sent += 1;
            let sequence = sent as u16;
            last_sent = Instant::now();
            next += interval;
            match socket.send_to(&data, sequence, target) {
                Ok(_) => {
                    in_flight.insert(sequence, last_sent);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if sent == 1 && e.kind() == ErrorKind::NetworkUnreachable => utils::fail("ping", &utils::msg(&e)),
                Err(e) => utils::outln(&format!("ping: icmp_seq={sequence}: {}", utils::msg(&e))),
            }
        }
        // Listen until the next request is due, or (after the last) for as long as a reply may take.
        let until = if sent < count { next } else { last_sent + wait };
        let now = Instant::now();
        if sent >= count && (now >= until || in_flight.is_empty()) {
            break;
        }
        let _ = socket.set_read_timeout(Some(until.saturating_duration_since(now).max(Duration::from_millis(1))));
        match socket.recv_from(&mut buf) {
            Ok((n, from, sequence)) => {
                let Some(at) = in_flight.remove(&sequence) else { continue };
                let ms = at.elapsed().as_secs_f64() * 1000.0;
                received += 1;
                times.push(ms);
                utils::outln(&format!("{} bytes from {from}: icmp_seq={sequence} time={ms:.3} ms", n + 8));
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(e) => utils::fail("ping", &utils::msg(&e)),
        }
    }

    let loss = (sent - received) * 100 / sent.max(1);
    utils::outln(&format!("--- {host} ping statistics ---\n{sent} packets transmitted, {received} received, {loss}% packet loss"));
    if !times.is_empty() {
        let min = times.iter().copied().fold(f64::MAX, f64::min);
        let max = times.iter().copied().fold(0.0, f64::max);
        let avg = times.iter().sum::<f64>() / times.len() as f64;
        utils::outln(&format!("rtt min/avg/max = {min:.3}/{avg:.3}/{max:.3} ms"));
    }
    std::process::exit(i32::from(received == 0));
}
