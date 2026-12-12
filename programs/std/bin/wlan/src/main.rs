//! `wlan setup | scan | status | daemon`: join a WPA2-Personal network (ADR 0023).
//!
//! `setup` asks for the network's name and passphrase and keeps them in `/etc/wlan.conf`
//! (root only). `daemon`, normally run by the service manager (`service start wlan`), joins
//! that network and stays: the kernel drives the card, and the handshake is done here, over
//! `/dev/wlan`. Stopping it switches the radio off.
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::rustos::io::{AsRawHandle, PollFd, poll, poll_events};
use std::os::rustos::signal::sig;
use std::time::{Duration, Instant};
use wlan::Mac;
use wlan::config::{self, Config};
use wlan::device::{Event, MAX, Request};
use wlan::station::{Action, Station};

const CONFIG: &str = "/etc/wlan.conf";
const DEVICE: &str = "/dev/wlan";
/// A connection that ends sooner than this counts against its access point.
const STABLE: Duration = Duration::from_secs(60);

fn log(line: &str) {
    utils::outln(&format!("wlan: {line}"));
}

fn mac(m: Mac) -> String {
    let [a, b, c, d, e, f] = m;
    format!("{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
}

fn open() -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(DEVICE)
        .unwrap_or_else(|e| utils::fail("wlan", &format!("{DEVICE}: {}", utils::msg(&e))))
}

fn status() {
    match std::fs::read("/sys/wlan") {
        Ok(text) => utils::out(&text),
        Err(e) => utils::fail("wlan", &utils::msg(&e)),
    }
}

fn setup() {
    utils::require_root("wlan");
    eprint!("Network name (SSID): ");
    let _ = std::io::stderr().flush();
    let mut ssid = String::new();
    if std::io::stdin().read_line(&mut ssid).is_err() {
        utils::fail("wlan", "no network name");
    }
    let ssid = ssid.trim_end_matches(['\r', '\n']).to_string();
    let Some(passphrase) = utils::read_password("Passphrase: ") else { utils::fail("wlan", "no passphrase") };
    let config = Config { ssid, passphrase };
    if !config.valid() {
        utils::fail("wlan", "a name has 1 to 32 characters and a WPA2 passphrase 8 to 63");
    }
    if let Err(e) = utils::write_account_file(CONFIG, &config.render(), 0o600) {
        utils::fail("wlan", &format!("{CONFIG}: {}", utils::msg(&e)));
    }
    utils::outln(&format!("written to {CONFIG}; `service start wlan` joins the network"));
}

/// Why a session ended other than by being told to.
struct Ended {
    why: String,
    /// The access point, if one was tried.
    bssid: Option<Mac>,
    /// How long the connection had lasted, if there was one.
    lasted: Option<Duration>,
}

fn ended(why: impl Into<String>) -> Ended {
    Ended { why: why.into(), bssid: None, lasted: None }
}

fn send(device: &mut File, request: Request) -> Result<(), Ended> {
    match device.write(&request.encode()) {
        Ok(_) => Ok(()),
        Err(e) => Err(ended(format!("the card refused a request: {}", utils::msg(&e)))),
    }
}

/// The next message of the kernel, if one waits.
fn receive<'a>(device: &mut File, buffer: &'a mut [u8]) -> Result<Option<Event<'a>>, Ended> {
    match device.read(buffer) {
        Ok(n) => Ok(Event::decode(&buffer[..n])),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(None),
        Err(e) => Err(ended(format!("{DEVICE}: {}", utils::msg(&e)))),
    }
}

fn perform(device: &mut File, actions: Vec<Action>, connected: &mut Option<Instant>) -> Result<(), Ended> {
    for action in actions {
        match action {
            Action::Send(frame) => send(device, Request::Send(&frame))?,
            Action::SendEapol(packet) => send(device, Request::SendEapol(&packet))?,
            Action::Associated { aid } => send(device, Request::Associated { aid })?,
            Action::SetPairwiseKey(key) => send(device, Request::PairwiseKey(key))?,
            Action::SetGroupKey(group) => {
                let mut counter = [0; 8];
                counter[..6].copy_from_slice(&group.rsc[..6]);
                send(device, Request::GroupKey { index: group.index, packet_number: u64::from_le_bytes(counter), key: group.key })?;
            }
            Action::Connected => {
                send(device, Request::Connected)?;
                *connected = Some(Instant::now());
                log("connected");
            }
            Action::Failed(why) => return Err(ended(format!("{why:?}"))),
        }
    }
    Ok(())
}

