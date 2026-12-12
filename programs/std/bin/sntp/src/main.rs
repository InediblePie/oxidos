//! `sntp [-s] [-w] [-f] [-d] [-q] [-t SECONDS] [SERVER...]`: ask an NTP server what time it is
//! (SNTP, RFC 4330) and say how far this machine's clock is off. ADR 0022.
//!
//! ```text
//! -s   set the clock (root; steps of up to an hour, or any size while the clock is unset)
//! -w   also write the hardware clock (UTC; not done by default: another OS on the same
//!      machine may keep local time in it)
//! -f   allow a step of any size
//! -d   daemon: set the clock now, again every hour (the `sntp` service runs this); the first
//!      step may be of any size, later ones are limited like `-s`
//! -t   wait this long for an answer (default 3 s)
//! -q   print nothing but errors
//! ```
//! Servers: the arguments (`host` or `host:port`), else the lines of `/etc/sntp.conf`, else
//! `pool.ntp.org`.
use sntp::{Action, Error, Reply, Sample};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::rustos::net;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const USAGE: &str = "usage: sntp [-s] [-w] [-f] [-d] [-q] [-t SECONDS] [SERVER...]";
const CLOCK: &str = "/dev/clock";
const DEFAULT_SERVER: &str = "pool.ntp.org";
/// Differences below this are left alone.
const TOLERANCE_NS: i128 = 50_000_000;
/// The largest step taken without `-f` while the clock is believed.
const LIMIT_NS: i128 = 3600 * 1_000_000_000;

fn unix_ns() -> i128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128)
}

struct Settings {
    set: bool,
    write_rtc: bool,
    force: bool,
    quiet: bool,
    timeout: Duration,
}

/// One exchange with `server`.
fn exchange(server: SocketAddr, timeout: Duration) -> Result<(Reply, Sample), String> {
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("socket: {}", utils::msg(&e)))?;
    socket.connect(server).map_err(|e| format!("{server}: {}", utils::msg(&e)))?;
    let random = u32::from_le_bytes(utils::random_bytes(4).try_into().unwrap_or([0; 4]));
    let t1 = unix_ns();
    let nonce = sntp::nonce(t1, random);
    socket.send(&sntp::request(nonce)).map_err(|e| format!("send: {}", utils::msg(&e)))?;
    let end = Instant::now() + timeout;
    let mut buf = [0u8; 512];
    loop {
        let left = end.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()).ok_or("no answer")?;
        socket.set_read_timeout(Some(left)).map_err(|e| utils::msg(&e))?;
        let n = match socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err("no answer".into()),
            Err(e) => return Err(format!("receive: {}", utils::msg(&e))),
        };
        let t4 = unix_ns();
        match sntp::parse_reply(&buf[..n], nonce) {
            // Somebody else's packet (or a forgery): keep waiting for the real one.
            Err(Error::WrongOrigin | Error::NotServerReply | Error::Short) => continue,
            Err(e) => return Err(e.to_string()),
            Ok(reply) => return sntp::sample(&reply, t1, t4).map(|s| (reply, s)).map_err(|e| e.to_string()),
        }
    }
}

fn servers(args: &[String]) -> Vec<String> {
    if !args.is_empty() {
        return args.to_vec();
    }
    let from_file: Vec<String> = std::fs::read_to_string("/etc/sntp.conf")
        .map(|t| t.lines().map(|l| l.split('#').next().unwrap_or("").trim().to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default();
    if from_file.is_empty() { vec![DEFAULT_SERVER.into()] } else { from_file }
}

/// `host` or `host:port`.
fn split_port(name: &str) -> (&str, u16) {
    match name.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => port.parse().map_or((name, sntp::PORT), |p| (host, p)),
        _ => (name, sntp::PORT),
    }
}

/// Ask the servers in turn (each of its addresses twice) until one answers.
fn query(names: &[String], timeout: Duration, quiet: bool) -> Result<(String, SocketAddr, Reply, Sample), String> {
    let mut last = String::from("no server could be asked");
    for name in names {
        let addresses: Vec<SocketAddr> = match split_port(name).to_socket_addrs() {
            Ok(a) => a.filter(|a| matches!(a.ip(), IpAddr::V4(_))).collect(),
            Err(e) => {
                last = format!("{name}: {}", utils::msg(&e));
                continue;
            }
        };
        for address in addresses.iter().take(4) {
            for _ in 0..2 {
                match exchange(*address, timeout) {
                    Ok((reply, sample)) => return Ok((name.clone(), *address, reply, sample)),
                    Err(e) => {
                        last = format!("{name} ({}): {e}", address.ip());
                        if !quiet && e != "no answer" {
                            eprintln!("sntp: {last}");
                        }
                        // A server that refuses will not change its mind in a second.
                        if e != "no answer" {
                            break;
                        }
                    }
                }
            }
        }
    }
    Err(last)
}

fn seconds(ns: i128) -> String {
    format!("{}{}.{:06}", if ns < 0 { '-' } else { '+' }, ns.abs() / 1_000_000_000, ns.abs() % 1_000_000_000 / 1000)
}

/// Set the clock to now + `offset_ns`.
fn set_clock(offset_ns: i128, write_rtc: bool) -> Result<(), String> {
    let target = u64::try_from(unix_ns() + offset_ns).map_err(|_| "the server's time is out of range".to_string())?;
    let text = format!("set {target}{}", if write_rtc { " rtc" } else { "" });
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).open(CLOCK)?;
        f.write_all(text.as_bytes())
    };
    write().map_err(|e| format!("{CLOCK}: {} (setting the clock needs root)", utils::msg(&e)))
}

