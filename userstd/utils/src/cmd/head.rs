//! `head [-n N] [-c N] [FILE...]`: the first N lines (default 10) or bytes. `-N` = `-n N`.
use utils::{Opts, out};

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(|a| if a.len() > 1 && a.starts_with('-') && a[1..].bytes().all(|b| b.is_ascii_digit()) { format!("-n{}", &a[1..]) } else { a }).collect();
    let o = Opts::parse_from("head", args, &["n", "c", "--lines", "--bytes"]);
    let multi = o.rest.len() > 1;
    let files = if o.rest.is_empty() { vec!["-".to_string()] } else { o.rest.clone() };
    let mut status = 0;
    for (i, f) in files.iter().enumerate() {
        let (data, ok) = utils::read_inputs("head", std::slice::from_ref(f));
        if !ok {
            status = 1;
            continue;
        }
        if multi {
            out(format!("{}==> {f} <==\n", if i > 0 { "\n" } else { "" }).as_bytes());
        }
        if let Some(c) = o.num("head", &["c", "--bytes"]) {
            out(&data[..(c.max(0) as usize).min(data.len())]);
            continue;
        }
        let n = o.num("head", &["n", "--lines"]).unwrap_or(10).max(0) as usize;
        for l in data.split_inclusive(|&b| b == b'\n').take(n) {
            out(l);
        }
    }
    std::process::exit(status);
}
