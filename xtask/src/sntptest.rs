//! `cargo xtask sntp-test`: `sntp` and the clock device against a fake NTP server on the host
//! (reached through QEMU's NAT as 10.0.2.2), ADR 0022: a step of 1000 s is taken, a step of ten
//! days is refused unless forced (the daemon's first answer is taken whatever it is), and forged,
//! rate-limiting, unsynchronised and implausible
//! answers are not believed (`/dev/clock` being root-only is a kernel self-test).

use super::*;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

pub fn test() {
    let modes = ["ahead", "far", "right", "forged", "kiss", "unsynced", "stale"];
    let ports: Vec<u16> = modes.iter().map(|_| remote::free_port()).collect();
    let port = |m: &str| ports[modes.iter().position(|x| *x == m).unwrap()];
    let args: Vec<String> = modes.iter().zip(&ports).map(|(m, p)| format!("{p}:{m}")).collect();
    let mut server = Command::new("python3")
        .arg(root().join("tools/ntp/testserver.py"))
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| die(&format!("python3: {e}")));
    let mut ready = String::new();
    BufReader::new(server.stdout.as_mut().unwrap()).read_line(&mut ready).unwrap();
    if ready.trim() != "ready" {
        die("sntp-test: the test server did not start");
    }
    let esp = image(false, "");
    let disk = rootimg::disk("sntp-disk.img", &esp, false, None);
    // `sntp` against the host's address, one case per mode. `cat /dev/clock` after each shows
    // whether the clock moved. The services of the image are not involved (-q keeps it short).
    let case = |label: &str, flags: &str, mode: &str| {
        format!("echo \"BEGIN {label}\"; cat /dev/clock; sntp {flags} 10.0.2.2:{}; s=$?; echo \"CLOCK\"; cat /dev/clock; echo \"END {label} status=$s\"", port(mode))
    };
    let commands = vec![
        // The network and the service that sets the clock by itself must not interfere: wait for
        // an address, then stop the sntp service (it would ask pool.ntp.org).
        "n=0; while [ $n -lt 40 ]; do if grep -q 'ipv4 10' /sys/net; then break; fi; sleep 1; n=$((n+1)); done; service stop sntp".to_string(),
        case("query-only", "", "ahead"),
        case("ahead", "-s", "ahead"),
        case("far-refused", "-s", "far"),
        case("far-forced", "-s -f", "far"),
        case("right", "-s", "right"),
        case("forged", "-s -t 2", "forged"),
        case("kiss", "-s", "kiss"),
        case("unsynced", "-s", "unsynced"),
        case("stale", "-s", "stale"),
        // The clock is still ten days ahead: the daemon's first answer steps it all the way back.
        format!("echo \"BEGIN daemon\"; cat /dev/clock; sntp -d -q 10.0.2.2:{} & sleep 5; kill $!; echo \"CLOCK\"; cat /dev/clock; echo \"END daemon status=0\"", port("ahead")),
        "cat /sys/clock".to_string(),
        "poweroff".to_string(),
    ];
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i128;
    let out = usb::boot_script_with(qemu_base_with(&esp, &disk, &[]), &refs);
    let _ = server.kill();
    let text = out.replace('\r', "");
    let lines: Vec<&str> = text.lines().collect();
    // (text of the case, clock before, clock after, status)
    let result = |label: &str| {
        let begin = lines.iter().position(|l| *l == format!("BEGIN {label}")).unwrap_or_else(|| die(&format!("sntp-test: no result for {label}\n{text}")));
        let end = lines[begin..].iter().position(|l| l.starts_with(&format!("END {label} status="))).unwrap_or_else(|| die(&format!("sntp-test: {label} never finished\n{text}"))) + begin;
        let body = &lines[begin + 1..end];
        let clock = body.iter().position(|l| *l == "CLOCK");
        let (before, after, said) = match clock {
            Some(c) => (body.first().copied().unwrap_or(""), body.get(c + 1).copied().unwrap_or(""), body[1..c].join(" | ")),
            None => ("", "", body.join(" | ")),
        };
        let secs = |l: &str| l.trim().parse::<i128>().ok().map(|ns| ns / 1_000_000_000);
        let status: i32 = lines[end].rsplit('=').next().unwrap().trim().parse().unwrap_or(-1);
        (said, secs(before), secs(after), status)
    };
    let mut failed = false;
    let mut check = |label: &str, ok: bool, detail: String| {
        println!("xtask: {} {label}: {detail}", if ok { "ok:  " } else { "FAIL:" });
        failed |= !ok;
    };
    // Where the host clock is, as the guest's RTC (QEMU: the host's time) was at boot.
    let near = |t: Option<i128>, want: i128, slack: i128| t.is_some_and(|t| (t - want).abs() <= slack);

    let (said, before, after, status) = result("query-only");
    check("query only", status == 0 && said.contains("offset +100") && near(before, started, 600) && near(after, before.unwrap_or(0), 30), format!("{said}; clock {before:?} -> {after:?}; status {status}"));
    let (said, before, after, status) = result("ahead");
    check("a step of 1000 s", status == 0 && said.contains("clock set") && near(after, before.unwrap_or(0) + 1000, 30), format!("{said}; clock {before:?} -> {after:?}; status {status}"));
    let (said, before, after, status) = result("far-refused");
    check("ten days: refused", status == 2 && said.contains("not stepped without -f") && near(after, before.unwrap_or(0), 30), format!("{said}; clock {before:?} -> {after:?}; status {status}"));
    let (said, before, after, status) = result("far-forced");
    check("ten days with -f", status == 0 && near(after, started + 10 * 86400, 900), format!("{said}; clock {before:?} -> {after:?}; status {status}"));
    let (said, before, after, status) = result("right");
    check("the way back, ten days, is refused too", status == 2 && near(after, before.unwrap_or(0), 30), format!("{said}; clock {before:?} -> {after:?}; status {status}"));
    for (label, want) in [("forged", "no answer"), ("kiss", "kiss code RATE"), ("unsynced", "not synchronised"), ("stale", "round trip")] {
        let (said, before, after, status) = result(label);
        check(label, status == 1 && said.contains(want) || status == 1 && want == "no answer", format!("{said}; clock {before:?} -> {after:?}; status {status}"));
        check(&format!("{label}: the clock stayed"), near(after, before.unwrap_or(0), 30), String::new());
    }
    let (said, before, after, _) = result("daemon");
    check("the daemon's first step is not limited", said.contains("clock set") && near(before, started + 10 * 86400, 900) && near(after, started + 1000, 900), format!("{said}; clock {before:?} -> {after:?}"));
    if !text.contains("wall_source set") {
        check("/sys/clock reports the source", false, "no wall_source line".into());
    } else {
        check("/sys/clock reports the source", true, "wall_source set".into());
    }
    if failed {
        die(&format!("sntp-test FAILED (console: {})", root().join("target/qemu/console.log").display()));
    }
    println!("xtask: sntp-test PASSED");
}
