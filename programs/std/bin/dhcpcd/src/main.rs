//! `dhcpcd [--once] [--timeout SECONDS]`: get the network interface's address by DHCP and keep
//! the lease. The interface is the cable or Wi-Fi, as the kernel chooses. Normally run by the service manager (`service start dhcp`). `--once` leaves
//! after the first lease; `--timeout` gives up when none arrives.
use dhcp::{Action, Client, Lease};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::rustos::{net, signal::sig};
use std::time::{Duration, Instant};

const RESOLV_CONF: &str = "/etc/resolv.conf";

fn log(line: &str) {
    utils::outln(&format!("dhcpcd: {line}"));
}

fn write_resolv_conf(dns: &[[u8; 4]]) {
    if dns.is_empty() {
        return;
    }
    let mut text = String::from("# written by dhcpcd\n");
    for d in dns {
        text.push_str(&format!("nameserver {}\n", Ipv4Addr::from(*d)));
    }
    if std::fs::read_to_string(RESOLV_CONF).is_ok_and(|old| old == text) {
        return;
    }
    if let Err(e) = utils::write_account_file(RESOLV_CONF, &text, 0o644) {
        log(&format!("{RESOLV_CONF}: {}", utils::msg(&e)));
    }
}

fn configure(lease: &Lease) {
    let router = lease.router.map(Ipv4Addr::from);
    let address = Ipv4Addr::from(lease.address);
    if let Err(e) = net::configure(Some((address, lease.prefix)), router) {
        log(&format!("cannot set the address: {}", utils::msg(&e)));
        return;
    }
    write_resolv_conf(&lease.dns);
    let none = String::from("none");
    log(&format!(
        "leased {address}/{} from {} for {} s (gateway {}, dns {})",
        lease.prefix,
        Ipv4Addr::from(lease.server),
        lease.lease_secs,
        router.map_or(none.clone(), |r| r.to_string()),
        lease.dns.first().map_or(none, |d| Ipv4Addr::from(*d).to_string()),
    ));
}

fn deconfigure() {
    let _ = net::configure(None, None);
}

fn main() {
    let opts = utils::Opts::parse("dhcpcd", &["--timeout"]);
    let once = opts.has(&["--once"]);
    let timeout = opts.num("dhcpcd", &["--timeout"]).map(|s| Duration::from_secs(s.max(1) as u64));
    utils::require_root("dhcpcd");
    let interface = || net::interface().unwrap_or_else(|e| utils::fail("dhcpcd", &utils::msg(&e)));
    if interface().is_none() {
        log("no network interface");
        std::process::exit(i32::from(once));
    }
    utils::catch_signals(&[sig::TERM, sig::INT]);
    let socket = UdpSocket::bind(("0.0.0.0", dhcp::CLIENT_PORT))
        .and_then(|s| s.set_broadcast(true).map(|()| s))
        .unwrap_or_else(|e| utils::fail("dhcpcd", &format!("port {}: {}", dhcp::CLIENT_PORT, utils::msg(&e))));

    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let mut client: Option<Client> = None;
    // The address on the link the client speaks for.
    let mut mac = [0; 6];
    let mut buf = [0u8; 1472];
    while !utils::signalled() {
        let Some(wired) = interface() else { break };
        // The next cable, or the move to or from Wi-Fi, may lead to another network: forget
        // everything.
        if (wired.link_mbps == 0 || wired.mac != mac) && client.take().is_some_and(|c| c.lease().is_some()) {
            log(if wired.link_mbps == 0 { "link down" } else { "another interface" });
            deconfigure();
        }
        if wired.link_mbps != 0 {
            mac = wired.mac;
            let client = client.get_or_insert_with(|| {
                let xid = u32::from_le_bytes(utils::random_bytes(4).try_into().unwrap_or_default());
                Client::new(wired.mac, xid, now())
            });
            let mut actions = client.poll(now());
            let wait = client.deadline().saturating_sub(now()).clamp(10, 500);
            let _ = socket.set_read_timeout(Some(Duration::from_millis(wait)));
            if actions.is_empty() {
                match socket.recv_from(&mut buf) {
                    Ok((n, from)) if from.port() == dhcp::SERVER_PORT => actions = client.receive(&buf[..n], now()),
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(e) => utils::fail("dhcpcd", &utils::msg(&e)),
                }
            }
            for action in actions {
                match action {
                    Action::Send { to, packet } => {
                        if let Err(e) = socket.send_to(&packet, (Ipv4Addr::from(to), dhcp::SERVER_PORT)) {
                            log(&format!("send: {}", utils::msg(&e)));
                        }
                    }
                    Action::Configure(lease) => {
                        configure(&lease);
                        if once {
                            return;
                        }
                    }
                    Action::Deconfigure => {
                        log("lease lost");
                        deconfigure();
                    }
                }
            }
        }
        if timeout.is_some_and(|t| start.elapsed() >= t) && client.as_ref().is_none_or(|c| c.lease().is_none()) {
            utils::fail("dhcpcd", "no lease");
        }
        if client.is_none() {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    // Stopping the service takes the network down.
    if client.is_some_and(|c| c.lease().is_some()) {
        deconfigure();
    }
}
