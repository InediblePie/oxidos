//! `head [-n N] [-c N] [FILE...]`: the first N lines (default 10) or bytes. `-N` = `-n N`.
use std::io::{BufRead, BufReader, Read};
use utils::{Opts, out};

fn copy_bytes(r: &mut impl Read, mut left: u64) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    while left > 0 {
        let want = buf.len().min(left as usize);
        match r.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                out(&buf[..n]);
                left -= n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn copy_lines(r: &mut impl BufRead, n: u64) -> std::io::Result<()> {
    let mut line = Vec::new();
    for _ in 0..n {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        out(&line);
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(|a| if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) { format!("-n{}", &a[1..]) } else { a }).collect();
    let o = Opts::parse_from("head", args, &["n", "c", "--lines", "--bytes"]);
    let multi = o.rest.len() > 1;
    let files = if o.rest.is_empty() { vec!["-".to_string()] } else { o.rest.clone() };
    let mut status = 0;
    let bytes = o.num("head", &["c", "--bytes"]).map(|c| c.max(0) as u64);
    let lines = o.num("head", &["n", "--lines"]).unwrap_or(10).max(0) as u64;
    for (i, f) in files.iter().enumerate() {
        // Read incrementally and stop at the limit: the writer of a pipe (`yes | head`) must see it
        // closed instead of the whole stream piling up in memory.
        let opened: std::io::Result<Box<dyn Read>> = if f == "-" { Ok(Box::new(std::io::stdin())) } else { std::fs::File::open(f).map(|h| Box::new(h) as Box<dyn Read>) };
        let mut r = match opened.map(BufReader::new) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("head: {f}: {}", utils::msg(&e));
                status = 1;
                continue;
            }
        };
        // A read error (a directory, say) shows up on the first fill; report it before any header.
        if let Err(e) = r.fill_buf() {
            eprintln!("head: {f}: {}", utils::msg(&e));
            status = 1;
            continue;
        }
        if multi {
            out(format!("{}==> {f} <==\n", if i > 0 { "\n" } else { "" }).as_bytes());
        }
        let res = match bytes {
            Some(c) => copy_bytes(&mut r, c),
            None => copy_lines(&mut r, lines),
        };
        if let Err(e) = res {
            eprintln!("head: {f}: {}", utils::msg(&e));
            status = 1;
        }
    }
    std::process::exit(status);
}