/// Find the network, join it and stay until something ends it. `Ok` when told to stop.
fn session(device: &mut File, config: &Config, pmk: [u8; 32], failed: &mut Vec<Mac>) -> Result<(), Ended> {
    let mut buffer = [0; MAX];
    send(device, Request::Scan)?;
    let mut heard = Vec::new();
    let own = loop {
        match receive(device, &mut buffer)? {
            Some(Event::Network { bss, signal }) => heard.push((bss, signal)),
            Some(Event::ScanDone { own }) => break own,
            Some(_) => {}
            None => return Err(ended("the scan gave no result")),
        }
    };
    let Some(bss) = config::choose(&heard, config.ssid.as_bytes(), failed) else {
        return Err(ended(format!("no WPA2 network named {} among {} heard", config.ssid, heard.len())));
    };
    let bssid = bss.bssid;
    // Every one has failed: this is a new round.
    if failed.contains(&bssid) {
        failed.clear();
    }
    log(&format!("joining {} at {} on channel {}", config.ssid, mac(bssid), bss.channel));
    let mut connected = None;
    send(device, Request::Join { bssid }).map_err(|e| Ended { bssid: Some(bssid), ..e })?;
    let result = stay(device, Station::new(own, bss.clone(), pmk), &mut connected);
    result.map_err(|e| Ended { bssid: Some(bssid), lasted: connected.map(|since| since.elapsed()), ..e })
}

fn stay(device: &mut File, mut station: Station, connected: &mut Option<Instant>) -> Result<(), Ended> {
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let mut buffer = [0; MAX];
    let mut actions = station.start(now());
    loop {
        perform(device, actions, connected)?;
        if utils::signalled() {
            perform(device, station.leave(), connected)?;
            return Ok(());
        }
        let mut fds = [PollFd { handle: device.as_raw_handle() as i32, events: poll_events::IN, revents: 0 }];
        // Interrupted by a signal is as good as the time running out.
        let _ = poll(&mut fds, 100);
        actions = Vec::new();
        while let Some(event) = receive(device, &mut buffer)? {
            match event {
                Event::Frame(frame) => actions.extend(station.frame(frame, now())),
                Event::Eapol(packet) => {
                    let nonce = utils::random_bytes(32).try_into().map_err(|_| ended("no random numbers"))?;
                    actions.extend(station.eapol(packet, nonce));
                }
                Event::Lost => return Err(ended("the access point is gone")),
                Event::Network { .. } | Event::ScanDone { .. } => {}
            }
            // One at a time, so that a key is installed before the next message is read.
            perform(device, std::mem::take(&mut actions), connected)?;
        }
        actions = station.tick(now());
    }
}

/// Sleep, unless told to stop meanwhile.
fn pause(time: Duration) {
    let start = Instant::now();
    while start.elapsed() < time && !utils::signalled() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn daemon() {
    utils::require_root("wlan");
    let Ok(text) = std::fs::read_to_string(CONFIG) else {
        // Not a failure: restarting would not help.
        log(&format!("no {CONFIG}; `wlan setup` makes one"));
        return;
    };
    let Some(config) = Config::parse(&text) else { utils::fail("wlan", &format!("{CONFIG} is not valid")) };
    let Some(pmk) = wlan::crypto::psk(&config.passphrase, config.ssid.as_bytes()) else {
        utils::fail("wlan", &format!("{CONFIG} is not valid"));
    };
    utils::catch_signals(&[sig::TERM, sig::INT]);
    let mut device = open();
    let mut failed: Vec<Mac> = Vec::new();
    let mut wait = 1;
    while !utils::signalled() {
        match session(&mut device, &config, pmk, &mut failed) {
            Ok(()) => break,
            Err(end) => {
                match end.lasted {
                    Some(lasted) => log(&format!("{} after {} s", end.why, lasted.as_secs())),
                    None => log(&end.why),
                }
                if end.lasted.is_some_and(|l| l >= STABLE) {
                    failed.clear();
                    wait = 1;
                } else {
                    failed.extend(end.bssid);
                    wait = (wait * 2).min(60);
                }
            }
        }
        let _ = send(&mut device, Request::Leave);
        pause(Duration::from_secs(wait));
    }
    let _ = send(&mut device, Request::Leave);
}

fn main() {
    let opts = utils::Opts::parse("wlan", &[]);
    match opts.rest.first().map(String::as_str) {
        None | Some("status") => status(),
        Some("setup") => setup(),
        Some("scan") => {
            utils::require_root("wlan");
            if let Err(e) = open().write(b"scan") {
                utils::fail("wlan", &utils::msg(&e));
            }
            status();
        }
        Some("daemon") => daemon(),
        Some(_) => utils::fail("wlan", "usage: wlan [status | scan | setup | daemon]"),
    }
}
