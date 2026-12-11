//! Manage services (ADR 0020):
//!
//! ```text
//! service list                     every service, its state and whether it starts at boot
//! service status [NAME]            one service in detail (with the end of its log)
//! sudo service start|stop|restart NAME      now
//! sudo service enable|disable NAME          at boot
//! ```
use std::fs;
use std::os::rustos::process::{geteuid, signal};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: service list | status [NAME] | start|stop|restart|enable|disable NAME";

fn fail(m: &str) -> ! {
    utils::fail("service", m)
}

fn enabled() -> Vec<String> {
    svc::enabled_list(&fs::read_to_string(svc::ENABLED).unwrap_or_default())
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(svc::DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".service").map(String::from))
        .filter(|n| svc::valid_name(n))
        .collect();
    names.sort();
    names
}

fn unit_path(name: &str) -> String {
    if !svc::valid_name(name) {
        fail(&format!("'{name}' is not a service name"));
    }
    let path = format!("{}/{name}.service", svc::DIR);
    if fs::metadata(&path).is_err() {
        fail(&format!("no such service: {name} (service list shows them)"));
    }
    path
}

fn description(name: &str) -> String {
    let text = fs::read_to_string(format!("{}/{name}.service", svc::DIR)).unwrap_or_default();
    svc::parse_unit(&text).map(|u| u.description).unwrap_or_else(|e| format!("broken definition: {e}"))
}

fn state(name: &str) -> String {
    fs::read_to_string(format!("{}/status/{name}", svc::RUN)).map_or_else(|_| "stopped".into(), |s| s.trim().to_string())
}

fn list() {
    let on = enabled();
    for name in names() {
        let boot = if on.contains(&name) { "enabled" } else { "disabled" };
        let state = state(&name);
        let word = state.split(' ').next().unwrap_or("");
        utils::outln(&format!("{name:<16} {word:<11} {boot:<9} {}", description(&name)));
    }
}

fn status(name: &str) -> ! {
    unit_path(name);
    let state = state(name);
    let boot = if enabled().iter().any(|n| n == name) { "enabled" } else { "disabled" };
    let log = format!("/var/log/{name}.log");
    utils::outln(&format!("{name} - {}\n  state:   {state}\n  at boot: {boot}\n  log:     {log}", description(name)));
    let text = fs::read_to_string(&log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    for line in &lines[lines.len().saturating_sub(5)..] {
        utils::outln(&format!("    {line}"));
    }
    // As on Linux: 0 = running, 3 = not.
    std::process::exit(if state.starts_with("running") { 0 } else { 3 });
}

/// Ask the service manager to act, and print its answer.
fn request(action: &str, name: &str) {
    let manager = fs::read_to_string(format!("{}/pid", svc::RUN)).ok().and_then(|p| p.trim().parse::<i64>().ok());
    if !manager.is_some_and(|p| signal(p, 0).is_ok()) {
        fail("the service manager (serviced) is not running");
    }
    let me = std::process::id();
    let request = format!("{}/req/{me}", svc::RUN);
    let reply = format!("{}/rep/{me}", svc::RUN);
    let _ = fs::remove_file(&reply);
    let tmp = format!("{request}.new");
    if let Err(e) = fs::write(&tmp, format!("{action} {name}\n")).and_then(|()| fs::rename(&tmp, &request)) {
        fail(&format!("cannot ask the service manager: {}", utils::msg(&e)));
    }
    let patience = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(answer) = fs::read_to_string(&reply) {
            let _ = fs::remove_file(&reply);
            match answer.trim_end().split_once(' ') {
                Some(("ok", m)) => return utils::outln(m),
                Some((_, m)) => fail(m),
                None => fail("the service manager sent nonsense"),
            }
        }
        if Instant::now() >= patience {
            let _ = fs::remove_file(&request);
            fail("the service manager does not answer");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn set_enabled(name: &str, on: bool) {
    unit_path(name);
    let text = fs::read_to_string(svc::ENABLED).unwrap_or_default();
    if let Err(e) = utils::write_account_file(svc::ENABLED, &svc::set_enabled(&text, name, on), 0o644) {
        fail(&format!("{}: {}", svc::ENABLED, utils::msg(&e)));
    }
    let (done, hint) = if on { ("enabled", "start") } else { ("disabled", "stop") };
    utils::outln(&format!("{done} {name} (from the next boot; `sudo service {hint} {name}` does it now)"));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = || {
        if geteuid() != 0 {
            fail("only root can do that (try: sudo)");
        }
    };
    match args[..] {
        ["list"] | ["status"] => list(),
        ["status", name] => status(name),
        [action @ ("start" | "stop" | "restart"), name] => {
            root();
            request(action, name);
        }
        [action @ ("enable" | "disable"), name] => {
            root();
            set_enabled(name, action == "enable");
        }
        _ => utils::usage_error("service", USAGE),
    }
}
