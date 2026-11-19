//! `tail [-n N] [-f] [FILE]`: the last N lines (default 10); `-n +N` starts at line N; `-f`
//! keeps printing what is appended to the file.
use std::io::{Read, Seek, SeekFrom};
use utils::{Opts, out};

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(|a| if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) { format!("-n{}", &a[1..]) } else { a }).collect();
    let o = Opts::parse_from("tail", args, &["n", "--lines"]);
    let spec = o.value(&["n", "--lines"]).unwrap_or("10").to_string();
    let (data, ok) = utils::read_inputs("tail", &o.rest);
    if !ok {
        std::process::exit(1);
    }
    let lines: Vec<&[u8]> = data.split_inclusive(|&b| b == b'\n').collect();
    let from = match spec.strip_prefix('+') {
        Some(n) => n.parse::<usize>().unwrap_or(1).saturating_sub(1),
        None => lines.len().saturating_sub(spec.parse().unwrap_or_else(|_| utils::usage_error("tail", &format!("'{spec}' is not a number")))),
    };
    for l in &lines[from.min(lines.len())..] {
        out(l);
    }
    if o.has(&["f", "--follow"]) {
        let Some(f) = o.rest.first() else { return };
        let Ok(mut h) = std::fs::File::open(f) else { return };
        let mut pos = data.len() as u64;
        let mut buf = vec![0u8; 4096];
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let len = h.metadata().map_or(pos, |m| m.len());
            if len < pos {
                pos = 0; // truncated: start over
            }
            if len > pos && h.seek(SeekFrom::Start(pos)).is_ok() {
                while let Ok(n) = h.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    out(&buf[..n]);
                    pos += n as u64;
                }
            }
        }
    }
}