/// One round: query, report, maybe set. Returns whether a server answered.
fn once(names: &[String], s: &Settings) -> Result<(), (i32, String)> {
    let (name, address, reply, sample) = query(names, s.timeout, s.quiet).map_err(|e| (1, e))?;
    if !s.quiet {
        println!("sntp: {name} ({}) stratum {}: offset {} s, delay {} s", address.ip(), reply.stratum, seconds(sample.offset_ns), seconds(sample.delay_ns).trim_start_matches('+'));
    }
    if !s.set {
        return Ok(());
    }
    let local = (unix_ns() / 1_000_000_000) as i64;
    match sntp::decide(sample.offset_ns, Some(local), s.force, TOLERANCE_NS, LIMIT_NS) {
        Action::Keep => {
            if !s.quiet {
                println!("sntp: the clock is right to within {} ms", TOLERANCE_NS / 1_000_000);
            }
            Ok(())
        }
        Action::Refuse => Err((2, format!("the clock is off by {} s: not stepped without -f (is the server right?)", seconds(sample.offset_ns)))),
        Action::Step(ns) => {
            set_clock(ns, s.write_rtc).map_err(|e| (1, e))?;
            // A step this large is worth a line in the log even from the quiet service.
            if !s.quiet || ns.abs() > LIMIT_NS {
                println!("sntp: clock set ({} s)", seconds(ns));
            }
            Ok(())
        }
    }
}

fn wait_for_address() {
    loop {
        if net::interface().ok().flatten().is_some_and(|i| i.address.is_some()) {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn main() {
    let opts = utils::Opts::parse("sntp", &["t"]);
    if let Some(bad) = opts.flags.iter().find(|f| !["s", "w", "f", "d", "q"].contains(&f.as_str())) {
        utils::usage_error("sntp", &format!("unknown option -{bad}\n{USAGE}"));
    }
    let daemon = opts.has(&["d"]);
    let settings = Settings {
        set: opts.has(&["s"]) || daemon,
        write_rtc: opts.has(&["w"]),
        force: opts.has(&["f"]),
        quiet: opts.has(&["q"]),
        timeout: Duration::from_secs(opts.num("sntp", &["t"]).map_or(3, |t| t.clamp(1, 60) as u64)),
    };
    let names = servers(&opts.rest);
    if !daemon {
        if let Err((status, message)) = once(&names, &settings) {
            eprintln!("sntp: {message}");
            std::process::exit(status);
        }
        return;
    }
    // The daemon: wait for an address, set the clock, then ask again every hour; after a failure
    // retry after 5 s, 15 s, 1 min, 5 min, then every 15 minutes. The first comparison may step
    // the clock by any amount (the hardware clock may be hours off, e.g. kept in local time).
    // After it the clock is never stepped by more than an hour: a wrong answer cannot throw it
    // far later on.
    wait_for_address();
    let mut failures = 0usize;
    let mut settings = settings;
    let forced = settings.force;
    let mut settled = false;
    loop {
        settings.force = forced || !settled;
        let wait = match once(&names, &settings) {
            Ok(()) => {
                settled = true;
                failures = 0;
                3600
            }
            Err((_, message)) => {
                eprintln!("sntp: {message}");
                failures += 1;
                [5, 15, 60, 300, 900][(failures - 1).min(4)]
            }
        };
        std::thread::sleep(Duration::from_secs(wait));
    }
}
