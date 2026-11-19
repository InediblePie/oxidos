//! `tee [-a] FILE...`: copy standard input to standard output and to the files.
use std::io::{Read, Write};
use utils::{Opts, out};

pub fn main() {
    let o = Opts::parse("tee", &[]);
    let append = o.has(&["a", "--append"]);
    let mut files: Vec<std::fs::File> = Vec::new();
    let mut status = 0;
    for f in &o.rest {
        match std::fs::OpenOptions::new().write(true).create(true).append(append).truncate(!append).open(f) {
            Ok(h) => files.push(h),
            Err(e) => {
                eprintln!("tee: {f}: {}", utils::msg(&e));
                status = 1;
            }
        }
    }
    let mut buf = [0u8; 4096];
    let mut stdin = std::io::stdin();
    while let Ok(n) = stdin.read(&mut buf) {
        if n == 0 {
            break;
        }
        out(&buf[..n]);
        for f in &mut files {
            let _ = f.write_all(&buf[..n]);
        }
    }
    std::process::exit(status);
}
