//! `kill [-SIGNAL] PID...`: send a signal (default TERM) to processes; a negative PID is a
//! process group. `kill -l` lists the signal names.
use std::os::rustos::process::signal;

const SIGNALS: &[(&str, u32)] = &[
    ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ILL", 4), ("TRAP", 5), ("ABRT", 6), ("BUS", 7), ("FPE", 8), ("KILL", 9), ("USR1", 10), ("SEGV", 11), ("USR2", 12),
    ("PIPE", 13), ("ALRM", 14), ("TERM", 15), ("CHLD", 17), ("CONT", 18), ("STOP", 19), ("TSTP", 20), ("URG", 23), ("WINCH", 28),
];

fn parse_signal(s: &str) -> Option<u32> {
    let s = s.trim_start_matches("SIG");
    s.parse().ok().or_else(|| SIGNALS.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|(_, v)| *v))
}

pub fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "-l") {
        let names: Vec<String> = SIGNALS.iter().map(|(n, v)| format!("{v:2}) SIG{n}")).collect();
        utils::outln(&names.join("\n"));
        return;
    }
    let mut sig = 15;
    // `-s NAME`, `-NAME` or `-N` before the pids (a lone `-N` with nothing after is a group).
    if args.len() >= 2 && args[0].starts_with('-') && args[0].len() > 1 {
        let spec = if args[0] == "-s" { args.remove(0); args.remove(0) } else { args.remove(0)[1..].to_string() };
        sig = parse_signal(&spec).unwrap_or_else(|| utils::usage_error("kill", &format!("unknown signal {spec} (kill -l lists them)")));
    }
    if args.is_empty() {
        utils::usage_error("kill", "usage: kill [-SIGNAL] PID...");
    }
    let mut status = 0;
    for a in &args {
        match a.parse::<i64>() {
            Ok(pid) if pid != 0 => {
                if let Err(e) = signal(pid, sig) {
                    eprintln!("kill: {pid}: {}", utils::msg(&e));
                    status = 1;
                }
            }
            _ => {
                eprintln!("kill: bad pid {a}");
                status = 2;
            }
        }
    }
    std::process::exit(status);
}
