//! `cat [-n] [FILE...]`: copy files (or standard input, also for `-`) to standard output;
//! `-n` numbers the lines.
use std::io::{self, Read};
use utils::{Opts, msg, out};

fn copy(r: &mut dyn Read, number: &mut Option<(u64, bool)>) -> io::Result<()> {
    let mut buf = [0u8; 8192];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        match number {
            None => out(&buf[..n]),
            Some((line, at_start)) => {
                let mut o = Vec::with_capacity(n + 64);
                for &b in &buf[..n] {
                    if *at_start {
                        *line += 1;
                        o.extend_from_slice(format!("{:6}\t", line).as_bytes());
                        *at_start = false;
                    }
                    o.push(b);
                    if b == b'\n' {
                        *at_start = true;
                    }
                }
                out(&o);
            }
        }
    }
}

pub fn main() {
    let o = Opts::parse("cat", &[]);
    let mut number = o.has(&["n", "--number"]).then_some((0u64, true));
    let files = if o.rest.is_empty() { vec!["-".to_string()] } else { o.rest.clone() };
    let mut status = 0;
    for f in files {
        let r = if f == "-" { copy(&mut io::stdin(), &mut number) } else { std::fs::File::open(&f).and_then(|mut h| copy(&mut h, &mut number)) };
        if let Err(e) = r {
            eprintln!("cat: {f}: {}", msg(&e));
            status = 1;
        }
    }
    std::process::exit(status);
}
